//! Interactive SSO login (ILIAS → Keycloak → Switch edu-ID) in a real Chrome window. An ILIAS
//! without a login server (the local test ILIAS, see `dev/README.md`) shows its own login page
//! there instead.
//!
//! The user logs in normally (including 2FA). Once Chrome lands back on ILIAS we copy the
//! cookies of ILIAS and of its login server (HSLU's Keycloak) into a [`CookieStore`]. The
//! Keycloak cookies are what later allow [`crate::ilias::Client::silent_login`] to get a fresh
//! ILIAS session without a browser. Cookies of other sites the login passed through (Switch
//! edu-ID) are left out: they could be used for other edu-ID services and aren't needed.
//!
//! [`firefox_login`] does the same login in the user's own Firefox instead, for password-manager
//! extensions, and takes the cookies from the user's Firefox profile.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use color_eyre::{Result, eyre::bail, eyre::eyre};
use cookie_store::{CookieStore, RawCookie};
use headless_chrome::protocol::cdp::Network;
use headless_chrome::{Browser, LaunchOptions};
use url::Url;

use crate::firefox;
use crate::ilias::Client;
use crate::open;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// Where the interactive login happens (the settings page, `c`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginBrowser {
    /// A Chrome window of its own, with a fresh profile.
    Chrome,
    /// Firefox (the default browser if `system`), then the cookies of this Firefox profile
    /// (`None`: the last used).
    Firefox {
        profile: Option<PathBuf>,
        system: bool,
    },
}

/// The interactive login. Puts the new session into `client`.
pub fn login(client: &Client, browser: LoginBrowser) -> Result<()> {
    match browser {
        LoginBrowser::Firefox { profile, system } => firefox_login(client, profile, system),
        LoginBrowser::Chrome => {
            client.set_cookies(browser_login(&client.base)?);
            Ok(())
        }
    }
}

pub fn browser_login(base: &Url) -> Result<CookieStore> {
    let login_server = login_server(base)?;
    let own_login_page = login_server.host_str() == base.host_str();
    let browser = Browser::new(LaunchOptions {
        headless: false,
        window_size: Some((1000, 800)),
        idle_browser_timeout: LOGIN_TIMEOUT,
        ..Default::default()
    })
    .map_err(|e| eyre!("could not start Chrome/Chromium: {e}"))?;
    let tab = browser.new_tab().map_err(|e| eyre!(e))?;
    tab.navigate_to(base.join("openidconnect.php")?.as_str())
        .map_err(|e| eyre!(e))?;

    // Every URL (without query) Chrome visits; cookies are looked up for exactly these,
    // so path-scoped cookies like `/ilias/` and `/realms/hslu/` are included.
    let mut visited = BTreeSet::new();
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    loop {
        if Instant::now() > deadline {
            bail!("login timed out after {} seconds", LOGIN_TIMEOUT.as_secs());
        }
        thread::sleep(Duration::from_millis(300));
        let Ok(mut url) = Url::parse(&tab.get_url()) else {
            continue;
        };
        if !url.scheme().starts_with("http") {
            continue;
        }
        let past_login = past_login(&url, base);
        url.set_query(None);
        url.set_fragment(None);
        let left_ilias = visited
            .iter()
            .any(|u: &Url| u.host_str() != base.host_str());
        visited.insert(url);
        if past_login && (left_ilias || own_login_page) {
            break;
        }
    }

    // The login server's page may have redirected on to edu-ID before we polled it.
    visited.insert(login_server.clone());
    let urls = visited.iter().map(Url::to_string).collect();
    let keep = [base.host_str(), login_server.host_str()];
    let cookies = tab
        .call_method(Network::GetCookies { urls: Some(urls) })
        .map_err(|e| eyre!(e))?
        .cookies;

    let mut store = CookieStore::default();
    for c in cookies {
        if !keep.iter().flatten().any(|h| cookie_matches(&c.domain, h)) {
            continue;
        }
        insert(
            &mut store,
            c.name,
            c.value,
            &c.domain,
            &c.path,
            c.secure,
            c.http_only,
        )?;
    }
    Ok(store)
}

/// The login in Firefox, so its password manager (an extension such as Proton Pass) can
/// fill in the form. Opens ILIAS' login in the default browser if `system`, else in Firefox
/// (with the chosen profile), and waits until the
/// user's Firefox profile holds a working login at ILIAS' login server (HSLU's Keycloak),
/// then gets an ILIAS session of its own with those cookies, as the silent re-login does.
/// If Firefox is logged in at Keycloak already, nothing opens.
///
/// Firefox' ILIAS cookies are never taken: ILIAS keeps the state of a login under way in
/// its session, so using Firefox' `PHPSESSID` here would overwrite the state of the login
/// in Firefox, and ILIAS would refuse it ("Login mittels OpenID Connect fehlgeschlagen").
pub fn firefox_login(client: &Client, profile: Option<PathBuf>, system: bool) -> Result<()> {
    let chosen = profile.is_some();
    let base = &client.base;
    let login_server = login_server(base)?;
    let Some(login_host) = login_server
        .host_str()
        .filter(|&h| Some(h) != base.host_str())
    else {
        bail!("the login with Firefox needs an ILIAS that logs in through OpenID Connect");
    };
    let hosts = [login_host];
    let profile = firefox::profile(profile)?;
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    let mut tried = None;
    let mut opened = false;
    loop {
        let mut cookies = firefox::cookies(&profile, &hosts)?;
        cookies.retain(|c| !login_in_progress(&c.name));
        // Ask ILIAS only when Firefox' cookies have changed since the last try.
        if !cookies.is_empty() && tried.as_ref() != Some(&cookies) {
            if logged_in_with(client, &cookies)? {
                return Ok(());
            }
            tried = Some(cookies);
        }
        if !opened {
            let url = base.join("openidconnect.php")?;
            if system {
                open::external(url.as_str().as_ref())
                    .map_err(|e| eyre!("could not open the browser: {e}"))?;
            } else {
                firefox::open(&url, chosen.then_some(profile.as_path()))?;
            }
            opened = true;
        }
        if Instant::now() > deadline {
            bail!(
                "no login in Firefox ({}) after {} seconds. Firefox saves its session \
                 only while you use it: after logging in, click into its window",
                profile.display(),
                LOGIN_TIMEOUT.as_secs()
            );
        }
        thread::sleep(Duration::from_secs(2));
    }
}

