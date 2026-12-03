//! l4d2d: the container's init process.
//!
//! 1. Reads and validates settings from the environment.
//! 2. Starts the Discord bot, if `DISCORD_TOKEN` is set.
//! 3. Installs or updates the server files and writes the configs.
//! 4. Runs the engine, restarts it when it crashes or when asked to, stops it
//!    after a while with nobody on it (a `/restart` wakes it), and shuts it down
//!    cleanly when the container stops.
//! 5. Meanwhile checks for a game update every six hours and installs it when
//!    nobody is playing.

/// Parse and validate configuration.
mod config;
/// The Discord bot and its slash commands.
mod discord;
/// Set up logging.
mod log;
/// Map files, names and Steam Workshop.
mod maps;
/// Downloads and HTTP.
mod net;
/// The game process and talking to it.
mod server;
/// Install and configure the server.
mod setup;
/// Share application state.
mod state;

use std::sync::Arc;

use std::process::ExitCode;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tracing::{error, info};

use crate::config::Settings;
use crate::state::AppState;

/// Leave immediately, for a second stop signal. Returning from `main` would
/// wait for work running on blocking threads (such as unpacking the server
/// files), which is exactly what the second signal is meant to cut short. As
/// PID 1 of the container, exiting also takes the game server down with it.
#[allow(clippy::exit, reason = "a second stop signal must end the process now")]
fn force_exit() -> ! {
    error!("Second stop signal; exiting now.");
    std::process::exit(130)
}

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
    let (control_tx, control_rx) = state::control_channel();
    let app_state = Arc::new(AppState::new(settings, control_tx));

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
        info!("Stop signal received; shutting down. Send it again to exit at once.");
        let _ = shutdown_tx.send(true);
        // Keep listening: a second signal means "now", whatever is still busy.
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        force_exit();
    });

    if let Some(discord) = discord {
        tokio::spawn(discord::run(discord, app_state.clone()));
    } else {
        info!("DISCORD_TOKEN is not set; the bot is off.");
    }

    tokio::select! {
        result = setup::bootstrap::run(&app_state) => {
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

    tokio::select! {
        () = maps::names::init(&app_state) => {}
        _ = shutdown_rx.wait_for(|stop| *stop) => {
            info!("Stop requested while reading map names; exiting.");
            return ExitCode::SUCCESS;
        }
    }
    // The updater ends only when an update broke the server files.
    let code = tokio::select! {
        code = server::supervisor::run(app_state.clone(), control_rx, shutdown_rx) => code,
        why = server::updater::run(app_state) => {
            error!("{why}");
            1
        }
    };
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
