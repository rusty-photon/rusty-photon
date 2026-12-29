//! Real browser session for the `@browser` BDD scenarios — Layer C,
//! obligation P3 (`docs/services/ui-htmx.md` § Three obligations, three layers).
//!
//! `UI_TEST_BROWSER` picks the engine ([`Engine`]): `firefox` (the default),
//! `webkit` or `safari`. Each engine is driven through its own `WebDriver`
//! server, an external **system tool** like `OmniSim` or `ConformU`, found
//! through a variable naming its binary, else on `PATH`:
//!
//! | Engine | Server | Its binary | The browser |
//! |---|---|---|---|
//! | `firefox` | geckodriver, 0.34 or later | `GECKODRIVER_BINARY` | headless Firefox; `FIREFOX_BINARY`, else geckodriver finds the system's |
//! | `webkit` | `WebKitWebDriver` (`WebKitGTK`) | `WEBKITWEBDRIVER_BINARY` | `WEBKIT_BROWSER_BINARY` started with `WEBKIT_BROWSER_ARGS` (default `--automation`, `MiniBrowser`'s flag), else the `MiniBrowser` the server was built with |
//! | `safari` | Apple's `safaridriver` | `SAFARIDRIVER_BINARY`, else `/usr/bin/safaridriver` | Safari, which `safaridriver` starts through macOS |
//!
//! `WebKitGTK` has no headless mode: its browser needs a display, which CI gives
//! it with `xvfb-run` and a developer with their own session or a headless
//! compositor. Safari has none either, and macOS runs one Safari and one
//! `WebDriver` session at a time, so a Safari run drives its `@browser`
//! scenarios one at a time (`tests/bdd.rs`).
//!
//! The harness talks to a port the server holds (`docs/skills/testing.md`
//! §5.12): geckodriver binds one the OS picks and announces it (`--port 0`);
//! `WebKitWebDriver` binds one (`--port=0`) without saying which, so the
//! harness reads the port its process listens on (Linux's `/proc`);
//! `safaridriver` is told a port from `bdd_infra`'s reserved band and exits at
//! once when it cannot have it (safaridriver(1)), so the port is taken as its
//! server's only while `safaridriver` still runs once the port answers. The
//! server runs in **its own process group** (`process_group(0)`), with
//! `kill_on_drop`, and the browser is connected through [`thirtyfour`] in a
//! 1280 × 800 window, the same in every engine, so a layout step measures each
//! engine on the same page.
//!
//! The process group is load-bearing for teardown: the server leads the group,
//! and a browser it starts as its child (Firefox and its content processes,
//! `MiniBrowser` and its web processes) inherits it, so the whole tree can be
//! reaped with one `killpg` and an orphan check can be scoped to *that group* —
//! it can never match a developer's own browser. Safari is started through
//! macOS, outside the group, so the orphan scenario does not run on Safari
//! (`@browser-process-group`, filtered in `tests/bdd.rs`). On Firefox <152
//! geckodriver's own exit does not reliably tear Firefox down
//! (<https://bugzilla.mozilla.org/show_bug.cgi?id=1430064>), so
//! [`BrowserSession::quit`] sweeps the group after the graceful `WebDriver`
//! close, and [`BrowserSession::reap_tree`] is the worst-case kill-the-tree path
//! used when the server has already died.
//!
//! Teardown ordering is also load-bearing: [`BrowserSession::quit`] closes the
//! `WebDriver` session — so the server tears the browser down — and it **must
//! run before** the BFF/driver are stopped (a live session holds connections to
//! the BFF open, which would block the BFF's graceful shutdown and cost it its
//! `.profraw` coverage flush — see `docs/skills/testing.md` §5.4).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thirtyfour::components::SelectElement;
use thirtyfour::prelude::*;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};

/// The window every engine's browser is given, in CSS pixels: a tablet's
/// landscape width, and the same in each engine.
const WINDOW: (u32, u32) = (1280, 800);

/// The browser engine a run drives, which `UI_TEST_BROWSER` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// Gecko: headless Firefox through geckodriver.
    Firefox,
    /// `WebKitGTK`: `MiniBrowser`, or another `WebKitGTK` browser, through
    /// `WebKitWebDriver`.
    WebKit,
    /// Safari on macOS through `safaridriver`.
    Safari,
}

impl Engine {
    /// The engine `UI_TEST_BROWSER` names, Firefox when it names none. A
    /// name no engine has fails the run rather than falling back.
    pub fn from_env() -> Self {
        match env_value("UI_TEST_BROWSER").as_deref() {
            None | Some("firefox") => Self::Firefox,
            Some("webkit") => Self::WebKit,
            Some("safari") => Self::Safari,
            Some(other) => {
                panic!("UI_TEST_BROWSER={other:?}: the engines are firefox, webkit and safari")
            }
        }
    }

