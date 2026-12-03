//! Looks for a newer game build on a schedule and installs it when nobody is
//! playing.
//!
//! Each check asks GitHub for the newest `vanilla-*` release. A newer one is
//! downloaded while the game keeps running, then unpacked only at a quiet
//! moment: the server asleep, or running with nobody on. Otherwise the files
//! wait on disk for the next check.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use chrono::Utc;
use cron::Schedule;
use tracing::{info, warn};

use crate::maps::names;
use crate::net::download;
use crate::setup::bootstrap;
use crate::setup::vanilla::{self, Release};
use crate::state::{AppState, Phase};

/// When the daemon checks for an update: every six hours on the hour, UTC.
/// The fields are second, minute, hour, day of month, month, day of week.
const CHECK_SCHEDULE: &str = "0 0 */6 * * *";

/// Check for updates on schedule for as long as the daemon runs. It returns
/// only when an update left the server files half replaced, with the reason;
/// the daemon then exits, and the container's next start repairs the install.
pub async fn run(app_state: Arc<AppState>) -> String {
    let Ok(schedule) = Schedule::from_str(CHECK_SCHEDULE) else {
        warn!("Update checks are off: the check schedule could not be read.");
        return std::future::pending().await;
    };
    let client = match download::client() {
        Ok(client) => client,
        Err(e) => {
            warn!("Update checks are off: {e:#}");
            return std::future::pending().await;
        }
    };
    info!("Update checks: every six hours (00:00, 06:00, 12:00 and 18:00 UTC).");
    loop {
        let Some(next) = schedule.upcoming(Utc).next() else {
            warn!("Update checks stopped: the schedule has no next time.");
            return std::future::pending().await;
        };
        let wait = next.signed_duration_since(Utc::now()).to_std();
        tokio::time::sleep(wait.unwrap_or_default()).await;
        if let Err(why) = check(&app_state, &client).await {
            return why;
        }
    }
}

/// One scheduled check. `Err` means an update left the files half replaced.
async fn check(app_state: &AppState, client: &reqwest::Client) -> Result<(), String> {
    let data_dir = &app_state.settings.data_dir;
    let release = match vanilla::fetch_latest_release(&app_state.settings, client).await {
        Ok(Some(release)) => release,
        Ok(None) => {
            info!("Update check: no vanilla release found.");
            return Ok(());
        }
        Err(e) => {
            warn!("Update check failed ({e:#}); trying again at the next check.");
            return Ok(());
        }
    };
    let installed = vanilla::installed_tag(data_dir);
    if release.tag() == installed {
        app_state.set_update_available(None);
        info!("Update check: the game is up to date ({installed}).");
        return Ok(());
    }
    app_state.set_update_available(Some(release.tag().to_string()));
    info!(
        "Update check: {} is available (installed: {}).",
        release.tag(),
        shown(&installed)
    );
    let download_dir = vanilla::download_dir(data_dir);
    if let Err(e) = vanilla::download_release(client, &release, &download_dir, &|_| {}).await {
        warn!(
            "Could not download {}: {e:#}. Trying again at the next check.",
            release.tag()
        );
        return Ok(());
    }
    install_when_quiet(app_state, &release, &download_dir).await
}

/// A version tag for the log, with a stand-in for an unknown one.
const fn shown(tag: &str) -> &str {
    if tag.is_empty() { "unknown" } else { tag }
}

/// Whether the server can be stopped for an update without anyone noticing:
/// asleep, or running and known to be empty. An unknown count is not empty.
fn quiet(phase: &Phase, players: Option<u8>) -> bool {
    match phase {
        Phase::Sleeping => true,
        Phase::Running => players == Some(0),
        _ => false,
    }
}

/// Replace the server files with the downloaded `release`, if the server is
/// quiet; otherwise leave the download for the next check. `Err` means the
/// files were left half replaced.
async fn install_when_quiet(
    app_state: &AppState,
    release: &Release,
    download_dir: &Path,
) -> Result<(), String> {
    // The same claim a restart from Discord takes, so none can start meanwhile.
    let Some(_claim) = app_state.try_begin_restart() else {
        info!("A restart is under way; the update waits for the next check.");
        return Ok(());
    };
    // Held until the files are done: the supervisor will not start the engine
    // on half replaced files.
    let _files = app_state.install_lock.lock().await;
    let phase = app_state.phase.borrow().clone();
    if !quiet(&phase, app_state.players_online()) {
        info!(
            "The server is {} and may have players on; the update waits for the next check.",
            phase.label().to_lowercase()
        );
        return Ok(());
    }
    let asleep = phase == Phase::Sleeping;
    if !asleep {
        info!(
            "Nobody is on; stopping the server to install {}.",
            release.tag()
        );
        if !matches!(app_state.request_restart().await, Ok(true)) {
            warn!("The server did not stop; the update waits for the next check.");
            return Ok(());
        }
    }
    app_state.set_phase(Phase::Installing(format!("updating to {}", release.tag())));
    let result = replace_files(app_state, release, download_dir).await;
    if asleep && result.is_ok() {
        app_state.set_phase(Phase::Sleeping);
    }
    result
}

/// Check, unpack and set up the downloaded `release`. A download that fails
/// its check is thrown away and is not an error here: nothing was changed.
async fn replace_files(
    app_state: &AppState,
    release: &Release,
    download_dir: &Path,
) -> Result<(), String> {
    let data_dir = &app_state.settings.data_dir;
    if let Err(e) = vanilla::verify_release(release, download_dir).await {
        warn!(
            "The download of {} failed its check ({e:#}); it is discarded and fetched again at the next check.",
            release.tag()
        );
        let _ = std::fs::remove_dir_all(download_dir);
        return Ok(());
    }
    let from = vanilla::installed_tag(data_dir);
    vanilla::unpack_release(release, download_dir, data_dir)
        .await
        .map_err(|e| format!("Installing {} failed: {e:#}", release.tag()))?;
    let _ = std::fs::remove_dir_all(download_dir);
    bootstrap::prepare(app_state)?;
    app_state.set_installed_version(vanilla::installed_tag(data_dir));
    info!(
        "Server files updated: {} -> {}.",
        shown(&from),
        release.tag()
    );
    names::init(app_state).await;
    Ok(())
}

/// Tests for the update schedule and the quiet-moment rule.
#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Timelike};

    /// The schedule reads, and fires at 00, 06, 12 and 18 o'clock UTC.
    #[test]
    fn the_schedule_fires_every_six_hours() {
        let schedule = Schedule::from_str(CHECK_SCHEDULE).unwrap();
        let start = Utc.with_ymd_and_hms(2026, 12, 3, 5, 59, 59).unwrap();
        let hours: Vec<u32> = schedule.after(&start).take(5).map(|t| t.hour()).collect();
        assert_eq!(hours, [6, 12, 18, 0, 6]);
        let at = schedule.after(&start).next().unwrap();
        assert_eq!((at.minute(), at.second()), (0, 0));
    }

    /// Only a sleeping server, or a running one known to be empty, may be stopped.
    #[test]
    fn only_a_quiet_server_is_updated() {
        assert!(quiet(&Phase::Sleeping, Some(0)));
        assert!(quiet(&Phase::Running, Some(0)));
        assert!(!quiet(&Phase::Running, Some(2)), "someone is on");
        assert!(!quiet(&Phase::Running, None), "the count is unknown");
        for phase in [
            Phase::Starting,
            Phase::Restarting,
            Phase::Crashed("x".into()),
            Phase::Installing("x".into()),
            Phase::Stopping,
        ] {
            assert!(!quiet(&phase, Some(0)), "{phase:?}");
        }
    }
}
