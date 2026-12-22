//! Real headless-browser session for the `@browser` BDD scenarios — Layer C,
//! obligation P3 (`docs/services/ui-htmx.md` § Three obligations, three layers).
//!
//! geckodriver is treated as an external **system tool** (like OmniSim/ConformU):
//! discovered via `GECKODRIVER_BINARY`, else `geckodriver` on `PATH`. It is
//! spawned with `--port 0` (0.34 or later), so it binds a port the OS picks and
//! prints it, and the harness reads that port back: no 4444 collisions, and no
//! other process's geckodriver can stand in for this one. It runs in **its own
//! process group** (`process_group(0)`), with `kill_on_drop`, then a headless
//! Firefox is connected through [`thirtyfour`]. Firefox is likewise discovered via
//! `FIREFOX_BINARY` when set, else geckodriver auto-detects the system browser.
//!
//! The process group is load-bearing for teardown: geckodriver leads the group,
//! Firefox (and its content processes) inherit it, so the whole tree can be
//! reaped with one `killpg` and an orphan check can be scoped to *that group* —
//! it can never match a developer's own Firefox. On Firefox <152 geckodriver's
//! own exit does not reliably tear Firefox down
//! (<https://bugzilla.mozilla.org/show_bug.cgi?id=1430064>), so
//! [`BrowserSession::quit`] sweeps the group after the graceful `WebDriver`
//! close, and [`BrowserSession::reap_tree`] is the worst-case kill-the-tree path
//! used when geckodriver has already died.
//!
//! Teardown ordering is also load-bearing: [`BrowserSession::quit`] closes the
//! `WebDriver` session — so geckodriver tears Firefox down — and it **must run
//! before** the BFF/driver are stopped (a live session holds connections to the
//! BFF open, which would block the BFF's graceful shutdown and cost it its
//! `.profraw` coverage flush — see `docs/skills/testing.md` §5.4).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thirtyfour::components::SelectElement;
use thirtyfour::prelude::*;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

/// A live browser session: the `WebDriver` client plus the geckodriver child it
/// talks to (which leads the process group the whole browser tree lives in).
pub struct BrowserSession {
    driver: WebDriver,
    geckodriver: Child,
    /// geckodriver's PID. Spawned with `process_group(0)`, so this is also the
    /// **PGID** of the group holding geckodriver + Firefox + content processes —
    /// the single handle the reaper kills and the orphan check scans.
    geckodriver_pid: u32,
}

impl std::fmt::Debug for BrowserSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // WebDriver/Child detail is noise in a World dump; keep the field opaque.
        f.debug_struct("BrowserSession")
            .field("geckodriver_pid", &self.geckodriver_pid)
            .finish_non_exhaustive()
    }
}

