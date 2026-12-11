//! Reads the cookies of a few sites from the user's own Firefox profile, for the login in
//! Firefox (see [`crate::auth::firefox_login`]), and finds out or opens that browser.
//!
//! Firefox keeps cookies with an expiry date in `cookies.sqlite` (plus its write-ahead log
//! `cookies.sqlite-wal`), and session cookies, such as ILIAS' `PHPSESSID` and Keycloak's
//! `KEYCLOAK_IDENTITY`, only in memory and in its crash-recovery file
//! `sessionstore-backups/recovery.jsonlz4`, which it rewrites about every 15 seconds. Both are
//! read here. The database is copied into the app's private folder first, because Firefox
//! keeps the original open, and the copy is deleted right after.
//!
//! Only cookies of the default container are taken (no private windows, no containers, no
//! cookies partitioned under another site), and only those sent to the hosts asked for.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::SystemTime;

use color_eyre::{Result, eyre::bail, eyre::eyre};
use serde::Deserialize;

use crate::auth::cookie_matches as sent_to;
use crate::session;

/// One cookie as Firefox stores it. `host` has a leading dot for domain cookies.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cookie {
    pub host: String,
    pub path: String,
    pub name: String,
    pub value: String,
    pub secure: bool,
    pub http_only: bool,
}

/// The Firefox profile to read: `chosen` (the setting or `ILIAS_FIREFOX_PROFILE`), else the
/// profile that was used last (the one whose cookies changed most recently) in Firefox'
/// usual folders.
pub fn profile(chosen: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(dir) = chosen {
        if !is_profile(&dir) {
            bail!(
                "not a Firefox profile (no cookies.sqlite): {}",
                dir.display()
            );
        }
        return Ok(dir);
    }
    roots()
        .iter()
        .filter_map(|root| fs::read_dir(root).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| is_profile(dir))
        .max_by_key(|dir| last_used(dir))
        .ok_or_else(|| {
            eyre!(
                "no Firefox profile found; set its folder (see about:profiles) in the settings (c)"
            )
        })
}

/// The system's default web browser, as the system names it (e.g.
/// `org.mozilla.firefox.desktop`, `FirefoxURL-308046B0AF4A39CB`); `None` if it can't be
/// found out. Asked once.
pub fn default_browser() -> Option<&'static str> {
    static BROWSER: OnceLock<Option<String>> = OnceLock::new();
    BROWSER.get_or_init(ask_default_browser).as_deref()
}

/// Whether the default browser is Firefox, whose cookies the login can read.
pub fn is_default_browser() -> bool {
    default_browser().is_some_and(is_firefox)
}

fn is_firefox(browser: &str) -> bool {
    browser.to_ascii_lowercase().contains("firefox")
}

fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn ask_default_browser() -> Option<String> {
    if cfg!(target_os = "macos") {
        let handlers = output(
            "defaults",
            &[
                "read",
                "com.apple.LaunchServices/com.apple.launchservices.secure",
                "LSHandlers",
            ],
        )?;
        mac_https_handler(&handlers)
    } else if cfg!(windows) {
        let key =
            r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice";
        let out = output("reg", &["query", key, "/v", "ProgId"])?;
        let line = out.lines().find(|l| l.contains("ProgId"))?;
        line.split_whitespace().last().map(str::to_owned)
    } else {
        let out = output("xdg-settings", &["get", "default-web-browser"])?;
        Some(out.trim().to_owned()).filter(|b| !b.is_empty())
    }
}

/// The app for `https` in macOS' Launch Services handlers (`defaults read` output).
fn mac_https_handler(handlers: &str) -> Option<String> {
    handlers
        .split('}')
        .find(|entry| entry.contains("LSHandlerURLScheme = https;"))?
        .lines()
        .find_map(|line| line.trim().strip_prefix("LSHandlerRoleAll = "))
        .map(|app| app.trim_end_matches(';').trim_matches('"').to_owned())
}

