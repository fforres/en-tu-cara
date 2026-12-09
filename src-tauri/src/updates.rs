//! Background updates: look for a new version every 10 minutes, download it
//! quietly, and keep it READY — installing only when the user asks.
//!
//! Before this, the app asked once, ~8s after launch, and never again; a menu-bar
//! app that stays up for weeks therefore never noticed a release unless the user
//! pressed "Check for Updates". Now one thread owns the whole flow and the UI is
//! just a view of [`UpdateStatus`] (so the tray and Settings windows can't
//! disagree, which two independent webview-side checkers would).
//!
//! The one deliberate exception to "never install on its own" is the FIRST check
//! after launch: that is the pre-existing behaviour (the app is, by definition,
//! just starting), and it's how a login-launched menu-bar app picks up releases
//! without the user ever opening Settings. Every later check only downloads — an
//! install restarts the process, and a restart can swallow a live alert.
//!
//! The downloaded bundle is held in memory (the signature is verified by the
//! plugin during `download`, before we ever keep the bytes). Quitting drops it;
//! the next launch's check fetches it again.

use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewWindow};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Update, UpdaterExt};

const CHECK_INTERVAL: Duration = Duration::from_secs(600);
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(8);
/// Frontend event carrying the current [`UpdateStatus`] on every change.
const STATUS_EVENT: &str = "update-status";

/// What the UI shows. `None` = nothing newer is known.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateStatus {
    None,
    Downloading {
        version: String,
    },
    Ready {
        version: String,
        notes: Option<String>,
    },
}

struct Ready {
    version: String,
    notes: Option<String>,
    update: Update,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Inner {
    downloading: Option<String>,
    ready: Option<Ready>,
}

#[derive(Default)]
pub struct UpdateManager {
    inner: Mutex<Inner>,
    /// Serialises check+download cycles: a manual "Check for Updates" while the
    /// background loop is mid-download waits for it instead of starting a second
    /// download of the same bundle.
    cycle: tauri::async_runtime::Mutex<()>,
}

impl UpdateManager {
    fn status(&self) -> UpdateStatus {
        let inner = self.inner.lock().unwrap();
        status_of(inner.downloading.as_deref(), inner.ready.as_ref())
    }
}

fn status_of(downloading: Option<&str>, ready: Option<&Ready>) -> UpdateStatus {
    if let Some(r) = ready {
        return UpdateStatus::Ready {
            version: r.version.clone(),
            notes: r.notes.clone(),
        };
    }
    match downloading {
        Some(v) => UpdateStatus::Downloading {
            version: v.to_string(),
        },
        None => UpdateStatus::None,
    }
}

/// Download only when the offered version isn't the one already held — otherwise
/// every 10-minute tick would re-fetch a bundle we already have.
fn needs_download(ready_version: Option<&str>, offered: &str) -> bool {
    ready_version != Some(offered)
}

/// `(first check delay, interval)`. Test mode may shorten both so the loop can be
/// exercised in seconds; production always uses the constants.
fn schedule(test_secs: Option<u64>) -> (Duration, Duration) {
    match test_secs {
        Some(s) if s > 0 => (Duration::from_secs(s), Duration::from_secs(s)),
        _ => (FIRST_CHECK_DELAY, CHECK_INTERVAL),
    }
}

fn test_interval_secs() -> Option<u64> {
    if !crate::testmode::is_test_mode() {
        return None;
    }
    std::env::var("ENTUCARA_TEST_UPDATE_INTERVAL_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
}

/// Only the trusted first-party windows may drive updates. The takeover alert
/// renders untrusted calendar text and must not be able to restart the process.
fn trusted(window: &WebviewWindow) -> Result<(), String> {
    match window.label() {
        "settings" | "popover" => Ok(()),
        other => Err(format!("window '{other}' may not manage updates")),
    }
}

fn publish<R: Runtime>(app: &AppHandle<R>) {
    let status = app.state::<UpdateManager>().status();
    let _ = app.emit(STATUS_EVENT, &status);
}

/// What one check+download cycle produced.
struct Cycle {
    status: UpdateStatus,
    /// A version finished downloading during THIS cycle (not one already held).
    newly_ready: bool,
}

/// One check, and — if a newer version exists that we don't already hold — one
/// download. Never installs.
async fn run_cycle<R: Runtime>(app: &AppHandle<R>) -> Result<Cycle, String> {
    let mgr = app.state::<UpdateManager>();
    let _cycle = mgr.cycle.lock().await;

    let updater = app.updater().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| e.to_string())? else {
        return Ok(Cycle {
            status: mgr.status(),
            newly_ready: false,
        });
    };

    let held = mgr
        .inner
        .lock()
        .unwrap()
        .ready
        .as_ref()
        .map(|r| r.version.clone());
    if !needs_download(held.as_deref(), &update.version) {
        return Ok(Cycle {
            status: mgr.status(),
            newly_ready: false,
        });
    }

    log::info!(
        "update {} found — downloading in the background",
        update.version
    );
    mgr.inner.lock().unwrap().downloading = Some(update.version.clone());
    publish(app);

    let downloaded = update.download(|_, _| {}, || {}).await;
    let mut inner = mgr.inner.lock().unwrap();
    inner.downloading = None;
    match downloaded {
        Ok(bytes) => {
            log::info!(
                "update {} downloaded and verified — ready to install",
                update.version
            );
            inner.ready = Some(Ready {
                version: update.version.clone(),
                notes: update.body.clone(),
                update,
                bytes,
            });
        }
        Err(e) => {
            drop(inner);
            publish(app);
            return Err(e.to_string());
        }
    }
    drop(inner);
    publish(app);
    Ok(Cycle {
        status: mgr.status(),
        newly_ready: true,
    })
}

/// Install the held update and restart into it. On a failed install the update
/// is put back so the user can retry.
fn install_ready<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let mgr = app.state::<UpdateManager>();
    let ready = mgr
        .inner
        .lock()
        .unwrap()
        .ready
        .take()
        .ok_or_else(|| "no update is ready".to_string())?;
    if let Err(e) = ready.update.install(&ready.bytes) {
        log::warn!("installing update {} failed: {e}", ready.version);
        mgr.inner.lock().unwrap().ready = Some(ready);
        publish(app);
        return Err(e.to_string());
    }
    log::info!("update {} installed — restarting", ready.version);
    app.restart();
}

