# Architecture

This document covers how ilias-tui logs in, how it gets data out of ILIAS, and how the TUI
is put together, so you can change or extend it.

```
src/
├── main.rs              CLI commands, config, startup login (connect)
├── icons.rs             Nerd Font glyph + colour per object/file type
├── theme.rs             Dark and light palettes, custom colours and UI glyphs; the one place to restyle
├── auth.rs              Interactive login in Chrome, or in the system browser → CookieStore
├── firefox.rs           Reads the ILIAS/Keycloak cookies from the user's Firefox profile
├── session.rs           Cookie jar ⇄ private JSON file
├── clipboard.rs         `y`: copy a permalink (pbcopy on macOS, clip on Windows, else the terminal's OSC 52)
├── sync/                Sync whole courses: model → diff → ops → executor
│   ├── mod.rs           One sync: crawl, scan, diff, settle the base, run the downloads
│   ├── model.rs         Base (the saved files and folders), Remote and Local snapshots
│   ├── diff.rs          The pure three-way diff: one decision per path, then the passes
│   ├── ops.rs           Op: what to do about one path, and why something is kept or a conflict
│   ├── run.rs           The executor: re-check, do, update the base, journal
│   ├── report.rs        Status line, report sections and the review, built from ops
│   ├── local.rs         Your side: what is in a local folder (ignore list), and your Trash
│   ├── ask.rs           Two-way: the mass-change brake, the question for your Trash
│   ├── journal.rs       Two-way: every write, one JSON line each
│   └── tests.rs         (and model/, diff/, run/ tests.rs)
├── cache.rs             Parsed pages on disk, for instant display (stale-while-revalidate)
├── seen.rs              What's new: page diff, and the unseen items per course on disk
├── ilias/
│   ├── mod.rs           HTTP client: session check, silent re-login, pages, downloads
│   ├── my_courses.rs    My courses: course list + favourites + To-Do, assembled
│   ├── pages.rs         The seam for page requests: Https, and FakeIlias for tests
│   ├── parse/           HTML → Page { tabs, blocks } (ILIAS 10 markup)
│   │   ├── mod.rs       parse_page, links → (Kind, Id), breadcrumb
│   │   ├── model.rs     Item, Tab, Post, Block, Page
│   │   ├── walker.rs    The content column → headings, text, items, text links
│   │   ├── forum.rs     Thread posts; New Thread and Reply forms
│   │   ├── exercise.rs  Submission item, handed-in files, upload and delete forms
│   │   ├── container.rs Forms of courses and folders (upload, Add New Item, Delete)
│   │   ├── dashboard.rs Favourites, To-Do, course in a breadcrumb, dates
│   │   ├── rights.rs    Rights: what the page lets you change (upload, Add New Item, Delete)
│   │   ├── show_more.rs "Show more" buttons
│   │   ├── submissions.rs An assignment's submissions page: participants, assignments as tabs
│   │   ├── versions.rs  A file's Versions tab: its versions, "Replace File" and its form
│   │   ├── html.rs      Selectors, visible text, link base
│   │   └── tests.rs
│   ├── write.rs         The write guard, favourites, logout; every other write is in write/
│   └── write/
│       ├── exercise.rs  Handing in, deleting a handed-in file
│       ├── container.rs Courses and folders: uploading files, replacing a file, new folders, into the trash
│       └── forum.rs     New threads and replies
├── action.rs            Action enum (the app's messages)
├── compose.rs           Forum posts: text from $EDITOR (TUI suspended), the question before sending
├── keymap.rs            Keys of the main view → Command, with their help text
├── app/
│   ├── mod.rs           Event loop, startup, key routing, dispatch (refuse → effect → broadcast)
│   ├── effects.rs       What each action does: one method per effect (load, sync, …)
│   └── tests.rs
└── components/
    ├── mod.rs           Component trait
    ├── browser/         Course/folder list with navigation stack
    │   ├── mod.rs       State, mouse, reactions to actions
    │   ├── commands.rs  What each key command does
    │   ├── level.rs     One opened page: items, filter, selection, laid out as rows
    │   ├── rows.rs      How rows look (items, text, headings, posts, To-Do)
    │   ├── draw.rs      Header, tabs, page and To-Do panel; click areas
    │   └── tests.rs
    ├── filter.rs        `/` search bar + matching
    ├── status_bar.rs    Footer messages
    ├── report.rs        The sync report; after a two-way sync the review (ticks, Enter, Esc)
    ├── confirm.rs       Yes/no dialog in front of every write: icon and title by kind, `y`/`n` buttons
    ├── pick_files.rs    Asks for the files to hand in (`H`) or upload (`u`)
    ├── complete.rs      `Tab` in that dialog: completes the path being typed, as a shell does
    ├── prompt.rs        Asks for a line of text (a new folder's name; posts without $EDITOR)
    └── help.rs          Key binding overlay
```

## 1. Authentication

### Why not an API?

- **No usable API token.** ILIAS uses OpenID Connect only to log you in. Once you're in,
  it gives you a normal PHP session cookie, and none of its pages accept Bearer tokens.
  So even if we had a Keycloak token, ILIAS wouldn't take it.
- **SOAP and WebDAV are out.** Both need a local ILIAS password to log in, which SSO
  accounts don't have. SOAP would also take a browser session as its `sid`
  (`<PHPSESSID>::<client>`; tried on the local test ILIAS), but on HSLU every SOAP call
  fails with HTTP 500 and an empty answer, with a real session and a made-up one alike
  (`soap/server.php`, checked 2026-11-09). Its WSDL is served all the same.

The only reliable credential is therefore the **browser session**.

### The HSLU login chain

These redirects were observed on `elearning.hslu.ch`:

```mermaid
sequenceDiagram
    participant T as ilias-tui
    participant I as ILIAS (elearning.hslu.ch/ilias)
    participant K as Keycloak (keycloak.hslu.ch/realms/hslu)
    participant E as Switch edu-ID
    T->>I: GET openidconnect.php
    I-->>T: 302 → Keycloak /auth (client_id=hslu_ilias_prod, PKCE)
    T->>K: GET /protocol/openid-connect/auth
    alt Keycloak SSO session cookie valid
        K-->>T: 302 → openidconnect.php?code=…
    else no session
        K->>E: SAML/OIDC login (password + 2FA)
        E-->>K: assertion
        K-->>T: 302 → openidconnect.php?code=…
    end
    T->>I: GET openidconnect.php?code=…
    I-->>T: 302 + PHPSESSID (logged in)
```

### First login (`auth::browser_login`)