/// Opens `url` in Firefox, even if it is not the default browser: in `profile` if one is
/// chosen (a running Firefox with that profile opens it in a new tab).
pub fn open(url: &url::Url, profile: Option<&Path>) -> Result<()> {
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    if let Some(profile) = profile {
        args.extend(["--profile".into(), profile.as_os_str().to_owned()]);
    }
    args.push(url.as_str().into());
    let candidates: Vec<(PathBuf, Vec<&str>)> = if cfg!(target_os = "macos") {
        // `open` hands the arguments to a running Firefox, or starts it with them.
        vec![("open".into(), vec!["-a", "Firefox", "--args"])]
    } else if cfg!(windows) {
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
        let installed = program_files.map(|p| p.join("Mozilla Firefox").join("firefox.exe"));
        installed
            .into_iter()
            .map(|p| (p, vec![]))
            .chain([("firefox.exe".into(), vec![])])
            .collect()
    } else {
        vec![
            ("firefox".into(), vec![]),
            ("flatpak".into(), vec!["run", "org.mozilla.firefox"]),
        ]
    };
    for (program, before) in candidates {
        if Command::new(&program)
            .args(&before)
            .args(&args)
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }
    bail!("could not start Firefox; is it installed?")
}

/// Whether `dir` is a Firefox profile folder.
pub fn is_profile(dir: &Path) -> bool {
    dir.join("cookies.sqlite").is_file()
}

/// The folders Firefox keeps its profiles in, per OS and packaging.
fn roots() -> Vec<PathBuf> {
    let Some(home) = directories::UserDirs::new().map(|d| d.home_dir().to_path_buf()) else {
        return Vec::new();
    };
    if cfg!(target_os = "macos") {
        vec![home.join("Library/Application Support/Firefox/Profiles")]
    } else if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let appdata = appdata.unwrap_or_else(|| home.join("AppData/Roaming"));
        vec![appdata.join("Mozilla/Firefox/Profiles")]
    } else {
        [
            ".config/mozilla/firefox",
            ".mozilla/firefox",
            ".var/app/org.mozilla.firefox/config/mozilla/firefox",
            ".var/app/org.mozilla.firefox/.mozilla/firefox",
            "snap/firefox/common/.mozilla/firefox",
        ]
        .iter()
        .map(|dir| home.join(dir))
        .collect()
    }
}