/// What the loop does after a cycle.
#[derive(Debug, PartialEq)]
enum FollowUp {
    /// First check after launch found an update: install + relaunch (the
    /// pre-existing launch behaviour).
    InstallNow,
    /// A later check finished downloading a version: tell the user once, don't
    /// touch the running app.
    Announce,
    Nothing,
}

fn follow_up(first_check: bool, newly_ready: bool) -> FollowUp {
    match (first_check, newly_ready) {
        (_, false) => FollowUp::Nothing,
        (true, true) => FollowUp::InstallNow,
        (false, true) => FollowUp::Announce,
    }
}

/// A macOS notification, except in scripted (test-mode) runs, which stay silent
/// but still log that one would have been shown.
fn notify(app: &AppHandle, title: &str, body: &str) {
    log::info!("notification: {title} — {body}");
    if crate::testmode::is_test_mode() {
        return;
    }
    let _ = app.notification().builder().title(title).body(body).show();
}

/// Start the background loop. Release builds only (a `pnpm tauri:dev` debug
/// binary must never replace itself), plus test builds that point the updater
/// at a local server via config.
pub fn spawn_update_loop(app: &AppHandle) {
    if cfg!(debug_assertions) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let (first_delay, interval) = schedule(test_interval_secs());
        std::thread::sleep(first_delay);
        let mut first = true;
        let mut last_error: Option<String> = None;
        loop {
            // A failing check (offline, proxy, bad manifest) repeats every tick,
            // and WARN+ ships to PostHog — so log each DISTINCT failure once, at
            // info, and stay quiet until it changes or clears.
            let newly_ready = match tauri::async_runtime::block_on(run_cycle(&app)) {
                Ok(cycle) => {
                    last_error = None;
                    log::debug!("update check: {:?}", cycle.status);
                    cycle.newly_ready
                }
                Err(e) => {
                    if last_error.as_deref() != Some(e.as_str()) {
                        log::info!("update check failed: {e}");
                    }
                    last_error = Some(e);
                    false
                }
            };
            let version = match app.state::<UpdateManager>().status() {
                UpdateStatus::Ready { version, .. } => version,
                _ => String::new(),
            };
            match follow_up(first, newly_ready) {
                FollowUp::InstallNow => {
                    notify(
                        &app,
                        "Updating En Tu Cara",
                        &format!("Installing v{version}…"),
                    );
                    if let Err(e) = install_ready(&app) {
                        log::warn!("launch-time install failed: {e}");
                    }
                }
                FollowUp::Announce => notify(
                    &app,
                    "En Tu Cara update ready",
                    &format!("v{version} is downloaded. Open Settings → About to restart into it."),
                ),
                FollowUp::Nothing => {}
            }
            first = false;
            std::thread::sleep(interval);
        }
    });
}

