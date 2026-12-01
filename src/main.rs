//! l4d2d: the container's init process.
//!
//! 1. Reads and validates settings from the environment.
//! 2. Starts the Discord bot, if DISCORD_TOKEN is set.
//! 3. Installs or updates the server files and writes the configs.
//! 4. Runs the engine, restarts it when it crashes or when asked to, and
//!    shuts it down cleanly when the container stops.

mod a2s;
mod bootstrap;
mod bot;
mod config;
mod download;
mod fetch;
mod log;
mod maps;
mod maps_panel;
mod state;
mod supervisor;
mod vpk;
mod workshop;

use std::sync::Arc;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

use crate::config::Settings;
use crate::state::AppState;

#[tokio::main]
async fn main() {
    let settings = Settings::from_env();
    let discord = settings.discord.clone();
    let (shared, control_rx) = AppState::new(settings);
    let shared = Arc::new(shared);

    // SIGTERM (container stop) and SIGINT (Ctrl+C) both mean "shut down".
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        let mut int = signal(SignalKind::interrupt()).expect("install SIGINT handler");
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        let _ = shutdown_tx.send(true);
    });

    match discord {
        Some(discord) => {
            tokio::spawn(bot::run(discord, shared.clone()));
        }
        None => info!("Discord", "DISCORD_TOKEN is not set; the bot is off."),
    }

    tokio::select! {
        _ = bootstrap::run(&shared) => {}
        _ = shutdown_rx.wait_for(|stop| *stop) => {
            info!("Bootstrap", "Stop requested during setup; exiting.");
            std::process::exit(0);
        }
    }

    let code = supervisor::run(shared, control_rx, shutdown_rx).await;
    std::process::exit(code);
}