    /// The `WebDriver` server's name, the variable naming its binary, and
    /// the binary when that variable is unset.
    const fn server(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Firefox => ("geckodriver", "GECKODRIVER_BINARY", "geckodriver"),
            Self::WebKit => (
                "WebKitWebDriver",
                "WEBKITWEBDRIVER_BINARY",
                "WebKitWebDriver",
            ),
            Self::Safari => (
                "safaridriver",
                "SAFARIDRIVER_BINARY",
                "/usr/bin/safaridriver",
            ),
        }
    }

    /// The capabilities a new session asks this engine's server for.
    fn capabilities(self) -> thirtyfour::Capabilities {
        match self {
            Self::Firefox => {
                let mut caps = DesiredCapabilities::firefox();
                caps.set_headless().expect("enable Firefox headless");
                if let Some(binary) = env_value("FIREFOX_BINARY") {
                    caps.set_firefox_binary(&binary)
                        .expect("set Firefox binary path");
                }
                caps.into()
            }
            Self::WebKit => {
                let mut caps = thirtyfour::Capabilities::new();
                // `webkitgtk:browserOptions` names the browser and its
                // arguments; a binary given without arguments is started with
                // none, so `MiniBrowser` needs its `--automation` said.
                if let Some(binary) = env_value("WEBKIT_BROWSER_BINARY") {
                    let args: Vec<String> = env_value("WEBKIT_BROWSER_ARGS")
                        .unwrap_or_else(|| "--automation".to_string())
                        .split_whitespace()
                        .map(str::to_string)
                        .collect();
                    caps.set(
                        "webkitgtk:browserOptions",
                        serde_json::json!({ "binary": binary, "args": args }),
                    )
                    .expect("set the WebKit browser options");
                }
                caps
            }
            Self::Safari => DesiredCapabilities::safari().into(),
        }
    }
}

/// A variable's value, with an empty one read as unset: Bazel's
/// `--test_env=NAME` hands a test the variable even where the shell left it
/// unset.
fn env_value(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// A live browser session: the `WebDriver` client plus the `WebDriver`
/// server child it talks to (which leads the process group the browser tree
/// lives in).
pub struct BrowserSession {
    driver: WebDriver,
    server: Child,
    /// The server's PID. Spawned with `process_group(0)`, so this is also the
    /// **PGID** of the group holding the server, the browser it started and
    /// the browser's own processes — the single handle the reaper kills and
    /// the orphan check scans.
    server_pid: u32,
}

impl std::fmt::Debug for BrowserSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // WebDriver/Child detail is noise in a World dump; keep the field opaque.
        f.debug_struct("BrowserSession")
            .field("server_pid", &self.server_pid)
            .finish_non_exhaustive()
    }
}