#[tauri::command]
pub fn get_update_status(app: AppHandle, window: WebviewWindow) -> Result<UpdateStatus, String> {
    trusted(&window)?;
    Ok(app.state::<UpdateManager>().status())
}

/// The manual "Check for Updates" button: the same cycle the loop runs, so it
/// also downloads what it finds.
#[tauri::command]
pub async fn check_for_update_now(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<UpdateStatus, String> {
    trusted(&window)?;
    run_cycle(&app).await.map(|c| c.status)
}

#[tauri::command]
pub async fn install_ready_update(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    trusted(&window)?;
    install_ready(&app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_version_is_not_downloaded_again_but_a_newer_one_is() {
        assert!(needs_download(None, "0.10.4"));
        assert!(!needs_download(Some("0.10.4"), "0.10.4"));
        assert!(needs_download(Some("0.10.4"), "0.10.5"));
    }

    #[test]
    fn production_checks_every_ten_minutes_after_a_short_launch_delay() {
        assert_eq!(schedule(None), (FIRST_CHECK_DELAY, CHECK_INTERVAL));
        assert_eq!(CHECK_INTERVAL, Duration::from_secs(600));
        // A zero/garbage override must not turn into a busy loop.
        assert_eq!(schedule(Some(0)), (FIRST_CHECK_DELAY, CHECK_INTERVAL));
    }

    #[test]
    fn test_mode_can_shorten_the_schedule() {
        assert_eq!(
            schedule(Some(4)),
            (Duration::from_secs(4), Duration::from_secs(4))
        );
    }

    #[test]
    fn only_a_fresh_download_does_anything_and_only_launch_installs() {
        assert_eq!(follow_up(true, true), FollowUp::InstallNow);
        assert_eq!(follow_up(false, true), FollowUp::Announce);
        // Nothing new (up to date, already holding it, or the check failed):
        // never a repeat notification, never an install.
        assert_eq!(follow_up(true, false), FollowUp::Nothing);
        assert_eq!(follow_up(false, false), FollowUp::Nothing);
    }

    #[test]
    fn status_reflects_downloading_then_ready() {
        assert_eq!(status_of(None, None), UpdateStatus::None);
        assert_eq!(
            status_of(Some("1.2.3"), None),
            UpdateStatus::Downloading {
                version: "1.2.3".into()
            }
        );
    }

    #[test]
    fn status_serialises_with_a_state_tag_the_frontend_switches_on() {
        let json = serde_json::to_value(UpdateStatus::Ready {
            version: "1.2.3".into(),
            notes: Some("n".into()),
        })
        .unwrap();
        assert_eq!(json["state"], "ready");
        assert_eq!(json["version"], "1.2.3");
        assert_eq!(
            serde_json::to_value(UpdateStatus::None).unwrap()["state"],
            "none"
        );
    }
}
