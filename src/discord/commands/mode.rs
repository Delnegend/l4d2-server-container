//! `/mode`: switch the server between four and eight players.
//!
//! The choice is saved on the data volume and the server is restarted so the
//! mods and `server.cfg` match it. Four players keeps the Steam lobby, which is
//! what makes the in-game Invite Friends button work; eight players drops it.

use anyhow::Result;

use super::restart::{ALREADY_RESTARTING, crowd_objection, refused, restart_and_report};
use super::screen::done_screen;
use crate::config::Mode;
use crate::discord::Context;
use crate::state::Phase;

/// Title of every `/mode` message.
const TITLE: &str = "Change mode";

/// The choices the command offers.
#[derive(poise::ChoiceParameter)]
pub(super) enum Players {
    /// Four players, with the lobby kept for Invite Friends.
    #[name = "4 players (Invite Friends works)"]
    Four,
    /// Eight players, no lobby.
    #[name = "8 players"]
    Eight,
}

impl Players {
    /// The mode this choice stands for.
    const fn mode(&self) -> Mode {
        match self {
            Self::Four => Mode::FourPlayers,
            Self::Eight => Mode::EightPlayers,
        }
    }
}

/// Switch the server between 4 and 8 players and restart it
#[poise::command(slash_command)]
pub(super) async fn mode(
    ctx: Context<'_>,
    #[description = "How many players the server takes"] players: Players,
    #[description = "Switch even if players are connected"] force: Option<bool>,
) -> Result<()> {
    let shared = ctx.data().app_state.clone();
    let wanted = players.mode();
    // Taken before anything is awaited, so two requests cannot both pass.
    let Some(_restart) = shared.try_begin_restart() else {
        ctx.send(refused(TITLE, ALREADY_RESTARTING)).await?;
        return Ok(());
    };
    if wanted == shared.mode() {
        let text = format!("The server is already set to {}.", wanted.label());
        ctx.send(done_screen(TITLE, &text, true).reply()).await?;
        return Ok(());
    }
    let phase = shared.phase.borrow().clone();
    if !phase.accepts_restart() {
        ctx.send(refused(
            TITLE,
            format!(
                "Can't switch right now: the server is {}.",
                phase.label().to_lowercase()
            ),
        ))
        .await?;
        return Ok(());
    }
    if let Some(why) = crowd_objection(&shared, force.unwrap_or(false), "/mode") {
        ctx.send(refused(TITLE, why)).await?;
        return Ok(());
    }
    if let Err(e) = wanted.save(&shared.settings.data_dir) {
        ctx.send(refused(
            TITLE,
            format!("Could not remember the choice: {e}."),
        ))
        .await?;
        return Ok(());
    }
    shared.set_mode(wanted);
    restart_and_report(ctx, &shared, TITLE, phase == Phase::Sleeping).await
}

/// Tests for the choices.
#[cfg(test)]
mod tests {
    use super::*;

    /// Each choice maps to its own mode.
    #[test]
    fn the_choices_map_to_the_modes() {
        assert_eq!(Players::Four.mode(), Mode::FourPlayers);
        assert_eq!(Players::Eight.mode(), Mode::EightPlayers);
    }
}
