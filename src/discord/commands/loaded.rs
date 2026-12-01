//! What the commands that browse maps work from: the installed campaigns, the
//! catalog of everything the server could play, and what the server is doing.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use tokio::time::timeout;

use crate::discord::Context;
use crate::maps::installed::{Campaign, group, list, workshop_ids};
use crate::maps::names::{self, CampaignInfo, Catalog};
use crate::maps::workshop;
use crate::net::fetch::Fetcher;
use crate::state::AppState;

/// Render the current server phase and player count.
pub(super) fn status_line(app_state: &AppState) -> String {
    let phase = app_state.phase.borrow().clone();
    let info = app_state.info.borrow().clone();
    match (&phase, &info) {
        (crate::state::Phase::Running, Some(i)) => format!(
            "Server: **Running** on {}, {}/{} players",
            app_state.catalog().label(&i.map),
            i.players,
            i.max_players
        ),
        _ => format!("Server: **{}**", phase.label()),
    }
}

/// What the screens need to know about the running server.
#[derive(Default)]
pub(super) struct Live {
    /// The server's state as one line.
    pub(super) status: String,
    /// When the server process started, if it is running.
    pub(super) started: Option<SystemTime>,
}

/// Gather what the screens show about the running server.
pub(super) fn live(app_state: &AppState) -> Live {
    let since = *app_state
        .started_at
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Live {
        status: status_line(app_state),
        started: since.and_then(|at| SystemTime::now().checked_sub(at.elapsed())),
    }
}

/// Whether the server has loaded a campaign. An addon written after the
/// server started is not loaded until the server restarts.
pub(super) fn is_loaded(campaign: &CampaignInfo, started: Option<SystemTime>) -> bool {
    match (campaign.custom, campaign.newest_file, started) {
        (true, Some(newest), Some(started)) => newest <= started,
        _ => true,
    }
}

/// What the commands that browse maps work from: the installed campaigns and
/// the catalog of everything the server could play.
#[derive(Default)]
pub(super) struct Loaded {
    /// Campaigns installed in the addons folder.
    pub(super) campaigns: Vec<Campaign>,
    /// Every campaign with readable names: the game's own, then the installed
    /// ones, in the same order as `campaigns`.
    pub(super) catalog: Arc<Catalog>,
}

/// Rescan the addons folder, asking Steam for the titles of numbered files it
/// has not been asked about yet (slow or blocked Steam only costs the titles),
/// and refresh the shared catalog so the status line uses the same names.
pub(super) async fn load(ctx: Context<'_>, fetcher: &Fetcher) -> Result<Loaded> {
    let app_state = &ctx.data().app_state;
    let addons = app_state.settings.addons_dir();
    let files = tokio::task::spawn_blocking(move || list(&addons)).await??;

    let fresh: Vec<String> = {
        let mut cache = app_state
            .steam_titles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fresh: Vec<String> = workshop_ids(&files)
            .into_iter()
            .filter(|id| !cache.asked.contains(id))
            .collect();
        cache.asked.extend(fresh.iter().cloned());
        fresh
    };
    if !fresh.is_empty()
        && let Ok(Ok(items)) =
            timeout(Duration::from_secs(10), workshop::details(fetcher, &fresh)).await
    {
        let mut cache = app_state
            .steam_titles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.known.extend(
            items
                .into_iter()
                .filter(|i| i.result == 1)
                .map(|i| (i.id, i.title)),
        );
    }
    let titles = app_state
        .steam_titles
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .known
        .clone();
    let campaigns = group(files, &titles);
    let catalog = app_state
        .catalog()
        .with_custom(campaigns.iter().map(names::custom_info).collect());
    app_state.set_catalog(catalog.clone());
    Ok(Loaded {
        campaigns,
        catalog: Arc::new(catalog),
    })
}
