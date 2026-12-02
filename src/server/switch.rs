//! Move the running server to another map, using the server's own remote
//! console, and confirm it got there.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::time::{sleep, timeout};
use tracing::{debug, info};

use crate::server::a2s;
use crate::server::rcon;
use crate::state::AppState;

/// How long the server gets to load the new map before it is called a failure.
const LOAD_TIME: Duration = Duration::from_secs(45);
/// How often to ask the server which map it is on while waiting.
const CHECK_EVERY: Duration = Duration::from_secs(2);

/// Whether `map` is safe to pass to a console command: only letters, digits,
/// underscores and dashes, so a map name cannot carry a second command.
fn is_plain_map_name(map: &str) -> bool {
    !map.is_empty()
        && map.len() <= 64
        && map
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// Whether the server's reply to `changelevel` says it could not load the map.
fn load_failed(reply: &str) -> bool {
    reply.to_lowercase().contains("changelevel failed")
}

/// Switch the server to `map` (its internal name) and wait until it reports
/// being on it.
///
/// # Errors
/// Fails when the name is not a plain map name, the server cannot be reached,
/// the RCON password is wrong, or the server does not move to the map in time.
/// Error messages never contain the map's internal name.
pub async fn change_map(app_state: &AppState, map: &str) -> Result<()> {
    if !is_plain_map_name(map) {
        bail!("that map has a name the server cannot be told to load");
    }
    let addr = app_state
        .query_addr()
        .context("the server is not answering queries yet")?;
    info!("Switching the server to {map}.");
    // The console listens on one address; the query address may differ.
    let console = rcon::server_addr(app_state.settings.port, addr);
    let reply = rcon::exec(
        console,
        &app_state.settings.rcon_password,
        &format!("changelevel {map}"),
    )
    .await
    .context("could not send the command to the server")?;
    if !reply.trim().is_empty() {
        debug!("The server answered the map change with: {}", reply.trim());
    }
    if load_failed(&reply) {
        bail!(
            "the server could not find that map. If it was added after the server started, restart the server first"
        );
    }
    let arrived = timeout(LOAD_TIME, async {
        loop {
            sleep(CHECK_EVERY).await;
            if let Ok(info) = a2s::query_info(addr).await {
                let there = info.map.eq_ignore_ascii_case(map);
                // Keep the shared status fresh instead of waiting for the poller.
                app_state.info.send_replace(Some(info));
                if there {
                    return;
                }
            }
        }
    })
    .await;
    arrived.map_err(|_| {
        anyhow!(
            "the server did not move to it within {} seconds. If the map was added after the server started, restart the server first",
            LOAD_TIME.as_secs()
        )
    })
}

/// Tests for the map name check.
#[cfg(test)]
mod tests {
    use super::*;

    /// The server's own complaint is recognised.
    #[test]
    fn a_failed_change_is_recognised() {
        assert!(load_failed(
            "CModelLoader::Map_IsValid: No such map\nchangelevel failed: x not found"
        ));
        assert!(load_failed("Changelevel FAILED: x not found"));
        assert!(!load_failed(""));
        assert!(!load_failed("---- Host_Changelevel ----"));
    }

    /// Only plain names may reach the console.
    #[test]
    fn only_plain_map_names_are_allowed() {
        assert!(is_plain_map_name("c2m1_highway"));
        assert!(is_plain_map_name("jh6"));
        assert!(is_plain_map_name("my-map_2"));
        assert!(!is_plain_map_name(""));
        assert!(!is_plain_map_name("c1m1; quit"));
        assert!(!is_plain_map_name("map\nquit"));
        assert!(!is_plain_map_name("../x"));
        assert!(!is_plain_map_name(&"a".repeat(65)));
    }

    /// Against a running server, with the same settings it was started with:
    /// `PORT=27015 RCON_PASSWORD=... MAP=c2m1_highway cargo test live_switch -- --ignored --nocapture`,
    /// where the password is the `rcon_password` line of `data/left4dead2/cfg/server.cfg`.
    #[tokio::test]
    #[ignore = "needs a running L4D2 server; set PORT, RCON_PASSWORD and MAP"]
    async fn live_switch() {
        let map = std::env::var("MAP").expect("set MAP");
        let mut settings = crate::config::Settings::from_env().expect("settings");
        // The daemon makes up its own password; the running server has another.
        settings.rcon_password = std::env::var("RCON_PASSWORD").expect("set RCON_PASSWORD");
        let port = settings.port;
        let (control, _requests) = crate::state::control_channel();
        let app_state = AppState::new(settings, control);
        let (addr, before) = a2s::locate(port).await.expect("no server answered");
        *app_state.query_addr.lock().unwrap() = Some(addr);
        println!("before: {}", before.map);
        change_map(&app_state, &map).await.unwrap();
        let after = app_state.info.borrow().clone().expect("no info");
        println!("after: {}", after.map);
        assert!(after.map.eq_ignore_ascii_case(&map));
    }
}