impl BrowserSession {
    /// Spawn the `WebDriver` server of the engine `UI_TEST_BROWSER` names on
    /// a port it binds, and connect its browser.
    pub async fn start() -> Self {
        let engine = Engine::from_env();
        let (name, variable, fallback) = engine.server();
        let binary = env_value(variable).unwrap_or_else(|| fallback.to_string());
        // Safari's server is told a port, from the band below the ephemeral
        // floor (docs/skills/testing.md §5.1); the others bind one the OS
        // picks.
        let told = match engine {
            Engine::Safari => Some(bdd_infra::reserved_test_port_async().await),
            Engine::Firefox | Engine::WebKit => None,
        };
        let mut command = Command::new(&binary);
        match engine {
            Engine::Firefox => command.arg("--port").arg("0"),
            Engine::WebKit => command.arg("--port=0"),
            Engine::Safari => command
                .arg("--port")
                .arg(told.expect("a port drawn for safaridriver").to_string()),
        };
        // The browser runs in a zone half an hour off UTC, without daylight
        // saving, so a page that leaves a time in UTC reads wrong whatever
        // the date. Safari's server starts the Mac's own Safari, which keeps
        // the Mac's zone.
        command.env("TZ", "Asia/Kolkata");
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // Lead a new process group (pgid == the server's pid): a browser the
        // server starts as its child inherits it, so the whole tree is
        // reapable as a unit and the orphan check is scoped to this group.
        #[cfg(unix)]
        command.process_group(0);
        // Under the lock every spawn in this test process takes.
        let mut server = bdd_infra::with_spawn_lock_async(|| command.spawn())
            .await
            .unwrap_or_else(|e| panic!("failed to spawn {name} ({binary:?}): {e}"));
        let server_pid = server
            .id()
            .unwrap_or_else(|| panic!("{name} has no pid immediately after spawn"));

        // Drain the server's stderr into a shared buffer so (a) a startup
        // failure (an incompatible browser, a version too old for `--port 0`,
        // no display) is reported in the readiness panic instead of being
        // silently swallowed, and (b) a continuously-read pipe can never fill
        // and block the server mid-test. The task ends at EOF when the server
        // is killed during teardown.
        let log = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = server.stderr.take() {
            drain_into(stderr, Arc::clone(&log));
        }
        let stdout = server.stdout.take().expect("the server's stdout is piped");

        let port = match engine {
            Engine::Firefox => {
                // The rest of stdout is drained in the background until
                // geckodriver exits, so the pipe never fills and blocks it.
                let announced = tokio::time::timeout(
                    Duration::from_secs(10),
                    bdd_infra::parse_port_after(stdout, "Listening on "),
                )
                .await;
                match announced {
                    Ok(Some((port, _stdout_drain))) if port != 0 => port,
                    Ok(Some(_)) => panic!(
                        "geckodriver announced port 0: `--port 0` needs geckodriver 0.34 or \
                         later; {}",
                        log_detail(name, &log)
                    ),
                    Ok(None) => panic!(
                        "geckodriver exited without announcing its port; {}",
                        log_detail(name, &log)
                    ),
                    Err(elapsed) => panic!(
                        "geckodriver did not announce its port within 10s ({elapsed}); {}",
                        log_detail(name, &log)
                    ),
                }
            }
            Engine::WebKit => {
                drain_into(stdout, Arc::clone(&log));
                wait_for_listening_port(&mut server, server_pid)
                    .await
                    .unwrap_or_else(|why| panic!("{name} {why}; {}", log_detail(name, &log)))
            }
            Engine::Safari => {
                drain_into(stdout, Arc::clone(&log));
                told.expect("a port drawn for safaridriver")
            }
        };

        let url = format!("http://127.0.0.1:{port}");
        assert!(
            wait_for_server(&url).await,
            "{name} did not become ready at {url} within 10s; {}",
            log_detail(name, &log)
        );
        // Safari's HTTP server runs in an XPC service macOS starts, not in
        // the safaridriver process, so no process of ours listens there. What
        // proves the answer was its own is safaridriver(1): "If the port is
        // already in use or otherwise unavailable, safaridriver will exit
        // immediately with a non-zero return code." A safaridriver still
        // running once the port answered holds it.
        if engine == Engine::Safari {
            if let Ok(Some(status)) = server.try_wait() {
                panic!(
                    "safaridriver exited ({status}) by the time port {port} answered, so what \
                     answered is not its server; {}",
                    log_detail(name, &log)
                );
            }
        }

        let driver = WebDriver::new(&url, engine.capabilities())
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "no {engine:?} session from {name}: {e}; {}",
                    log_detail(name, &log)
                )
            });
        // Implicit wait 0: every browser assertion polls explicitly (a
        // snapshot-once read races the async htmx swap).
        driver
            .set_implicit_wait_timeout(Duration::ZERO)
            .await
            .expect("set implicit wait to 0");
        driver
            .set_window_rect(0, 0, WINDOW.0, WINDOW.1)
            .await
            .expect("size the browser's window");

        Self {
            driver,
            server,
            server_pid,
        }
    }

    /// The `WebDriver` server's PID — equal to the PGID of the browser
    /// process group.
    pub const fn server_pid(&self) -> u32 {
        self.server_pid
    }

    /// Size the window `width` CSS pixels wide at the height every session
    /// starts at, for a scenario that measures a page at another width.
    pub async fn set_window_width(&self, width: u32) {
        self.driver
            .set_window_rect(0, 0, width, WINDOW.1)
            .await
            .expect("size the browser's window");
    }

    /// Navigate to `url` (top-level; `htmx.min.js` loads and runs).
    pub async fn goto(&self, url: &str) {
        self.driver
            .goto(url)
            .await
            .expect("browser navigation failed");
    }

    /// Poll the **live** DOM (implicit-wait 0, explicit bounded retries) until a
    /// CSS match exists; returns whether it appeared.
    pub async fn wait_present(&self, css: &str, max_iters: usize) -> bool {
        for _ in 0..max_iters {
            if self.driver.find(By::Css(css)).await.is_ok() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// Click the first element matching `css`.
    pub async fn click(&self, css: &str) {
        let element = self
            .driver
            .find(By::Css(css))
            .await
            .expect("element to click not found");
        element.click().await.expect("click failed");
    }

    /// Click the element matching `click_css`, then poll the **live** DOM
    /// until the element that matched `replaced_css` before the click has
    /// left the page — an `outerHTML` swap replaced it; returns whether it
    /// went.
    pub async fn click_and_wait_replaced(
        &self,
        click_css: &str,
        replaced_css: &str,
        max_iters: usize,
    ) -> bool {
        let before = self
            .driver
            .find(By::Css(replaced_css))
            .await
            .expect("the element to be replaced not found");
        self.click(click_css).await;
        for _ in 0..max_iters {
            // `is_present` is false once the element is stale: no longer
            // in the document.
            if !before.is_present().await.unwrap_or(true) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// Drag with the primary pointer from the centre of the element matching
    /// `css` by `dx`, `dy` CSS pixels, in `steps` equal moves, then let go:
    /// `WebDriver`'s pointer actions, which the page receives as Pointer
    /// Events.
    pub async fn drag_by(&self, css: &str, (dx, dy): (i64, i64), steps: i64) {
        let element = self
            .driver
            .find(By::Css(css))
            .await
            .expect("element to drag not found");
        let mut chain = self
            .driver
            .action_chain()
            .move_to_element_center(&element)
            .click_and_hold();
        for _ in 0..steps {
            chain = chain.move_by_offset(dx / steps, dy / steps);
        }
        chain.release().perform().await.expect("drag failed");
    }

    /// Press one pointer of `kind` (`mouse`, `touch` or `pen`) at the centre
    /// of the box of the element matching `css`, in the viewport's CSS
    /// pixels, move it `wobble` pixels right and down, and let it go:
    /// `WebDriver`'s pointer actions, which the page receives as Pointer
    /// Events, and a click where the pointer lets go, whatever the element
    /// (an SVG group, which Element Click cannot scroll to, among them).
    pub async fn press_at_centre(&self, css: &str, kind: &str, wobble: i64) {
        let (x, y, width, height) = self
            .rect_of(css)
            .await
            .unwrap_or_else(|| panic!("element to press not found: {css}"));
        let at = serde_json::json!({
            "type": "pointerMove", "origin": "viewport", "duration": 0,
            "x": (x + width / 2.0).round() as i64, "y": (y + height / 2.0).round() as i64
        });
        let actions = serde_json::json!([{
            // Each kind is an input source of its own: a session keeps the
            // sources it has seen, and WebKit refuses one whose pointer type
            // changes.
            "type": "pointer", "id": format!("presser-{kind}"),
            "parameters": { "pointerType": kind },
            "actions": [
                at,
                { "type": "pointerDown", "button": 0 },
                {
                    "type": "pointerMove", "origin": "pointer", "duration": 20,
                    "x": wobble, "y": wobble
                },
                { "type": "pointerUp", "button": 0 }
            ]
        }]);
        self.driver
            .handle()
            .cmd(thirtyfour::common::command::Command::PerformActions(
                thirtyfour::common::command::Actions::from(actions),
            ))
            .await
            .expect("the press failed");
    }

    /// The box of the first element matching `css` in the viewport's CSS
    /// pixels: left, top, width and height; `None` when no element matches.
    pub async fn rect_of(&self, css: &str) -> Option<(f64, f64, f64, f64)> {
        self.rects_of(css).await.into_iter().next()
    }

    /// The boxes of every element matching `css`, in document order, in the
    /// viewport's CSS pixels: left, top, width and height; empty when none
    /// matches.
    ///
    /// Read in the page, as `getBoundingClientRect()`, rather than through
    /// `WebDriver`'s Get Element Rect, which `WebKitWebDriver` refuses as "not
    /// interactable" for an element the pointer cannot hit (a box with
    /// `pointer-events: none`, as the framing readout is, or an SVG group).
    pub async fn rects_of(&self, css: &str) -> Vec<(f64, f64, f64, f64)> {
        let rects = self
            .driver
            .execute(
                "return Array.from(document.querySelectorAll(arguments[0]), (element) => { \
                     const r = element.getBoundingClientRect(); \
                     return [r.left, r.top, r.width, r.height]; \
                 });",
                vec![serde_json::Value::from(css)],
            )
            .await
            .unwrap_or_else(|e| panic!("read the boxes of {css}: {e}"));
        rects
            .convert::<Vec<(f64, f64, f64, f64)>>()
            .unwrap_or_else(|e| panic!("the boxes of {css} as numbers: {e}"))
    }

    /// The width and height of the window's layout viewport in CSS pixels,
    /// without its scroll bars: the root element's client size.
    pub async fn viewport(&self) -> (f64, f64) {
        let size = self
            .driver
            .execute(
                "return [document.documentElement.clientWidth, \
                 document.documentElement.clientHeight];",
                Vec::new(),
            )
            .await
            .expect("read the viewport's size");
        size.convert::<(f64, f64)>()
            .expect("the viewport's size as two numbers")
    }

    /// Two fingers on the viewport, as two of `WebDriver`'s touch pointers:
    /// the first goes down at `at` and moves `drag` CSS pixels; then the
    /// second goes down `apart` pixels right of it, and the two move
    /// `spread` pixels further apart along the line between them, half of
    /// it each, in `steps` moves of each; then both lift. The page receives
    /// them as Pointer Events of type `touch`.
    ///
    /// Each tick acts with one finger, the other pausing: Firefox delivers
    /// no event for a second touch pointer's move or lift in the tick the
    /// first acts in.
    pub async fn touch_drag_then_spread(
        &self,
        at: (i64, i64),
        drag: (i64, i64),
        apart: i64,
        spread: i64,
        steps: i64,
    ) {
        let pause = || serde_json::json!({ "type": "pause", "duration": 0 });
        let to = |x: i64, y: i64| {
            serde_json::json!({
                "type": "pointerMove", "origin": "viewport", "x": x, "y": y, "duration": 20
            })
        };
        let down = || serde_json::json!({ "type": "pointerDown", "button": 0 });
        let up = || serde_json::json!({ "type": "pointerUp", "button": 0 });
        // The first finger's actions and the second's, tick by tick: each
        // list's n-th action runs with the other's n-th.
        let mut first = vec![to(at.0, at.1), down()];
        let mut second = vec![pause(), pause()];
        let mut x = at.0;
        let y = at.1 + drag.1;
        for step in 1..=steps {
            first.push(to(
                at.0 + drag.0 * step / steps,
                at.1 + drag.1 * step / steps,
            ));
            second.push(pause());
        }
        x += drag.0;
        let mut other = x + apart;
        first.extend([pause(), pause()]);
        second.extend([to(other, y), down()]);
        let half = spread / 2 / steps;
        for _ in 0..steps {
            x -= half;
            other += half;
            first.extend([to(x, y), pause()]);
            second.extend([pause(), to(other, y)]);
        }
        first.extend([up(), pause()]);
        second.extend([pause(), up()]);
        let finger = |id: &str, actions: Vec<serde_json::Value>| {
            serde_json::json!({
                "type": "pointer", "id": id,
                "parameters": { "pointerType": "touch" },
                "actions": actions
            })
        };
        let actions = serde_json::json!([finger("finger-1", first), finger("finger-2", second)]);
        self.driver
            .handle()
            .cmd(thirtyfour::common::command::Command::PerformActions(
                thirtyfour::common::command::Actions::from(actions),
            ))
            .await
            .expect("the touch actions failed");
    }

    /// Press `key` on the element matching `css`, with Shift held when
    /// `shift`: `WebDriver`'s Element Send Keys, which focuses the element
    /// first.
    pub async fn press_key(&self, css: &str, key: Key, shift: bool) {
        let element = self
            .driver
            .find(By::Css(css))
            .await
            .expect("element to press a key on not found");
        let typed = if shift { Key::Shift + key } else { key + "" };
        element.send_keys(typed).await.expect("key press failed");
    }

    /// Replace the text of the input matching `css` with `text`, as a
    /// keyboard does: `WebDriver`'s Element Clear, then Element Send Keys.
    pub async fn type_text(&self, css: &str, text: &str) {
        let element = self
            .driver
            .find(By::Css(css))
            .await
            .expect("input to type into not found");
        element.clear().await.expect("clearing the input failed");
        element.send_keys(text).await.expect("typing failed");
    }

    /// Choose the option whose text is `text` in the menu matching `css`,
    /// as a pointer does: `WebDriver`'s Element Click on the option, which
    /// fires the menu's `change`.
    pub async fn choose(&self, css: &str, text: &str) {
        let menu = self
            .driver
            .find(By::Css(css))
            .await
            .expect("menu to choose in not found");
        SelectElement::new(&menu)
            .await
            .expect("not a menu")
            .select_by_exact_text(text)
            .await
            .expect("choosing failed");
    }

    /// Press `key` on whatever element has the focus, as a keyboard does:
    /// `WebDriver`'s Element Send Keys on the active element, so a control
    /// that took the focus from the drawing gets the key instead.
    pub async fn press_key_on_focus(&self, key: Key) {
        let element = self
            .driver
            .active_element()
            .await
            .expect("no element has the focus");
        element.send_keys(key + "").await.expect("key press failed");
    }

    /// The attribute `name` of the element that has the focus; `None` when
    /// it carries none.
    pub async fn focused_attr(&self, name: &str) -> Option<String> {
        let element = self.driver.active_element().await.ok()?;
        element.attr(name).await.ok().flatten()
    }

    /// Poll the **live** DOM until the element matching `css` has text containing
    /// `needle`; returns whether it appeared. Used to observe an htmx swap landing
    /// in a region (the main target or an out-of-band sibling).
    pub async fn wait_text_contains(&self, css: &str, needle: &str, max_iters: usize) -> bool {
        for _ in 0..max_iters {
            if let Ok(el) = self.driver.find(By::Css(css)).await {
                if let Ok(text) = el.text().await {
                    if text.contains(needle) {
                        return true;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// The current text of the first element matching `css` (empty string if the
    /// element is absent). A point read — callers that need to *wait* should poll
    /// with [`wait_text_contains`](Self::wait_text_contains) first.
    pub async fn text_of(&self, css: &str) -> String {
        match self.driver.find(By::Css(css)).await {
            Ok(el) => el.text().await.unwrap_or_default(),
            Err(_) => String::new(),
        }
    }

    /// The text content of each element matching `css`, an SVG's `text`
    /// among them, in document order.
    pub async fn texts_of(&self, css: &str) -> Vec<String> {
        self.driver
            .execute(
                "return Array.from(document.querySelectorAll(arguments[0]), \
                 (element) => element.textContent);",
                vec![serde_json::Value::from(css)],
            )
            .await
            .unwrap_or_else(|e| panic!("read the texts of {css}: {e}"))
            .convert::<Vec<String>>()
            .unwrap_or_else(|e| panic!("the texts of {css} as text: {e}"))
    }

    /// The trimmed text content of each element matching `css` that the page
    /// shows, in document order: one that is not displayed, or lies in one
    /// that is not, is laid out in no box.
    pub async fn shown_texts_of(&self, css: &str) -> Vec<String> {
        self.driver
            .execute(
                "return Array.from(document.querySelectorAll(arguments[0])) \
                 .filter((element) => element.getClientRects().length > 0) \
                 .map((element) => element.textContent.trim());",
                vec![serde_json::Value::from(css)],
            )
            .await
            .unwrap_or_else(|e| panic!("read the shown texts of {css}: {e}"))
            .convert::<Vec<String>>()
            .unwrap_or_else(|e| panic!("the shown texts of {css} as text: {e}"))
    }

    /// The attribute `name` of the first element matching `css` in the
    /// **live** DOM; `None` when the element or the attribute is absent.
    pub async fn attr_of(&self, css: &str, name: &str) -> Option<String> {
        let element = self.driver.find(By::Css(css)).await.ok()?;
        element.attr(name).await.ok().flatten()
    }

    /// The property `name` of the first element matching `css` in the
    /// **live** DOM — a form control's current `value`, which a script
    /// sets, not the attribute the server rendered; `None` when the element
    /// or the property is absent.
    pub async fn prop_of(&self, css: &str, name: &str) -> Option<String> {
        let element = self.driver.find(By::Css(css)).await.ok()?;
        element.prop(name).await.ok().flatten()
    }

    /// The live page source (the current serialized DOM, reflecting htmx swaps) —
    /// used to assert content appears *nowhere* (the dropped-OOB negative case).
    pub async fn page_source(&self) -> String {
        self.driver.source().await.unwrap_or_default()
    }

    /// Poll until the browser's current address — its path, and its query
    /// when it has one — is `address` and its page has loaded and is not
    /// one `nav.js` marked stale (`data-nav-stale`: restored from the
    /// back/forward cache and loading again); returns the last address
    /// read, with " (still loading)" after it when its page never settled.
    pub async fn wait_address_is(&self, address: &str, max_iters: usize) -> String {
        const SETTLED: &str = "return document.readyState === 'complete' \
            && !document.documentElement.hasAttribute('data-nav-stale');";
        let mut read = String::new();
        let mut settled = false;
        for _ in 0..max_iters {
            if let Ok(url) = self.driver.current_url().await {
                read = url.query().map_or_else(
                    || url.path().to_string(),
                    |query| format!("{}?{query}", url.path()),
                );
                settled = self
                    .driver
                    .execute(SETTLED, Vec::new())
                    .await
                    .ok()
                    .and_then(|answer| answer.json().as_bool())
                    == Some(true);
                if read == address && settled {
                    return read;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if settled {
            read
        } else {
            format!("{read} (still loading)")
        }
    }

    /// Open `href` in a tab of its own as an operator does from a link's
    /// menu: a click on a link to it with `target="_blank"` and
    /// `rel="noopener"`, so the tab has the page it came from as its
    /// referrer and starts its own session history (and session storage);
    /// the session then drives that tab. Returns whether a tab opened.
    pub async fn open_in_tab_of_its_own(&self, href: &str, max_iters: usize) -> bool {
        let before = self.driver.windows().await.unwrap_or_default();
        let script = "const a = document.createElement('a'); \
            a.id = 'bdd-new-tab'; a.href = arguments[0]; a.target = '_blank'; \
            a.rel = 'noopener'; a.textContent = 'open'; document.body.append(a);";
        self.driver
            .execute(script, vec![serde_json::Value::String(href.to_string())])
            .await
            .expect("the link to a tab of its own could not be made");
        self.click("#bdd-new-tab").await;
        for _ in 0..max_iters {
            let now = self.driver.windows().await.unwrap_or_default();
            if let Some(opened) = now.into_iter().find(|handle| !before.contains(handle)) {
                self.driver
                    .switch_to_window(opened)
                    .await
                    .expect("the session could not drive the new tab");
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// The value the page's session storage holds under `key`; `None`
    /// when it holds none.
    pub async fn session_value(&self, key: &str) -> Option<String> {
        self.driver
            .execute(
                "return sessionStorage.getItem(arguments[0]);",
                vec![serde_json::Value::String(key.to_string())],
            )
            .await
            .ok()
            .and_then(|answer| answer.json().as_str().map(str::to_string))
    }

    /// Hold every `POST` the page sends from now on, as a server slow to
    /// answer it does: the request is the page's, sent to the browser's
    /// network stack only by [`release_posts`](Self::release_posts).
    pub async fn hold_posts(&self) {
        const HOLD: &str = "\
            window.heldPosts = [];\
            const open = XMLHttpRequest.prototype.open;\
            const send = XMLHttpRequest.prototype.send;\
            XMLHttpRequest.prototype.open = function (method, ...rest) {\
              this.heldMethod = method.toUpperCase();\
              return open.call(this, method, ...rest);\
            };\
            XMLHttpRequest.prototype.send = function (body) {\
              if (this.heldMethod !== 'POST') return send.call(this, body);\
              window.heldPosts.push(() => send.call(this, body));\
            };";
        self.driver
            .execute(HOLD, Vec::new())
            .await
            .expect("the page's requests could not be held");
    }

    /// How many `POST`s the page holds since [`hold_posts`](Self::hold_posts).
    pub async fn held_posts(&self) -> u64 {
        self.driver
            .execute("return window.heldPosts.length;", Vec::new())
            .await
            .expect("no requests are held")
            .json()
            .as_u64()
            .expect("a count")
    }

    /// Send the `POST`s [`hold_posts`](Self::hold_posts) holds.
    pub async fn release_posts(&self) {
        self.driver
            .execute(
                "window.heldPosts.splice(0).forEach((send) => send());",
                Vec::new(),
            )
            .await
            .expect("the held requests were not sent");
    }

    /// The browser's **Back**: one entry back in the session history.
    pub async fn back(&self) {
        self.driver.back().await.expect("browser Back failed");
    }

    /// Poll until a user prompt is open (a `confirm()`, htmx's
    /// `hx-confirm`), then accept it; returns whether one was accepted.
    pub async fn accept_prompt(&self, max_iters: usize) -> bool {
        for _ in 0..max_iters {
            if self.driver.accept_alert().await.is_ok() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// Poll the **live** DOM until nothing matches `css`; returns whether
    /// the match went.
    pub async fn wait_absent(&self, css: &str, max_iters: usize) -> bool {
        for _ in 0..max_iters {
            if self.driver.find(By::Css(css)).await.is_err() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// Poll until the browser's current URL contains `needle`; returns success.
    /// Proves an `HX-Push-Url` history change landed (URL/history is browser-only).
    pub async fn wait_url_contains(&self, needle: &str, max_iters: usize) -> bool {
        for _ in 0..max_iters {
            if let Ok(url) = self.driver.current_url().await {
                if url.as_str().contains(needle) {
                    return true;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    /// Capture failure-triage artifacts — a PNG screenshot and the live page
    /// source — into `dir` as `<stem>.png` / `<stem>.html`, returning their
    /// **absolute** paths. Call **before** any reap/quit, while the session is
    /// live. `dir` must be absolute so the paths survive the Bazel package-dir
    /// chdir — see [`artifact_dir`].
    pub async fn save_failure_artifacts(
        &self,
        dir: &Path,
        stem: &str,
    ) -> Result<(PathBuf, PathBuf), String> {
        let png = self
            .driver
            .screenshot_as_png()
            .await
            .map_err(|e| format!("screenshot failed: {e}"))?;
        let html = self
            .driver
            .source()
            .await
            .map_err(|e| format!("page source failed: {e}"))?;
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let png_path = dir.join(format!("{stem}.png"));
        let html_path = dir.join(format!("{stem}.html"));
        std::fs::write(&png_path, png).map_err(|e| format!("write {}: {e}", png_path.display()))?;
        std::fs::write(&html_path, html)
            .map_err(|e| format!("write {}: {e}", html_path.display()))?;
        Ok((png_path, html_path))
    }

    /// Test-only worst-case trigger: SIGKILL **only** the `WebDriver` server
    /// (not its group), so it cannot tell the browser to quit — the browser is
    /// orphaned, reproducing the non-graceful exit (a panic/timeout, or the
    /// Firefox<152 SIGTERM bug the module docs cite) the reaper must survive.
    /// Follow with [`reap_tree`](Self::reap_tree) to clean up the orphan.
    #[cfg_attr(
        windows,
        expect(
            clippy::unused_self,
            clippy::missing_const_for_fn,
            reason = "the unix-only kill is cfg'd out on Windows; the signature keeps cfg parity"
        )
    )]
    pub fn simulate_server_crash(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: `kill` with a valid pid and SIGKILL has no memory concerns.
            unsafe {
                libc::kill(self.server_pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }

    /// Graceful teardown: close the `WebDriver` session (the server quits its
    /// browser), sweep the process group as a safety net, then reap the
    /// server. Call **before** stopping the BFF/driver
    /// (`docs/skills/testing.md` §5.4).
    pub async fn quit(self) {
        let Self {
            driver,
            mut server,
            server_pid,
        } = self;
        // Closes the WebDriver session; the server tears down its browser.
        let _ = driver.quit().await;
        // Kill-the-tree safety net: sweep any browser process still in the
        // group BEFORE reaping the server, so its pid (== the pgid) is still
        // held and can't be recycled mid-kill. Harmless if the graceful quit
        // already closed them; load-bearing on Firefox <152 (see the module
        // docs).
        reap_group(server_pid);
        let _ = server.start_kill();
        let _ = server.wait().await;
    }

    /// Worst-case kill-the-tree reaper, used when the server has already died
    /// (the simulated-crash path), so the `WebDriver` client is simply
    /// abandoned — a round-trip would only hang.
    ///
    /// SIGKILLs the whole process group (the server leads it) **and** every
    /// still-tracked pid in `also_kill`. The group kill is the normal path; the
    /// explicit pid kills are belt-and-suspenders for the rare child that escaped
    /// the group (e.g. one that called `setsid`), so no captured process can leak
    /// even if it left the group.
    ///
    /// Deliberately does **not** reap the server: leaving it a zombie keeps its
    /// pid (== the pgid) held, so a group scan run afterwards can't race a
    /// recycled pgid. The server is reaped by `kill_on_drop` when the session is
    /// dropped.
    pub fn reap_tree(&mut self, also_kill: &[u32]) {
        reap_group(self.server_pid);
        for &pid in also_kill {
            kill_pid(pid);
        }
    }
}

/// SIGKILL the whole process group led by `pgid` (the `WebDriver` server, its
/// browser and the browser's processes). A no-op on the rare already-empty
/// group (`killpg` → `ESRCH`).
#[cfg(unix)]
fn reap_group(pgid: u32) {
    // SAFETY: `killpg` with a valid pgid and SIGKILL has no memory concerns.
    unsafe {
        libc::killpg(pgid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
#[expect(
    clippy::unimplemented,
    reason = "deliberate compile-only stub: the @browser layer runs on unix \
              (Linux CI + dev) by design, and a silent no-op would mask a \
              porting error"
)]
fn reap_group(_pgid: u32) {
    unimplemented!("process-group reaping is unix-only");
}

/// SIGKILL a single pid — sweeps a process that escaped the server's group. Safe
/// on an already-dead/zombie pid (`kill` → `ESRCH`); the caller only passes pids
/// it captured moments earlier and has not yet waited, so none is recycled.
#[cfg(unix)]
fn kill_pid(pid: u32) {
    // SAFETY: `kill` with a valid pid and SIGKILL has no memory concerns.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
#[expect(
    clippy::unimplemented,
    reason = "deliberate compile-only stub, same rationale as reap_group above"
)]
fn kill_pid(_pid: u32) {
    unimplemented!("pid reaping is unix-only");
}

/// The **live** (non-zombie) PIDs currently in process group `pgid`. Scopes an
/// orphan check to *this* browser tree — it can never match an unrelated Firefox
/// (a developer's own browser lives in a different group). Zombies (state `Z`)
/// are excluded: they are effectively dead, just not yet reaped by their parent.
#[cfg(target_os = "linux")]
pub fn live_pids_in_group(pgid: u32) -> Vec<u32> {
    let mut pids = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return pids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        }; // numeric pid dirs only
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue; // process exited between readdir and read — already gone
        };
        // /proc/<pid>/stat is `pid (comm) state ppid pgrp ...`. `comm` can contain
        // spaces and parens, so split on the LAST ')': the remaining fields are
        // state(0) ppid(1) pgrp(2) ...
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let state = fields.next().unwrap_or("");
        let _ppid = fields.next();
        let pgrp = fields.next().and_then(|s| s.parse::<u32>().ok());
        if state == "Z" {
            continue; // zombie: counts as dead
        }
        if pgrp == Some(pgid) {
            pids.push(pid);
        }
    }
    pids
}

#[cfg(not(target_os = "linux"))]
#[expect(
    clippy::unimplemented,
    reason = "deliberate compile-only stub: the /proc-based orphan scan is \
              Linux-only, as the @browser layer is by design"
)]
pub fn live_pids_in_group(_pgid: u32) -> Vec<u32> {
    unimplemented!("process-group orphan scan is implemented for Linux only");
}

/// Poll until process group `pgid` has no live members (bounded), returning the
/// final survivor list — empty on success. Gives the just-reaped processes a
/// moment to actually die before the assertion reads the result.
pub async fn wait_until_group_drains(pgid: u32, max_iters: usize) -> Vec<u32> {
    for _ in 0..max_iters {
        let live = live_pids_in_group(pgid);
        if live.is_empty() {
            return live;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    live_pids_in_group(pgid)
}

/// The absolute directory failure artifacts are written to. Prefers Bazel's
/// `TEST_UNDECLARED_OUTPUTS_DIR` (an absolute path Bazel sets for test actions
/// and collects into the test outputs), else the OS temp dir — both absolute, so
/// they survive the Bazel package-dir chdir, unlike a path relative to
/// the original cwd.
pub fn artifact_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("TEST_UNDECLARED_OUTPUTS_DIR") {
        let path = PathBuf::from(dir);
        if path.is_absolute() {
            return path;
        }
    }
    std::env::temp_dir()
}

/// Whether the BFF flushed a non-empty `.profraw` into `coverage_dir` (Bazel
/// coverage). Mirrors bdd-infra's child path `<COVERAGE_DIR>/ui-htmx-%8m.profraw`
/// — the `%8m` online-merge pool expands to `ui-htmx-<n>.profraw` — and the
/// `ui-htmx-` prefix keeps it distinct from rp's (`rp-*`) pool.
pub fn bff_profraw_flushed(coverage_dir: &OsStr) -> bool {
    let Ok(entries) = std::fs::read_dir(Path::new(coverage_dir)) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("ui-htmx-")
            && name.ends_with(".profraw")
            // `is_file()` guards against a (pathological) directory of that name:
            // a dir's metadata len is its block size, not 0, so len()>0 alone lies.
            && entry.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
    })
}

/// Copy the lines `pipe` carries into `sink` until it closes, in the
/// background, so the server's output can be shown when it fails to start
/// and the pipe never fills and blocks it.
fn drain_into(pipe: impl AsyncRead + Unpin + Send + 'static, sink: Arc<Mutex<String>>) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(pipe).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(mut buf) = sink.lock() {
                buf.push_str(&line);
                buf.push('\n');
            }
        }
    });
}

/// The server's captured output, for a startup panic. The guard is dropped
/// before the caller panics, so a poisoned lock just yields no detail rather
/// than masking the cause.
fn log_detail(name: &str, log: &Mutex<String>) -> String {
    let captured = log.lock().map_or_default(|buf| buf.trim_end().to_string());
    if captured.is_empty() {
        format!("({name} printed nothing)")
    } else {
        format!("{name} printed:\n{captured}")
    }
}

/// Wait (bounded, about 10 s) until the server `pid` listens on a TCP port,
/// and return it: the one port it bound. Fails when the server exits first,
/// binds more than one port, or binds none in time.
async fn wait_for_listening_port(server: &mut Child, pid: u32) -> Result<u16, String> {
    for _ in 0..100 {
        if let Ok(Some(status)) = server.try_wait() {
            return Err(format!("exited ({status}) before it listened"));
        }
        match listening_ports(pid).as_slice() {
            [port] => return Ok(*port),
            [] => {}
            ports => return Err(format!("listens on more than one port: {ports:?}")),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("did not listen on a port within 10s".to_string())
}

/// The TCP ports process `pid` listens on, read from `/proc`: the sockets
/// among its open files, matched by inode to the listening entries of
/// `/proc/net/tcp` and `/proc/net/tcp6`.
#[cfg(target_os = "linux")]
fn listening_ports(pid: u32) -> Vec<u16> {
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return Vec::new();
    };
    let inodes: std::collections::HashSet<String> = fds
        .flatten()
        .filter_map(|fd| std::fs::read_link(fd.path()).ok())
        .filter_map(|target| {
            let target = target.to_string_lossy().into_owned();
            target
                .strip_prefix("socket:[")
                .and_then(|rest| rest.strip_suffix(']'))
                .map(str::to_string)
        })
        .collect();
    let mut ports = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        // `sl local_address rem_address st tx_queue:rx_queue tr:tm->when
        // retrnsmt uid timeout inode ...`; a local address is
        // `<hex address>:<hex port>`, and state `0A` is LISTEN.
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (Some(local), Some(state), Some(inode)) =
                (fields.get(1), fields.get(3), fields.get(9))
            else {
                continue;
            };
            if *state != "0A" || !inodes.contains(*inode) {
                continue;
            }
            if let Some(port) = local
                .rsplit(':')
                .next()
                .and_then(|hex| u16::from_str_radix(hex, 16).ok())
            {
                ports.push(port);
            }
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[cfg(not(target_os = "linux"))]
#[expect(
    clippy::unimplemented,
    reason = "deliberate compile-only stub: WebKitGTK, the engine whose server's \
              port is read back, is driven on Linux, and a silent empty answer \
              would mask a porting error"
)]
fn listening_ports(_pid: u32) -> Vec<u16> {
    unimplemented!("reading a process's listening ports is implemented for Linux only")
}

/// Poll the server's `/status` until it reports ready (bounded ~10s); returns
/// whether it became ready. `server` is the port this session's server bound
/// and holds, so whatever answers there is that server. The caller surfaces
/// the server's captured output on `false`.
async fn wait_for_server(server: &str) -> bool {
    let status_url = format!("{server}/status");
    for _ in 0..100 {
        if let Ok(resp) = reqwest::Client::new().get(&status_url).send().await {
            if resp.status().is_success() {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}
