//! `/restart`: stop the game server and start it again, and the two steps
//! other commands reuse to restart it themselves.

use std::time::Duration;

use anyhow::Result;
use poise::CreateReply;
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::discord::Context;
use crate::state::{AppState, Control};

/// Restart the game server (asks for force if players are connected)
#[poise::command(slash_command)]
pub async fn restart(
    ctx: Context<'_>,
    #[description = "Restart even if players are connected"] force: Option<bool>,
) -> Result<()> {
    let shared = ctx.data().app_state.clone();
    let phase = shared.phase.borrow().clone();
    if !phase.accepts_restart() {
        ctx.send(
            CreateReply::default()
                .content(format!(
                    "Can't restart right now: the server is {}.",
                    phase.label().to_lowercase()
                ))
                .ephemeral(true),
        )
        .await?;
        return Ok(());
    }
    let humans = shared.info.borrow().as_ref().map_or(0, |i| i.players);
    if humans > 0 && !force.unwrap_or(false) {
        ctx.send(
            CreateReply::default()
                .content(format!(
                    "{humans} player(s) are connected. Run `/restart force:True` to restart anyway."
                ))
                .ephemeral(true),
        )
        .await?;
        return Ok(());
    }

    let reply = ctx.say("Stopping the server...").await?;
    if !stop_for_restart(&shared).await? {
        reply
            .edit(
                ctx,
                CreateReply::default()
                    .content("The server did not stop within 60s. Check the container log."),
            )
            .await?;
        return Ok(());
    }
    reply
        .edit(
            ctx,
            CreateReply::default().content("Server stopped; starting it again..."),
        )
        .await?;
    let text = wait_until_back(&shared).await;
    reply
        .edit(ctx, CreateReply::default().content(text))
        .await?;
    Ok(())
}

/// Ask the supervisor to restart the server and wait for the old process to
/// stop. `false` means it did not stop within 60 seconds.
///
/// # Errors
/// Returns an error if the supervisor's control channel is closed.
pub async fn stop_for_restart(app_state: &AppState) -> Result<bool> {
    let (done, stopped) = oneshot::channel();
    app_state.control.send(Control::Restart { done }).await?;
    Ok(timeout(Duration::from_secs(60), stopped).await.is_ok())
}

/// Wait up to 3 minutes for the restarted server to answer queries; the
/// result is a sentence for the user.
pub async fn wait_until_back(app_state: &AppState) -> String {
    let mut info_rx = app_state.info.subscribe();
    let back = timeout(
        Duration::from_secs(180),
        info_rx.wait_for(std::option::Option::is_some),
    )
    .await
    .ok()
    .and_then(|r| r.ok().and_then(|i| i.clone()));
    match back {
        Some(i) => format!(
            "Back up on {} ({}/{} players).",
            app_state.catalog().label(&i.map),
            i.players,
            i.max_players
        ),
        None => {
            "Restarted, but the server is not answering queries yet. Check `/status` in a minute."
                .into()
        }
    }
}