/// Keycloak's cookies of a login under way (not of the finished one). Left out of what is
/// taken from Firefox, so the silent re-login starts a login of its own at Keycloak and
/// can't spoil the one the user may be in the middle of in Firefox.
fn login_in_progress(name: &str) -> bool {
    name.starts_with("AUTH_SESSION_ID") || name.starts_with("KC_")
}

/// Puts Firefox' login server cookies into `client` and runs the session check, which gets
/// a new ILIAS session with them if Firefox' Keycloak login (`KEYCLOAK_IDENTITY`) is alive.
fn logged_in_with(client: &Client, cookies: &[firefox::Cookie]) -> Result<bool> {
    let mut store = CookieStore::default();
    for c in cookies {
        insert(
            &mut store,
            c.name.clone(),
            c.value.clone(),
            &c.host,
            &c.path,
            c.secure,
            c.http_only,
        )?;
    }
    client.set_cookies(store);
    client.check_session()
}

/// Adds a browser's cookie for `domain` (leading dot = also subdomains) to `store`.
fn insert(
    store: &mut CookieStore,
    name: String,
    value: String,
    domain: &str,
    path: &str,
    secure: bool,
    http_only: bool,
) -> Result<()> {
    let host = domain.trim_start_matches('.').to_string();
    let mut raw = RawCookie::build((name, value))
        .path(path.to_string())
        .secure(secure)
        .http_only(http_only);
    // A leading dot means "valid for subdomains too"; otherwise keep it host-only.
    if domain.starts_with('.') {
        raw = raw.domain(host.clone());
    }
    let request_url = Url::parse(&format!("https://{host}{path}"))?;
    // Rejected cookies (e.g. for unrelated domains) are simply skipped.
    let _ = store.insert_raw(&raw.build(), &request_url);
    Ok(())
}

/// Whether Chrome is on ILIAS, on anything but its login pages.
fn past_login(url: &Url, base: &Url) -> bool {
    url.host_str() == base.host_str()
        && !url.path().ends_with("openidconnect.php")
        && !url.path().ends_with("login.php")
        && !url
            .query()
            .is_some_and(|q| q.to_ascii_lowercase().contains("baseclass=ilstartupgui"))
}

/// Where ILIAS sends the browser to log in (e.g. HSLU's Keycloak), without following the
/// redirect. Returned without query, as used for cookie lookups.
fn login_server(base: &Url) -> Result<Url> {
    let http = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = http.get(base.join("openidconnect.php")?).send()?;
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|l| l.to_str().ok())
        .ok_or_else(|| {
            eyre!("ILIAS did not redirect to a login server (is OpenID Connect enabled?)")
        })?;
    let mut url = base.join(location)?;
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// Whether a cookie for `domain` (leading dot = also subdomains) is sent to `host`.
pub fn cookie_matches(domain: &str, host: &str) -> bool {
    let domain = domain.trim_start_matches('.');
    host == domain || host.ends_with(&format!(".{domain}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_ends_past_the_login_pages_of_ilias() {
        let base = Url::parse("http://localhost:8080/").unwrap();
        let past = |url: &str| past_login(&Url::parse(url).unwrap(), &base);
        assert!(past(
            "http://localhost:8080/ilias.php?baseClass=ilDashboardGUI"
        ));
        assert!(!past("http://localhost:8080/openidconnect.php"));
        assert!(!past("http://localhost:8080/login.php"));
        assert!(!past(
            "http://localhost:8080/ilias.php?baseClass=ilstartupgui&cmd=showLoginPage"
        ));
        assert!(!past("https://keycloak.example/realms/hslu"));
    }

    #[test]
    fn leaves_out_the_cookies_of_a_login_under_way() {
        for name in ["AUTH_SESSION_ID", "AUTH_SESSION_ID_LEGACY", "KC_RESTART"] {
            assert!(login_in_progress(name), "{name}");
        }
        for name in ["KEYCLOAK_IDENTITY", "KEYCLOAK_SESSION", "PHPSESSID"] {
            assert!(!login_in_progress(name), "{name}");
        }
    }

    #[test]
    fn keeps_only_ilias_and_login_server_cookies() {
        let keep = ["elearning.hslu.ch", "keycloak.hslu.ch"];
        let kept = |domain: &str| keep.iter().any(|h| cookie_matches(domain, h));
        assert!(kept("elearning.hslu.ch"));
        assert!(kept("keycloak.hslu.ch"));
        assert!(kept(".hslu.ch"));
        assert!(!kept("login.eduid.ch"));
        assert!(!kept(".eduid.ch"));
        assert!(!kept("evilhslu.ch"));
    }
}