1. `headless_chrome` starts a **visible** Chrome with a fresh, temporary profile and opens
   `openidconnect.php`.
2. The user logs in normally. We poll the tab URL every 300 ms and remember each URL we see
   (without its query string).
3. We stop once Chrome has left ILIAS and come back to an ILIAS page that is neither
   `login.php` nor `openidconnect.php`.
4. We fetch the cookies for every URL we saw via CDP `Network.getCookies`. Passing the full
   URLs matters: ILIAS cookies are scoped to `/ilias/` and Keycloak's to `/realms/hslu/`.
5. The cookies are copied into a `cookie_store::CookieStore`.

### Login in Firefox (`auth::firefox_login`)

With the setting **Login browser** (`ILIAS_LOGIN_BROWSER`) on `system` or `firefox`, so that
the user's password manager works. `system` is used only if the default browser is
Firefox (`firefox::default_browser`: `xdg-settings` on Linux, Launch Services on macOS, the
`https` UserChoice on Windows); otherwise it is the Chrome window.

1. `firefox::profile` takes the profile set in the settings (or `ILIAS_FIREFOX_PROFILE`),
   else the one whose cookies changed last.
2. Every 2 s, `firefox::cookies` reads the cookies of the login server (never ILIAS'):
   those with an expiry from a private copy of `cookies.sqlite` (with its `-wal`), session
   cookies (`PHPSESSID`, `KEYCLOAK_IDENTITY`) from `sessionstore-backups/recovery.jsonlz4`
   (`mozLz40\0`, a size, an LZ4 block of JSON). Firefox rewrites that file about every
   15 s while it is in use. Only the default container is read.
3. Keycloak's cookies of a login under way (`AUTH_SESSION_ID`, `KC_…`) are dropped, so the
   check below can't spoil a login the user is in the middle of.
4. Whenever the cookies changed, they go into the jar and the normal `check_session` runs:
   a live `KEYCLOAK_IDENTITY` gets an ILIAS session of our own silently. Firefox'
   `PHPSESSID` is never used: ILIAS keeps the OIDC `state` of a login under way in the
   PHP session, so starting a login with it would break the one in Firefox. The first
   check happens before anything opens, so a Firefox that is logged in already needs no
   browser at all; otherwise `openidconnect.php` opens in the default browser
   (`open::external`, for `system`) or in Firefox (`firefox::open`, with `--profile` if
   one is set).

Why not hand the login code over instead: ILIAS' OIDC library redeems the code before it
checks the `state`, so the browser's own (failing) visit of the callback would use it up.

### Persisting (`session.rs`)

- The whole jar is stored as JSON in `<data dir>/<ilias host>.json`, created with mode
  `0600` (readable only by you):
  - macOS: `~/Library/Application Support/ch.ilias-tui.ilias-tui/`
  - Linux: `~/.local/share/ilias-tui/`
- This includes *session* cookies, which a browser would normally throw away. They are
  exactly the ones we need.
- `ilias-tui logout` deletes the file.
- The jar is saved after every login and when the TUI quits.
- The OS keychain was tried first and dropped: macOS ties a keychain item to the exact
  binary that created it, so after every `cargo build` the new binary could no longer read
  the session.

### Staying logged in (`ilias::Client`)

- `is_logged_in(page)`: the final URL is on the ILIAS host, it isn't `login.php`, and the
  HTML has no `cmd=force_login` link. Anonymous ILIAS pages always have that link.
- `silent_login()`: a plain `GET openidconnect.php` with redirects followed. If the Keycloak
  cookie is still valid, the whole chain from the diagram runs without a browser.
- `get_authed(url)`: fetch the page. If we're logged out, run `silent_login` and try once
  more. If that fails too, return `session expired: press L to log in again`.

`check_session` is the session check: logged in or not, renewing silently if possible. It
reads the course list to find out, and keeps that page (`checked_courses`); the next
`Client::course_list` / `my_courses` takes it once instead of fetching it again.

- **TUI** (`App::start`): the TUI comes up at once with My courses from the cache and runs
  the check on a worker. While it runs (`App::checking`), cached pages show without their
  background refresh, and My courses without a cached copy waits for it. Then the check
  sends `LoggedIn` (the browser reloads the page on screen and marks the levels below out
  of date), `Login` (session expired: Chrome opens) or `Offline` (ILIAS unreachable).
- **CLI** (`main::connect`): runs the check first and falls back to the browser login.

## 2. Reading ILIAS (`ilias/parse/`)

ILIAS 10 renders HTML on the server. `parse_page` turns a page into a `Page`:

```rust
pub struct Page { pub tabs: Vec<Tab>, pub blocks: Vec<Block>, pub todo: Vec<Todo> }
pub enum Block {
    Heading(String),                              // h1–h4, page-editor headings
    Text(String),                                 // one paragraph / line of page text
    Items { title: String, items: Vec<Item> },    // an item group / content block
    Post(Post),                                   // a forum post (author, date, title, body, depth, unread)
}
pub struct Item {
    kind: Kind,       // Course, Folder, File, Assignment, Thread, Link, … or Other("wiki")
    id: Id,           // Ref(ref_id) | Assignment(n) | Thread(n) | Local(hash of a link)
    title, url,
    description,      // e.g. "Introduction to Examples"
    properties,       // e.g. ["pdf", "1.2 MB", "1. Mar 2026, 10:00"]
}
pub struct Todo { assignment: Item, course, deadline, due, urgency }   // My courses' To-Do
```

- **Kinds and ids** (`parse/model.rs`): `Kind` is ILIAS' type, `Id` says what kind of
  number identifies the item. Only `Id::Ref` is a reference id: permalinks, favourites and
  the crawl use it. Assignments and threads have numbers of their own, and what ilias-tui
  identifies by a link (attachments, handed-in files, text links, the Submission entry) gets
  `Id::Local`, a hash with the top bit set. `parse_target` is the one place that decides an
  id's type. On disk nothing changed: the cache stores `kind` as ILIAS' code and the id as
  `ref_id` (`Stored`), and the base of saved files and the seen file use `Id::key()`, the same
  number. To-Do entries cached in the old shape are skipped until the refresh.

- **Tabs**: `#ilTab > li[id^=tab_]`. The active one has class `active`. Screen-reader text
  like "(Ausgewählte)" is removed.
- **Content**: `Walker` goes through `#il_center_col` in document order:
  - `.ilContainerBlock` / `.il-item-group` become `Items` blocks, titled by their header.
  - Headings become `Heading`.
  - Other block elements (`p`, `div`, `li`, …) become `Text` paragraphs.
  - It skips scripts, modals, action dropdowns, hidden elements and screen-reader text.
  - `form-group` rows (the Info tab) become `Label: value`.
- **Links in page text**: an `<a>` in text (not an item title) becomes a `link` item
  (`Walker::text_link`: title = link text, description = URL, id = a hash of the URL) and
  follows its paragraph in an untitled `Items` block, so the list keys reach it. Only
  `http(s)` links, each once per page, and none that `write::is_write` flags. `Enter` and `o`
  send `OpenInBrowser`; `App` turns an ILIAS link into `OpenLink` at once, asks first (`Ask`
  → `OpenLink`) for any other web link (also offline: it sends nothing to ILIAS), and
  refuses everything else. Forum posts still show text only.
- **Forum threads**: a page with `.ilFrmPostRow` rows is a thread; it becomes one `Post`
  block per row. The reply depth comes from the `ilFrmPost-level-N` class. A post is unread
  when its title links to `cmd=markPostRead`; that link is never followed. Viewing a thread
  does not mark posts as read on ILIAS (checked on HSLU).
- **Dashboard**: `parse_dashboard` reads two blocks: favourites (`block_dash_fav`, tiles:
  `.il-card` with a `.card-title a`) and To-Do (`block_pdtasks`, assignments with an
  upcoming deadline).
- **My courses** (`ilias/my_courses.rs`, see [CONTEXT.md](../CONTEXT.md)) is the one
  module that knows what the start page is made of. Callers use `Client::my_courses()`
  (the complete page) or `Client::course_list()` (where a deep search on My courses
  starts; no dashboard). Inside:
  - the course list and the dashboard are fetched in parallel; a failed dashboard still
    leaves the course list;
  - each To-Do exercise's page is fetched for its course (`course_title`, in parallel);
  - `assemble(course list, dashboard, now)` puts the year groups newest first
    (`newest_first`), the favourites on top with full course names, and the To-Do in
    `Page::todo`, soonest first with "due in …". Tests cover the whole page through it.
  
  `Page::todo` is apart from the blocks, so filters and deep search never see it.
  `Browser::draw_todo` shows it as a panel to the right (below on terminals narrower than
  100 columns); `Tab` on a page without tabs moves the keys into it (`todo_focus`).
- **Show more lists** (`Client::page`, `parse::show_more`): a container with a block
  limit lists only the first items of each block, then a "Show more" button
  (`li.ilContainerShowMore`). Its address is only in its script,
  `il.Container.initShowMore('<button id>', '<block>', 'ilias.php?…cmd=renderBlockAsynch&type=<block>…')`.
  The button POSTs the list ids of the items already shown (`ids[]=lg_div_<ref_id>_pref_<parent>`)
  and gets the next batch as a block fragment, with another button if there are more.
  `Client::show_all` does the same until no button is left (at most `MAX_SHOW_MORE`
  requests) and puts each batch after the last item shown (`Page::insert_after`, files get
  that item's folder path). Every caller of `Client::page` (browsing, sync, deep search)
  gets the complete list. A button it can't read, or a list it can't finish, adds a
  `CUT_SHORT` line to the page instead of leaving items missing silently. This POST only
  reads; `Client::more_items` sends it only to this ILIAS and only with
  `cmd=renderBlockAsynch`, and it is the one POST outside `write.rs`.
- **Rights** (`parse/rights.rs`, see [CONTEXT.md](../CONTEXT.md)): `parse_page` fills
  `Page::rights` from the page's own menus and forms, only those for the page itself (its
  reference id, from `goto.php/<kind>/<ref_id>` or the `ref_id` after ILIAS' redirect):
  `upload` from an upload form (`cmdClass=ilObjFileGUI`, `fallbackCmd=uploadFiles`), `create`
  from the "Add New Item" links (`cmd=create&new_type=<kind>`), `delete` from the item action
  menus' Delete buttons (`data-action` with `cmd=delete&item_ref_id=<n>`). Batches loaded
  through "Show more" add their items' deletes. Rights only enable keys; every write reads
  its form again from a fresh page (forms carry one-time tokens). A cached page without
  rights (older versions) has none. `ilias-tui show` prints them.
- **Favourite links**: `Walker::item` keeps the item's own `cmd=addToDesk` /
  `cmd=removeFromDesk` link from its action menu (`favorite_toggle`, only if its
  `item_ref_id` is the item's) and sets `favorite` when it is a remove link.
  `ilias/write.rs` (`Client::toggle_favorite`) checks the link again (https, same host,
  one of those two commands, same item) and GETs it, unless `ILIAS_DRY_RUN=1`. After a
  change, `Browser` reloads the page on screen and marks hidden levels that list the item,
  and My courses, as *out of date*; they reload once they are on screen again.
- **Handing in** (`H`, `Client::hand_in`): the `hand_in` dialog asks for a path, then `Ask`
  asks to confirm. The client reads the assignment's upload form, checks that both addresses
  are for that assignment on this ILIAS, posts the file (`Pages::post`; ILIAS stores it now),
  then posts the form's finishing step and checks that the file is listed.
- **Uploading files** (`u`, `Client::upload_files`): `Browser` offers it only on a page whose
  rights include `upload`, and sends `AskUpload` with the place (the breadcrumb). The
  `pick_files` dialog takes one or more paths (quoted, escaped, or dropped on the terminal),
  and `Ask` names the place and each file's size. `Tab` completes the last path
  (`complete::complete`): the only file or folder it fits (folders get a `/`, a file in the
  upload dialog a space for the next one), else as far as all matches agree, with the
  matches listed below the input. It keeps the path's quote or escapes, needs a full path
  (or `~`), and shows hidden files only for a name starting with a dot. The client reads the container's page
  again and takes its own "Upload Files" form (`parse::files_form`): the form must post to
  `ilObjFileGUI` (`fallbackCmd=uploadFiles`) and its script's upload address must be
  `ilObjFileUploadHandlerGUI&cmd=upload`, both for that ref id on this ILIAS. Files over
  the form's size limit (or more than it takes) are refused before anything is sent. Then,
  as the browser does: each file is posted to the upload address (`file[0]`; ILIAS answers
  with a `file_id`), then the form with title, description and id per file. Last, the page
  is read again and each file must be listed (ILIAS may leave out the extension).
- **New folder** (`n`, `Client::create_folder`): offered where the rights' `create` has
  `fold`; the `prompt` dialog asks for the name, `Ask` for the go-ahead. The client reads
  the container's page again, takes its own "Add New Item" link for a folder
  (`parse::create_link`: `cmd=create`, that ref id, `new_type=fold`, this ILIAS), GETs the
  form it leads to, and checks that the form posts to `ilObjFolderGUI` with
  `fallbackCmd=save` for that ref id and `new_type=fold` (`parse::create_form`). It posts the
  title (and an empty description), then checks that the page lists the folder.
- **Replacing a file** (two-way sync, `Client::replace_file`): offered for files
  whose menu on the container page has Versions (`Rights::versions`: a button to
  `ilFileVersionsGUI` with that file's `ref_id` and no command). The client reads the
  container page again and takes that entry (`parse::versions_link`), reads the tab
  (`parse::versions`: the numbers in `#ilFileVersionsTableGUI`) and its "Replace File"
  (`parse::replace_link`: `cmd=addReplacingVersion`, never `addNewVersion`), then the form
  (`parse::replace_form`): it must post to `ilFileVersionsGUI` with
  `fallbackCmd=createReplacingVersion` and upload to
  `ilFileVersionsUploadHandlerGUI&cmd=upload` with `upload_mode=replace`, all for that file
  on this ILIAS. Files over the form's limit are
  refused. It posts the file (as for uploads), then the form with ILIAS' own title, an
  empty description and the file's id, and checks that the tab lists a higher version
  number (on the local ILIAS 10 it then lists only that one: the earlier versions are
  deleted). `saveVersion`, `createReplacingVersion`, `deleteVersions` and
  `rollbackVersion` are in the write guard's list.
- **Into the trash** (`D`, `Client::delete_item`): offered for the selected item if the
  rights' `delete` has it; `Ask` names title, kind and place and says it goes to the trash.
  The client reads the container's page again and takes that item's Delete from its action
  menu (`parse::delete_link`: `cmd=delete`, the container's `ref_id`, the item's
  `item_ref_id`, this ILIAS; for an item behind "Show more" from its batch,
  `Client::find_in_batches`), GETs it through the write path (its command is a write's) and
  reads ILIAS' question (`parse::confirm_delete`): a modal whose form posts to
  `fallbackCmd=confirmedDelete` for that container, with the item's ref id in its hidden
  field. Without a trash ILIAS adds "(WARNING: … irretrievably deleted …)" to the question,
  which then no longer ends in `?`; `to_trash` is false and nothing is sent. Otherwise it
  posts the form and checks that the page no longer lists the item.
- **Forum posts** (`n` in a forum, `R` in a thread): the rights carry `new_thread` (a
  `cmd=createThread` button for the forum's ref id) and `reply` (the post numbers whose Reply
  button, `cmd=viewThread&action=showreply&pos_pk=<n>`, is on the page); each `Post` has its
  number (`pos_pk`, from the row's `<a id>`). `Browser` sends `Compose(Draft)`. With
  `$VISUAL`/`$EDITOR`, `App::run` leaves the alternate screen, runs the editor on a
  template (lines starting with `#` are left out; for a thread the first line is the
  title), and comes back with a full redraw (`Terminal::resize`; `clear` would ask the
  terminal for its cursor). Without one, the `prompt` dialog asks for title and text.
  `compose::question` then names subject, forum and the start of the text. The client
  (`write/forum.rs`) reads the forum (or thread) page again, follows its own New Thread (or
  that post's Reply) link, and reads ILIAS' form (`parse::post_form`): it must post to
  `ilObjForumGUI` with `fallbackCmd=addThread` for that forum (or `savePost` for that
  forum, thread and post). It sends the hidden fields, the subject (a reply keeps ILIAS'),
  the message (as HTML paragraphs when the rich text editor is on), each file input empty
  (`Form::EmptyFile`; without it ILIAS says the attachment is too big) and the form's
  button, then checks that the thread is listed or the reply shown.
- **The post on top**: `Browser::render` notes the first post whose header is on screen
  (inside a long post, that post) in `Level::top_post` and marks it `↩ R reply` if it
  offers Reply. A thread keeps its scroll offset across frames (`ListState::select(None)`
  would reset it).
- **Submissions page** (`parse/submissions.rs`, see [CONTEXT.md](../CONTEXT.md)): a page
  whose table has `listed_part_ids[]` rows is an assignment's "Submissions and Grades".
  Each row becomes a `Participant` item: name, login, "2 files" (from its "Download
  Submissions (n)"), "handed in …" (ILIAS' "Today, …" made absolute when the page is read,
  so the version stays the same tomorrow) and the grade; its `url` is the row's own
  `cmd=downloadReturned` link (empty if nothing was handed in), its `path` the breadcrumb
  plus assignment and `Name (login)`. The page's own assignment list (`select[name=ass_id]`)
  becomes tabs: the same page with that `ass_id`, a GET that only shows another assignment
  (ILIAS' own "Select" posts the list with a token instead). `d`/`Enter` download one
  participant as any file (`Client::download` follows `downloadReturned`; ILIAS sends a
  single file as it is, several as a zip). `a` sends `DownloadSubmissions`; the job saves
  them one after the other into their folders, skips copies that are still as saved with
  the same version (files and date), records them in the base itself like sync, and
  reports `SubmissionsSaved`. Students never see this page.
- **Handed-in files**: `parse_page` turns an assignment's Submission tab into a `sub` item
  (in place of the overview's heading of the same name), so it opens as a level like any
  container. `H` and `X` there act for the nearest level above that isn't a `sub`.
- **Deleting a handed-in file** (`X`, `Client::delete_submission`): the submission page
  lists each handed-in file as a `file` item linking to its download (`…&delivered=<id>`).
  After `Ask`, the client reads the submission page, finds the form with that file and a
  `confirmDeleteDelivered` button (none after the deadline), checks it posts to that
  assignment on this ILIAS, posts it, then posts the confirmation page's `deleteDelivered`
  form the same way and checks that the file is gone.
- **Download folders**: `breadcrumb_path` takes the page's breadcrumb (ILIAS writes it
  leaf to root) from the course or group down, and every file on the page gets it as
  `Item::path`. `Client::download` saves into `<download dir>/<path…>/`, each part
  sanitised. Deep search results keep the path of the page they came from.
- **Permalinks** (`y`): `Browser` sends `CopyLink(item)` for the selected item (else the
  page's own); `App` builds `Item::permalink` with the client's base URL (`goto.php/<kind>/<ref_id>`,
  or the item's own link when it has no reference id) and `clipboard::copy` puts it in the
  clipboard, then `Copied` shows it in the status bar. No request is sent.
- **Icons**: `icons.rs` picks the glyph from `kind`, and for files from
  `Item::extension()`. That is the first property, where ILIAS shows the file type, with
  the title as fallback.

Item title links are found with two CSS selectors:

| Selector                  | Where it appears                                   |
| ------------------------- | -------------------------------------------------- |
| `a.il_ContainerItemTitle` | Contents of categories, courses, groups, folders   |
| `.il-item-title a`        | UI-framework lists (dashboard, memberships)        |

Each link's `href` is turned into `(Kind, Id)` by `parse_target`, which understands
three link formats (plus a fallback, see below):

- ILIAS 10 permalinks: `goto.php/crs/123`. Used for most objects.
- Legacy links: `goto.php?target=crs_123`.
- Forum threads: `ilias.php?cmdClass=ilObjForumGUI&cmd=viewThread&ref_id=…&thr_pk=42`
  becomes `(Thread, Id::Thread(42))`. All threads share the forum's `ref_id`, so they need
  their own id.
- Direct GUI links: `ilias.php?cmdClass=ilObjFileGUI&cmd=sendfile&ref_id=123`.
  **Files inside folders use this format.** The kind comes from the GUI class
  (`ilObjFileGUI` → `file`, `ilObjFolderGUI` → `fold`, …; see `kind_from_gui_class`).
- Fallback: links with only a `ref_id`, e.g. weblinks
  (`baseClass=ilLinkResourceHandlerGUI&ref_id=…`). The type comes from the item's icon
  (`icon_webr.svg` → `webr`).

Relative links are resolved against the ILIAS root, also on `goto.php/crs/123` pages.

Links without a ref id (imprint, language switch, …) and duplicates are dropped. Because
only *item title* links are selected, breadcrumbs and menus are ignored automatically.

URLs used:

| What        | URL                                                |
| ----------- | -------------------------------------------------- |
| My courses  | `ilias.php?baseClass=ilmembershipoverviewgui`      |
| To-Do       | `ilias.php?baseClass=ilDashboardGUI` (only the `block_pdtasks` block), plus `goto.php/exc/<ref_id>` per exercise for its course |
| A container | the item's permalink, e.g. `goto.php/crs/123`      |
| A download  | the item's `cmd=sendfile` link, else `goto.php?target=file_<ref_id>_download` |
| Deep search | `Client::descendants`: depth-first over all containers below the start (categories, forums and threads are skipped, at most 500 pages), titles become paths |

Downloads:

- If the response is `text/html` instead of a file, that means "not logged in / no access".
  We try `silent_login` once, then give up with an error.
- `Enter` on a file sends `Download { open: true }`. If the base of saved files
  (`sync::model::Base`) has a copy that still exists, `App` turns that into
  `OpenFile(path)` without any request. Otherwise it downloads, records the file in the
  base, and opens the file with `open` / `xdg-open` / `start`. `d` sends
  `Download { open: false }`, which always fetches a fresh copy.
- The filename comes from `Content-Disposition` (`filename*=` first, then `filename=`).
- Names are sanitised and never overwrite an existing file; ` (1)`, ` (2)`, … is appended.

**When ILIAS changes its markup** (for example after an update), the lists come back empty.
To fix it:

1. Run `ilias-tui show <url>` to see what the parser makes of the page, and
   `ilias-tui dump <url> > page.html` for the raw HTML.
2. Adjust `Walker` (`parse/walker.rs`) or the module for that kind of page
   (`parse/forum.rs`, `parse/exercise.rs`, …). A new kind of page gets its own module rather
   than another branch in `Walker`.
3. Add a test next to the existing ones in `parse/tests.rs`. Use a small HTML snippet modelled
   on the real markup rather than a full page: course pages contain personal data.

## 3. The TUI: component architecture

The UI follows ratatui's
[Component Architecture](https://ratatui.rs/concepts/application-patterns/component-architecture/)
pattern: self-contained components that talk to each other only through `Action`
messages.

### The `Component` trait

```rust
pub trait Component {
    fn handle_key_event(&mut self, key: KeyEvent) -> Option<Action>; // input → intent
    fn update(&mut self, action: &Action) -> Option<Action>;          // react to anything
    fn draw(&mut self, frame: &mut Frame, area: Rect);                // render own state
}
```

Components never touch the network and never call each other. They only:

- turn keys into actions,
- update their own state from actions,
- draw that state.

### The loop (`app/`)

```
          key event
              │
              ▼
   ┌────────────────────┐  first Some(action) wins,
   │ Help → Filter →    │  top-most component first;
   │ Browser → StatusBar│  `q` only if nobody handled it
   └─────────┬──────────┘
             │ Action
             ▼
        mpsc channel ◀──────────── worker threads (network, login)
             │                              ▲
             ▼                              │
   App::dispatch(action) ── side effect? ───┘  (Load, Download, Login, OpenInBrowser)
             │
             ▼
   every component.update(&action)  ── may return a follow-up Action → channel
             │
             ▼
           draw
```

- **Key routing:**
  - `keymap.rs` says which key means which `Command` in the main view (and holds the help
    text). Components ask `keymap::command(key)` instead of matching keys themselves;
    overlays that are open (settings, report, the filter while typing, questions) keep
    their own keys.
  - `App::handle_key` handles `Ctrl-c` first.
  - Then it asks the components in z-order, top-most first: `Help`, `Filter`, `Browser`,
    `StatusBar`.
  - The first component that returns `Some` handles the key. That's how the help overlay
    swallows every key while it's open, and how the search bar gets the letters you type.
  - `q` quits only if no component handled it, so you can still type "q" into the search.
- **Side effects:**
  - `App::dispatch` first asks `App::refusal` whether the action can run now (offline, a
    sync or search already running), then `App::effect` routes it to its method in
    `app/effects.rs`, then every component gets it (unless the effect replaced it, e.g.
    opening a saved file becomes `OpenFile`).
  - Effects that need I/O run in `App::spawn`, which uses a thread plus a
    shared `Arc<Client>`.
  - The job also gets the action sender, so it can report progress, e.g. the deep search
    sends `Progress("Searching… 12 folders")`.
  - When the work finishes, the worker sends the result back as a new action (`Loaded`,
    `Downloaded`, `LoggedIn`) or as `Error(String)`.
  - The UI thread never blocks, so it redraws at about 20 FPS while requests run.
- **Broadcast:** every action, including the ones that started side effects, goes to every
  component's `update`. For example:
  - `Load` makes the status bar show "Loading…" and makes the browser remember what is
    pending.
  - `Loaded` clears the status bar and pushes a new level onto the browser.
- **Stale responses:**
  - `Browser` stores what it's waiting for (`pending` = ref id + deep flag).
  - If the user goes back before the response arrives, the late `Loaded` is ignored.

### Loading and caching

`App::dispatch(Load { item, url, refresh, deep })` decides where a page comes from:

**Offline mode** (`Client::set_offline`): every request (`request`, `download`, the
Keycloak probe) fails with `OFFLINE` before anything is sent. `main` turns it on
for `--offline` / `ILIAS_OFFLINE=1`, and `App::start` when the session check can't reach
ILIAS (an 8 s connect timeout keeps that quick; cached pages show meanwhile). `App` then answers every `Load` from the cache,
also `refresh: true` ones, with no background refresh, and an `Error` if the page was never
cached. A deep search walks the cached pages instead (`Cache::descendants`, sharing
`ilias::walk` with `Client::descendants`), so it finds everything below a synced course; it refuses `Ask` (writes) up front. `Login` first turns offline off and tries the
session check, and only opens Chrome if the session expired; if ILIAS still can't be
reached it goes back to offline.

**Sync** (`sync/`, see [CONTEXT.md](../CONTEXT.md): base, op, conflict, proposal, review)
is built on one model, in four parts:

1. **Model** (`sync/model.rs`). The `Base` is the saved files: what sync (or a download)
   recorded when ILIAS and your disk were last in sync: files (ILIAS ref id, version,
   size, mtime, SHA-256) and folders (the ILIAS course or folder they are for), by their
   path relative to the download folder (`Rel`, `/` between folders on every system).
   Opening a saved file and the "saved" marks read it too. It is kept as
   `<host>.base.json`, one base per download folder; the first load for a folder takes
   it over from the old `<host>.downloads.json` (`model::migrate`): only entries inside
   that folder, versions made absolute with the day each copy was saved
   (`model::saved_version`), the folders they are in. Every change re-reads the file first
   (`Base::change`), so a background sync and the TUI don't undo each other. `Remote` is
   ILIAS now, from the crawl (`Client::descendants_with_pages`): every page with a place
   below a course (`Page::path`, its breadcrumb) is a `Place` (item, local folder as
   downloads name it, rights, items), and every file a `RemoteFile` with its version
   (`sync::version`: size and date in the listing, relative dates written out, so it
   doesn't change overnight). `Local::read` is your disk now: each place's folder one level
   deep (`local::scan`: no links, nothing on the ignore list), any other folder in them all
   the way down (`local::walk`), and every file in the base (one the scan of its folder
   didn't find is taken as missing if it is only there under another case). It hashes only what the diff
   needs: new files (two-way), and recorded ones whose size is the same but whose time
   isn't, or that have no hash yet.
2. **Diff** (`sync/diff.rs`): `diff(&Base, &Remote, &Local, &Rules) -> Plan`, pure. The
   first pass decides every recorded file in one exhaustive `match` over (your disk:
   missing, untouched, edited, changed without a hash; ILIAS: unchanged, changed, gone,
   not read), with the rules (missing files only, entries without a version) as guards;
   the table is in the module docs. An edited file whose ILIAS copy from an earlier
   conflict is still beside it (`FileEntry::beside`, `Local::besides`) is a conflict
   until you delete that copy, so yours never replaces ILIAS' newer one unmerged. ILIAS
   files the base doesn't know are downloads; one with a file of yours of that name in
   its folder that the base doesn't know either carries it as `same`, and the download
   checks whether it is that very file (an upload whose recording was lost). Your other
   files and folders the base doesn't know, in a place's folder, are uploads and new
   folders (a file of that name that sync saved, a folder shared by two ILIAS places, a
   folder name sync would save differently are conflicts). Then passes over the ops: `renames`
   pairs an upload with deletions of the same content proposed now (exactly one in the
   same folder, where `rights.versions` has it: a `Rename`; elsewhere or several: the
   upload stays with the old one as `from`, the deletions too; none, but another saved
   file has that content: a conflict); `deleted_folders` turns the deletions of every file below a saved folder you
   deleted (none changed on ILIAS, the parent's Delete offers it, never a course) into one
   `TrashRemote` of the folder; `rights` keeps what ILIAS doesn't let you do, and makes a
   move whose old file ILIAS doesn't let you delete a conflict (else it would be on ILIAS
   twice). A one-way sync decides the same rows without the ops that write, and runs none
   of these passes. Unchanged files are only counted (`Plan::unchanged`). `Plan::settle` holds changes to the base alone
   (forget what is gone on both sides, adopt versions, add hashes, record the places'
   folders), made right away.
3. **Ops** (`sync/ops.rs`): `Op::{Download, Upload, Replace, Rename, MkdirRemote,
   TrashRemote, TrashLocal, Conflict(Why), Keep(Reason)}`, each with what it needs. The
   review, the report's sections (`report::Section`, with its icon and colour in
   `components/report.rs`), the status line (`Summary::text`, from `Summary::counts`), the
   brake (`ask::brake`) and the question for your Trash are all built from ops by their
   variant, never from their text.
4. **Executor** (`sync/run.rs`): `run(client, ops, base, journal, progress)` runs ops in
   dependency order: downloads (3 at a time, into fresh files, then in place of your copy
   or beside it as `… (ILIAS <date>).ext`, which the base remembers; one with the same
   content as the file of yours it was checked against makes that file the saved one and
   the fresh copy goes again), new folders (each before what is
   in it), uploads by place, replacements and renames, the ILIAS trash (files, then
   folders), your Trash. Each one first re-checks that ILIAS and your disk are still as
   planned (the place's page read again: a file of that name now, a version other than the
   base, the old name back on disk, a file back on disk (under exactly that name,
   `model::present`: a disk that ignores case opens `skript.pdf` for `Skript.pdf`); your copy still untouched for a
   download in its place or for your Trash), else it is a conflict and nothing is sent;
   then it runs through the write module's own function (`Client::upload_files`,
   `replace_file` with the new name as title for a rename, `create_folder`,
   `delete_item`, which refuses without a trash; `local::to_trash`), updates the base, and
   writes the journal. The downloads placed in one go are recorded with one write of the
   base (`Base::hold`, `Base::release`); everything else writes it right away.
   A dry run sends nothing and records nothing.

`sync::sync` runs one sync on a worker: crawl, scan, diff, settle, then the ops that don't
write to ILIAS (downloads, ILIAS' copy beside your edited one) straight away. The rest is
the `Review` in `Synced`: one-way there is none. `Report` shows the review: the report's
sections, the proposals (`TrashRemote`) as `[x]` rows, ticked by default, its own keys
(`keymap::REVIEW`: move, `Space` unticks or ticks, `Enter`, `Esc`), the cursor kept on
screen with `Paragraph::line_count`. `Enter` sends `AskPush` with the review's ops and the
ticked proposals; `Esc` or a click sends `Cancelled`. In a dry run the review is a plain
report. The review is the question: `App::ask_push` sends `Push` at once, unless
`ask::brake` finds more than usual (over `MAX_FILES` = 20 files to upload, those in new
folders included, or to trash; over `MAX_IN_FOLDER` = 5 files of one place replaced or
trashed; any folder to the trash), which asks once more (`Ask`). `Push(ops)` runs the
executor on a worker, one at a time like a sync, and `Pushed` shows the result. The
review's `TrashLocal` paths (untouched files gone on ILIAS) are asked about after `Synced`
(not in a dry run) with `ask::local_trash`; `y` sends `TrashLocal`, which runs those ops
(`local::trashable` re-checks each against the base) and reports `LocalTrashed`. `Synced`,
`Pushed` and `LocalTrashed` make `Browser` reload the page on screen and mark the hidden
ones out of date (`Browser::reload_all`); the status line keeps the result through the
reload. A single download (`d`) is recorded in the base too, so sync finds it in sync.

The crawl hands every course and folder page it reads to the page cache under the key the
TUI uses when it opens that item (`Cache::key(item.url)`), so a synced course can be
browsed offline.

**What's new** (`seen.rs`, see [CONTEXT.md](../CONTEXT.md)): `Cache::update` stores a
freshly fetched page and returns `seen::diff` against the copy it replaces: the ids the old
copy lacks, or has with other properties, by `Group` (files, folders, posts, other; from the
item's kind). Forums and threads count only when a number in their properties went up, so
reading posts doesn't count. An item listed twice (a favourite on My courses) is unchanged
if any of its old copies is the same. `Seen` keeps the groups and `Seen::counts` gives
`Counts` by group per place; the browser shows `● new` / `● 3 new` and, in cyan,
`● new posts` / `● new posts in 2 forums`, leaving out the groups in `Config::hide_new`
(the "What's new" rows in the settings). Relative dates are made absolute with the
day each copy was fetched (the cache file's mtime), and countdowns are left out, so a page
that didn't change gives nothing. No cached copy, no diff.

- `App::fetch` (a page on screen) sends the diff as `NewItems`; `Browser` marks those items
  `● new` for the rest of the run. Nothing is stored: you are looking at it.
- Sync diffs every page it caches. It also notes which page listed each folder, so it can
  give every page with new items its `path`: the folders between the sync root and that
  page (`sync::FoundNew`). The job records them in `Seen` (`<host>.seen.json` next to the
  session) as unseen. On `Synced` the app reads the file again and sends `NewCounts`:
  `Seen::counts` credits each entry to its course, every folder on its path and its own
  page, and `Browser` shows `● 3 new` on any row with a count, on My courses and inside
  courses alike.
- A `Load` of a container (online or offline) calls `Seen::open`, which takes the unseen
  items of that page only and sends them as `NewItems` (and fresh `NewCounts`). Folders
  below keep counting until they are opened, so the counts lead down to the new files.

My courses has no special case: on the first start with an empty cache it takes ~2–3 s
(course list, dashboard and the To-Do exercises), later starts show the cached copy. Its
refresh reads the course list (or takes the session check's) and the dashboard; the To-Do's
courses come from the cached copy (`my_courses_after`, kept in each entry's `path`), so an
exercise page is only read for a new exercise.

1. **Cache hit** (only when `refresh` is false): send `Loaded` with the cached page right
   away, then queue `Load { refresh: true }`. The browser shows the cached page.
   - The refresh fetches the page from ILIAS, writes it to the cache and sends
     `Loaded { refresh: true }`.
   - `Browser` replaces the top level only if the page actually changed, so the cursor and
     scroll position don't jump.
   - If the user has moved on, the stale-response check drops it.
2. **Otherwise:** `App::fetch` loads the page on a worker thread and writes it to the
   cache.

Cache keys are `"{deep}|{url}"` (the tab URL, the item URL or `courses`), hashed with
FNV-1a into `<data dir>/cache/<host>/<hash>.json`. Tab switches and `r` set
`refresh: true`, so they always go to the network. Deep search results are cached too:
pressing `s` again shows the last result at once while it re-crawls.

**Deep search** (`Client::descendants`) runs in two phases:

1. Fetch the tree one level at a time. `fetch_children` uses `PARALLEL` (6) scoped
   threads that share one `Client`.
2. Walk the collected tree in display order to build the path titles.

ILIAS serves parallel requests of one session without locking. Measured: 6 folders took
0.7 s in parallel vs 3.6–6 s one after another. The crawl stops after `MAX_CRAWL` (500)
pages.

### Mouse

- `main` turns on crossterm's mouse capture, unless `ILIAS_MOUSE=0`. It turns it off again
  on exit and on panic.
- `App` routes `Event::Mouse` like keys: `Component::handle_mouse_event`, top-most
  component first, and the first `Some` wins. `Help` swallows clicks while open.
- **Hit-testing:** while drawing, `Browser` records a `(Rect, Hit)` for every clickable
  thing:
  - each visible item row (heights come from `ListItem::height`, starting at the list's
    scroll offset),
  - each tab pill,
  - each breadcrumb.

  `handle_mouse_event` looks up the click position in that list. Hit areas are therefore
  always exactly what is on screen, including after scrolling or resizing.
- **Double-click:** a second click on the same item within 400 ms opens it.
  - Clicking a breadcrumb truncates the stack to that level.
  - Clicking a tab loads it like `Tab` does.

### Search

- **Filtering.** `Filter` holds the query and turns typing into `Action::Filter(query)`.
  `Browser` keeps, for the current level, the indices of matching items (`visible`), and
  the `ListState` selection indexes into that list.
- **Matching.** Every word of the query must appear in the title, ignoring case
  (`filter::matches`).
- **Per list.** Each `Level` keeps its own `query`. A new list starts unfiltered (the
  browser emits `Filter("")`, so the bar clears too). Going back (`Esc`, `h`, a breadcrumb)
  emits the level's own query, so the bar shows it again; the level isn't filtered again,
  so the selection stays where it was.
- **Deep search.** `s` sends `Load { deep: true }`. The worker calls
  `Client::descendants`. The result is pushed as its own level ("Search in X"), with path
  titles. On `Loaded { deep: true }`, `Filter` opens the bar right away, so you can start
  typing.

### Components

| Component   | State                                    | Notes                                    |
| ----------- | ---------------------------------------- | ---------------------------------------- |
| `Filter`    | `query`, `editing`                       | One line above the status bar, shown while editing or filtering. |
| `Browser`   | stack of `Level { item, deep, page, items, query, visible, cursor, list }` | Tab bar, then the page laid out as rows: headings, wrapped text, items with icon and details. Only item rows can be selected. `Tab` loads another tab into the same level. Back = pop (no request, unless the level went out of date while hidden: then it reloads once). `r` refreshes the top level. Only responses for the page asked for last are applied. |
| `StatusBar` | `Status` (idle/busy/done/info/error), start time | Spinner while busy, ✓ / ⚠ icons for results and errors; key hints on the right. |
| `Help`      | `visible: bool`                          | Overlay drawn last, on top of everything. Keys come from `keymap::SECTIONS` (a title like `Edit · where ILIAS lets you` shows its note beside the name), plus a few lines on the mouse. Texts wrap; two columns when the terminal is at least 154 wide. |
| `Report`    | the last sync's report sections, `scroll`; for a review also what `Enter` sends, the proposals with their ticks, `cursor` | Overlay after a sync that skipped, kept or failed files: `j`/`k` scroll, any other key closes. After a two-way sync with something to send it is the review (`keymap::REVIEW`), which only `Enter` (to `AskPush`), `Esc`/`q` or a click close. Keys it uses up return `Action::Handled`. |
| `Confirm`   | `pending: Option<(question, Action)>`    | Yes/no dialog, first in the z-order. `Action::Ask { question, then }` opens it; `y` sends `then`, anything that cancels sends `Cancelled`. Every write goes through it, and opening a link to another site. |

### Windows

ilias-tui runs on Windows 10 or newer; what differs is kept to a few places:

- `open.rs`: files and links go to `rundll32 url.dll,FileProtocolHandler` (not `cmd /C
  start`, which splits ILIAS links at `&`), `reveal` to `explorer /select,`, and
  `quarantine` writes the Mark of the Web (`<file>:Zone.Identifier`, zone 3).
- `clipboard.rs`: `clip` for ASCII text (permalinks), else OSC 52.
- `session.rs`: no Unix modes; the data folder in `%APPDATA%` is private to the account.
- `ilias::sanitize`: names valid on Windows everywhere (no `<>:"|?*`, trailing dots or
  spaces, device names), so a download folder can move between systems.
- `config::parse_dir` takes `~\…` too; `pick_files` reads backslashes as folder separators
  there, not as escapes; `compose::editor` falls back to Notepad.

### Look

- **Colours and glyphs** all come from `theme.rs`. Components never hard-code colours, so
  restyling is a one-file change. Icons fall back to plain Unicode when
  `ILIAS_NERD_FONT=0`.
- **Header** (`Browser::draw_header`): logo pill, breadcrumb and the current object's
  description, on ILIAS navy. Middle crumbs collapse to "…" when the terminal is too
  narrow.
- **Tabs** (`tab_bar`): pills, with the active one filled.
- **Content**: a rounded frame with horizontal padding and a scrollbar once the rows
  overflow.
  - Section headings get an accent bar `▍`.
  - URLs in page text are underlined.
  - The selected item gets a `▌` marker and a background.
  - While filtering, matched words in titles are highlighted (`highlight`).

### Adding a feature

The `/` filter is a complete example of a feature built this way. Look at `filter.rs`
and how `Browser` reacts to `Action::Filter`. To add your own:

1. Add the new `Action` variant(s) to `action.rs`.
2. Put the state and keys in a component, either a new one in `components/` or an
   existing one.
3. If it's a new component, register it in `App`, in `App::components()` at the right
   z-order position, and draw it in `App::draw`.
4. Let other components react to the new action in their `update`.
5. Add the key to `keymap::SECTIONS` (a `Command` and its help text) and handle the command
   in `Browser::run` (`components/browser/commands.rs`). Add it to the README's keys table
   too: a test fails while the table and the keymap name different keys.

If the feature needs ILIAS data, add a method to `ilias::Client`, then a matching
`Action::Xxx` / `Action::XxxLoaded` pair. Add a method for it in `app/effects.rs` that
spawns the work like `App::fetch`, and route the action to it in `App::effect`.

### Keeping it maintainable

- A file stays under about 600 lines of code (tests not counted); split by topic before it
  gets there, as `parse/`, `browser/` and `app/` are split.
- A new kind of ILIAS page gets its own module in `parse/`, not another branch in `Walker`.
- A new kind of item gets a `Kind` variant (and, if it isn't identified by a reference id,
  an `Id` variant), never a string compare.
- A new key goes into `keymap.rs`; the README test fails until the keys table has it.
- A new side effect gets its own method in `app/effects.rs`.

## 4. Testing

`cargo test` runs:

- **Parser tests** (`ilias/parse/tests.rs`) against real public HSLU pages in `tests/fixtures/`.
- **Client tests through the `Pages` seam.** `Client` sends every page request to a
  `Pages` adapter: `Https` in the app, `FakeIlias` in tests (answers from a closure, records
  the URLs asked for). With it the tests cover silent re-login and its failure, the write
  guard, deep search order and limits, the complete My courses (also without a working
  dashboard), favourites changes (exactly one request; none in dry-run mode) and logout.
  For trying things against a real server there is a throwaway ILIAS in Docker
  (`dev/README.md`).
  The `App` tests use an offline `FakeIlias`, so no test reaches the network. File
  downloads and the Keycloak probe bypass the seam.
- **Download helpers** (`ilias/mod.rs`): `Content-Disposition` parsing and filename
  sanitising.
- **Component tests** (`components/browser/tests.rs`, `components/filter.rs`): they drive the
  components with key events and actions, and render them into ratatui's `TestBackend` to
  check the output. This covers navigation, stale responses, filtering and deep search.
  No terminal or network is needed.

CI (`.github/workflows/ci.yml`, GitHub Actions) runs `cargo fmt --check`, `cargo test` and
`cargo clippy --all-targets -- -D warnings` on macOS, Linux and Windows for every push to `main` and
every pull request, and `cargo audit` against the RustSec advisories (also weekly, since new
advisories appear without code changes). No test reaches the network, so CI needs no ILIAS.

The login itself and the real HTML of logged-in pages can't run in CI, because they need
your edu-ID. Test those by hand with `ilias-tui login`, `ilias-tui ls …` and
`ilias-tui dump …`.

**The write guard.** `Client::request` is the one place page requests leave the client,
GETs and POSTs alike (the read-only "Show more" request and `write.rs`'s forms included).
It refuses URLs that `write::is_write` flags (an `rtoken`, or a command in
`WRITE_COMMANDS`) unless the caller is the write path (the `write` module). When ILIAS gains a write command ilias-tui might see in a link, add it there.
