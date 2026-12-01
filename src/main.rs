//! l4d2d: the container's init process.
//!
//! 1. Reads and validates settings from the environment.
//! 2. Starts the Discord bot, if `DISCORD_TOKEN` is set.
//! 3. Installs or updates the server files and writes the configs.
//! 4. Runs the engine, restarts it when it crashes or when asked to, and
//!    shuts it down cleanly when the container stops.

/// Query the game server's status.
mod a2s;
/// Install and configure the server.
mod bootstrap;
/// Run the Discord bot.
mod bot;
/// Parse and validate configuration.
mod config;
/// Download server assets.
mod download;
/// Fetch remote resources.
mod fetch;
/// Set up logging.
mod log;
/// Manage installed maps.
mod maps;
/// Maintain the Discord maps panel.
mod maps_panel;
/// Give maps readable names.
mod names;
/// Talk to the server's remote console.
mod rcon;
/// Share application state.
mod state;
/// Supervise the engine process.
mod supervisor;
/// Move the running server to another map.
mod switch;
/// Read VPK archives.
mod vpk;
/// Manage Steam Workshop content.
mod workshop;

use std::sync::Arc;

use std::process::ExitCode;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tracing::{error, info};

use crate::config::Settings;
use crate::state::AppState;

/// Start the daemon and run until shutdown.
#[tokio::main]
async fn main() -> ExitCode {
    log::init();
    let settings = match Settings::from_env() {
        Ok(settings) => settings,
        Err(error) => {
            error!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let discord = settings.discord.clone();
    let (shared, control_rx) = AppState::new(settings);
    let shared = Arc::new(shared);

    // SIGTERM (container stop) and SIGINT (Ctrl+C) both mean "shut down".
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            error!("Failed to install shutdown signal handlers");
            let _ = shutdown_tx.send(true);
            return;
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        let _ = shutdown_tx.send(true);
    });

    if let Some(discord) = discord {
        tokio::spawn(bot::run(discord, shared.clone()));
    } else {
        info!("DISCORD_TOKEN is not set; the bot is off.");
    }

    tokio::select! {
        result = bootstrap::run(&shared) => {
            if let Err(error) = result {
                error!("{error}");
                return ExitCode::FAILURE;
            }
        }
        _ = shutdown_rx.wait_for(|stop| *stop) => {
            info!("Stop requested during setup; exiting.");
            return ExitCode::SUCCESS;
        }
    }

    names::init(&shared).await;
    let code = supervisor::run(shared, control_rx, shutdown_rx).await;
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