fn last_used(profile: &Path) -> SystemTime {
    [
        "cookies.sqlite",
        "cookies.sqlite-wal",
        "sessionstore-backups/recovery.jsonlz4",
    ]
    .iter()
    .filter_map(|file| fs::metadata(profile.join(file)).ok()?.modified().ok())
    .max()
    .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The cookies of `profile` that Firefox would send to any of `hosts`, sorted.
pub fn cookies(profile: &Path, hosts: &[&str]) -> Result<Vec<Cookie>> {
    let mut all = stored_cookies(profile)?;
    // Missing until Firefox has written it once; then only the stored cookies count.
    if let Ok(bytes) = fs::read(profile.join("sessionstore-backups/recovery.jsonlz4")) {
        all.extend(session_cookies(&bytes)?);
    }
    all.retain(|c| hosts.iter().any(|h| sent_to(&c.host, h)));
    all.sort();
    // A cookie in both files: the database has it, the session file an older copy (or the
    // other way round); either works, keep one.
    all.dedup_by(|a, b| (&a.host, &a.path, &a.name) == (&b.host, &b.path, &b.name));
    Ok(all)
}

/// The cookies with an expiry date, from a private copy of `cookies.sqlite`.
fn stored_cookies(profile: &Path) -> Result<Vec<Cookie>> {
    let dir = session::dirs()?.data_dir().join("firefox-cookies");
    session::private_dir(&dir)?;
    let copy = dir.join("cookies.sqlite");
    let result = (|| {
        fs::copy(profile.join("cookies.sqlite"), &copy)?;
        // Recent cookies are often still only in the write-ahead log.
        let wal = profile.join("cookies.sqlite-wal");
        if wal.is_file() {
            fs::copy(wal, dir.join("cookies.sqlite-wal"))?;
        }
        read_database(&copy)
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

fn read_database(path: &Path) -> Result<Vec<Cookie>> {
    let db = rusqlite::Connection::open(path)?;
    let now_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis() as i64;
    let mut query = db.prepare(
        "SELECT host, path, name, value, isSecure, isHttpOnly, expiry FROM moz_cookies \
         WHERE originAttributes = ''",
    )?;
    let rows = query.query_map([], |row| {
        Ok((
            Cookie {
                host: row.get(0)?,
                path: row.get(1)?,
                name: row.get(2)?,
                value: row.get(3)?,
                secure: row.get::<_, i64>(4)? != 0,
                http_only: row.get::<_, i64>(5)? != 0,
            },
            row.get::<_, i64>(6)?,
        ))
    })?;
    let mut cookies = Vec::new();
    for row in rows {
        let (cookie, expiry) = row?;
        if expiry_ms(expiry) > now_ms {
            cookies.push(cookie);
        }
    }
    Ok(cookies)
}

/// Firefox stored the expiry in seconds, newer versions in milliseconds.
fn expiry_ms(expiry: i64) -> i64 {
    if expiry < 100_000_000_000 {
        expiry.saturating_mul(1000)
    } else {
        expiry
    }
}

#[derive(Deserialize)]
struct SessionStore {
    #[serde(default)]
    cookies: Vec<SessionCookie>,
}

#[derive(Deserialize)]
struct SessionCookie {
    host: String,
    #[serde(default)]
    path: String,
    name: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    secure: bool,
    #[serde(default)]
    httponly: bool,
    #[serde(default, rename = "originAttributes")]
    origin_attributes: serde_json::Map<String, serde_json::Value>,
}

/// The session cookies in Firefox' session file (`mozLz40\0`, the size, then an LZ4 block
/// of JSON).
fn session_cookies(file: &[u8]) -> Result<Vec<Cookie>> {
    let json = decompress(file)?;
    let store: SessionStore = serde_json::from_slice(&json)?;
    Ok(store
        .cookies
        .into_iter()
        .filter(|c| c.origin_attributes.values().all(is_default))
        .map(|c| Cookie {
            host: c.host,
            path: if c.path.is_empty() {
                "/".into()
            } else {
                c.path
            },
            name: c.name,
            value: c.value,
            secure: c.secure,
            http_only: c.httponly,
        })
        .collect())
}

/// Whether an origin attribute is the default one: no container, not private, no partition.
fn is_default(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Number(n) => n.as_u64() == Some(0),
        serde_json::Value::String(s) => s.is_empty(),
        serde_json::Value::Bool(b) => !b,
        serde_json::Value::Null => true,
        _ => false,
    }
}

fn decompress(file: &[u8]) -> Result<Vec<u8>> {
    let Some(rest) = file.strip_prefix(b"mozLz40\0") else {
        bail!("not a Firefox session file");
    };
    let (size, block) = rest
        .split_at_checked(4)
        .ok_or_else(|| eyre!("session file cut off"))?;
    let size = u32::from_le_bytes(size.try_into()?) as usize;
    if size > 512 * 1024 * 1024 {
        bail!("session file too big");
    }
    Ok(lz4_flex::block::decompress(block, size)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_session_cookies_of_the_default_container() {
        let json = br#"{"windows":[],"cookies":[
            {"host":"elearning.hslu.ch","path":"/ilias/","name":"PHPSESSID","value":"a",
             "secure":true,"httponly":true,"originAttributes":{"userContextId":0,
             "privateBrowsingId":0,"partitionKey":"","firstPartyDomain":""}},
            {"host":"elearning.hslu.ch","path":"/","name":"PHPSESSID","value":"b",
             "originAttributes":{"userContextId":2}},
            {"host":".hslu.ch","name":"x","value":"c",
             "originAttributes":{"partitionKey":"(https,example.com)"}}
        ]}"#;
        let mut file = b"mozLz40\0".to_vec();
        file.extend((json.len() as u32).to_le_bytes());
        file.extend(lz4_flex::block::compress(json));
        let cookies = session_cookies(&file).unwrap();
        assert_eq!(
            cookies,
            [Cookie {
                host: "elearning.hslu.ch".into(),
                path: "/ilias/".into(),
                name: "PHPSESSID".into(),
                value: "a".into(),
                secure: true,
                http_only: true,
            }]
        );
        assert!(session_cookies(b"not lz4").is_err());
    }

    #[test]
    fn finds_firefox_as_the_default_browser() {
        assert!(is_firefox("org.mozilla.firefox.desktop"));
        assert!(is_firefox("FirefoxURL-308046B0AF4A39CB"));
        assert!(!is_firefox("google-chrome.desktop"));
        let handlers = r#"(
        {
        LSHandlerRoleAll = "com.google.chrome";
        LSHandlerURLScheme = mailto;
    },
        {
        LSHandlerPreferredVersions = { LSHandlerRoleAll = "-"; };
        LSHandlerRoleAll = "org.mozilla.firefox";
        LSHandlerURLScheme = https;
    }
)"#;
        assert_eq!(
            mac_https_handler(handlers).as_deref(),
            Some("org.mozilla.firefox")
        );
    }

    #[test]
    fn reads_both_expiry_units() {
        assert_eq!(expiry_ms(1_796_910_704), 1_796_910_704_000);
        assert_eq!(expiry_ms(1_796_910_704_451), 1_796_910_704_451);
    }
}