impl BrowserSession {
    /// Spawn geckodriver on a port it picks itself and connect a headless
    /// Firefox.
    pub async fn start() -> Self {
        let gecko_bin =
            std::env::var("GECKODRIVER_BINARY").unwrap_or_else(|_| "geckodriver".to_string());
        let mut command = Command::new(&gecko_bin);
        command
            // Port 0: geckodriver binds a port the OS picks and announces it
            // on stdout, so the port this session talks to is one its own
            // geckodriver holds (docs/skills/testing.md §5.12).
            .arg("--port")
            .arg("0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // Lead a new process group (pgid == geckodriver's pid): Firefox and its
        // content processes inherit it, so the whole tree is reapable as a unit
        // and the orphan check is scoped to this group.
        #[cfg(unix)]
        command.process_group(0);
        // Under the lock every spawn in this test process takes.
        let mut geckodriver = bdd_infra::with_spawn_lock_async(|| command.spawn())
            .await
            .unwrap_or_else(|e| panic!("failed to spawn geckodriver ({gecko_bin:?}): {e}"));
        let geckodriver_pid = geckodriver
            .id()
            .expect("geckodriver has no pid immediately after spawn");

        // Drain geckodriver's stderr into a shared buffer so (a) a startup failure
        // (incompatible Firefox, a version too old for `--port 0`, etc.) is
        // reported in the readiness panic instead of being silently swallowed, and
        // (b) a continuously-read pipe can never fill and block geckodriver
        // mid-test. The task ends at EOF when geckodriver is killed during teardown.
        let stderr_log = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = geckodriver.stderr.take() {
            let sink = Arc::clone(&stderr_log);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Ok(mut buf) = sink.lock() {
                        buf.push_str(&line);
                        buf.push('\n');
                    }
                }
            });
        }

        let stdout = geckodriver
            .stdout
            .take()
            .expect("geckodriver's stdout is piped");
        // The rest of stdout is drained in the background until geckodriver
        // exits, so the pipe never fills and blocks it.
        let announced = tokio::time::timeout(
            Duration::from_secs(10),
            bdd_infra::parse_port_after(stdout, "Listening on "),
        )
        .await;
        let port = match announced {
            Ok(Some((port, _stdout_drain))) if port != 0 => port,
            Ok(Some(_)) => panic!(
                "geckodriver announced port 0: `--port 0` needs geckodriver 0.34 or later; {}",
                stderr_detail(&stderr_log)
            ),
            Ok(None) => panic!(
                "geckodriver exited without announcing its port; {}",
                stderr_detail(&stderr_log)
            ),
            Err(elapsed) => panic!(
                "geckodriver did not announce its port within 10s ({elapsed}); {}",
                stderr_detail(&stderr_log)
            ),
        };

        let server = format!("http://127.0.0.1:{port}");
        assert!(
            wait_for_geckodriver(&server).await,
            "geckodriver did not become ready at {server} within 10s; {}",
            stderr_detail(&stderr_log)
        );

        let mut caps = DesiredCapabilities::firefox();
        caps.set_headless().expect("enable Firefox headless");
        if let Ok(binary) = std::env::var("FIREFOX_BINARY") {
            caps.set_firefox_binary(&binary)
                .expect("set Firefox binary path");
        }

        let driver = WebDriver::new(&server, caps)
            .await
            .expect("connect WebDriver to geckodriver");
        // Implicit wait 0: every browser assertion polls explicitly (a
        // snapshot-once read races the async htmx swap).
        driver
            .set_implicit_wait_timeout(Duration::ZERO)
            .await
            .expect("set implicit wait to 0");

        Self {
            driver,
            geckodriver,
            geckodriver_pid,
        }
    }

    /// geckodriver's PID — equal to the PGID of the browser process group.
    pub const fn geckodriver_pid(&self) -> u32 {
        self.geckodriver_pid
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
    /// pixels, move it `wobble` pixels right and down, and let it go: `WebDriver`'s pointer actions, which the page receives
    /// as Pointer Events, and a click where the pointer lets go, whatever
    /// the element (an SVG group, which Element Click cannot scroll to,
    /// among them).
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
            "type": "pointer", "id": "presser",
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

    /// The box of the element matching `css` in the viewport's CSS pixels:
    /// left, top, width and height; `None` when the element is absent.
    pub async fn rect_of(&self, css: &str) -> Option<(f64, f64, f64, f64)> {
        let element = self.driver.find(By::Css(css)).await.ok()?;
        let rect = element.rect().await.ok()?;
        Some((rect.x, rect.y, rect.width, rect.height))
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

    /// Test-only worst-case trigger: SIGKILL **only** the geckodriver process
    /// (not its group), so it cannot tell Firefox to quit — Firefox is orphaned,
    /// reproducing the non-graceful exit (a panic/timeout, or the Firefox<152
    /// SIGTERM bug the module docs cite) the reaper must survive. Follow with
    /// [`reap_tree`](Self::reap_tree) to clean up the orphan.
    #[cfg_attr(
        windows,
        expect(
            clippy::unused_self,
            clippy::missing_const_for_fn,
            reason = "the unix-only kill is cfg'd out on Windows; the signature keeps cfg parity"
        )
    )]
    pub fn simulate_geckodriver_crash(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: `kill` with a valid pid and SIGKILL has no memory concerns.
            unsafe {
                libc::kill(self.geckodriver_pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }

    /// Graceful teardown: close the `WebDriver` session (geckodriver quits Firefox),
    /// sweep the process group as a safety net, then reap geckodriver. Call
    /// **before** stopping the BFF/driver (`docs/skills/testing.md` §5.4).
    pub async fn quit(self) {
        let Self {
            driver,
            mut geckodriver,
            geckodriver_pid,
        } = self;
        // Closes the WebDriver session; geckodriver tears down its Firefox.
        let _ = driver.quit().await;
        // Kill-the-tree safety net: sweep any Firefox/content process still in the
        // group BEFORE reaping geckodriver, so its pid (== the pgid) is still held
        // and can't be recycled mid-kill. Harmless if the graceful quit already
        // closed them; load-bearing on Firefox <152 (see the module docs).
        reap_group(geckodriver_pid);
        let _ = geckodriver.start_kill();
        let _ = geckodriver.wait().await;
    }

    /// Worst-case kill-the-tree reaper, used when geckodriver has already died
    /// (the simulated-crash path), so the `WebDriver` client is simply
    /// abandoned — a round-trip would only hang.
    ///
    /// SIGKILLs the whole process group (geckodriver leads it) **and** every
    /// still-tracked pid in `also_kill`. The group kill is the normal path; the
    /// explicit pid kills are belt-and-suspenders for the rare child that escaped
    /// the group (e.g. one that called `setsid`), so no captured process can leak
    /// even if it left the group.
    ///
    /// Deliberately does **not** reap geckodriver: leaving it a zombie keeps its
    /// pid (== the pgid) held, so a group scan run afterwards can't race a recycled
    /// pgid. geckodriver is reaped by `kill_on_drop` when the session is dropped.
    pub fn reap_tree(&mut self, also_kill: &[u32]) {
        reap_group(self.geckodriver_pid);
        for &pid in also_kill {
            kill_pid(pid);
        }
    }
}

/// SIGKILL the whole process group led by `pgid` (geckodriver + Firefox + content
/// processes). A no-op on the rare already-empty group (`killpg` → `ESRCH`).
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

/// SIGKILL a single pid — sweeps a process that escaped geckodriver's group. Safe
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

/// geckodriver's captured stderr, for a startup panic. The guard is dropped
/// before the caller panics, so a poisoned lock just yields no detail rather
/// than masking the cause.
fn stderr_detail(stderr_log: &Mutex<String>) -> String {
    let captured = stderr_log
        .lock()
        .map_or_default(|buf| buf.trim_end().to_string());
    if captured.is_empty() {
        "(geckodriver produced no stderr)".to_string()
    } else {
        format!("geckodriver stderr:\n{captured}")
    }
}

/// Poll geckodriver's `/status` until it reports ready (bounded ~10s); returns
/// whether it became ready. `server` is the port this session's geckodriver
/// announced, so whatever answers there is that geckodriver. The caller
/// surfaces captured stderr on `false`.
async fn wait_for_geckodriver(server: &str) -> bool {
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
