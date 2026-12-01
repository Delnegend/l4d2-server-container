//! `/add-map`: install maps from Steam Workshop links, Workshop IDs or direct
//! links, then restart the server so they load.
//!
//! The command opens a form as its reply, with one field that takes a link or
//! ID per line. Submitting it installs everything, and restarts the server if
//! something new arrived and nobody is playing (a restart disconnects
//! everyone, so with players on, the admin is told and left to decide).

mod files;
mod parse;
mod report;
mod run;

#[cfg(test)]
pub use files::{Done, add_workshop};

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use poise::serenity_prelude as serenity;
use tracing::warn;

use super::loaded::load;
use super::restart::{stop_for_restart, wait_until_back};
use super::screen::{busy, done_screen};
use crate::bot::Context;
use crate::fetch::Fetcher;
use crate::state::Phase;

/// How long the form may stay open before the command gives up waiting.
const FORM_WAIT: Duration = Duration::from_mins(10);

/// Title of the Add maps form. Kept short and plain; what submitting does is
/// explained in the form's hint and in the panel's text.
const ADD_TITLE: &str = "Add maps";
/// Label of the form's one field (Discord allows 45 characters).
const ADD_LABEL: &str = "Links or Workshop IDs, one per line";
/// Greyed-out hint inside the empty field (Discord allows 100 characters).
const ADD_HINT: &str = "https://steamcommunity.com/sharedfiles/filedetails/?id=...\nRestarts the server if nobody is playing.";

/// Whether to restart the server by itself after maps were installed.
#[derive(Debug, PartialEq, Eq)]
enum AutoRestart {
    /// Restart now.
    Now,
    /// Leave the server running, for this reason.
    Skip(String),
}

/// Decide whether newly installed maps may restart the server right away.
/// Restarting disconnects everyone, so it only happens on an empty server.
fn auto_restart(phase: &Phase, players: u8) -> AutoRestart {
    if !phase.accepts_restart() {
        AutoRestart::Skip(format!(
            "The server is {}, so it was not restarted. Press **Restart server** once it is up to load the new maps.",
            phase.label().to_lowercase()
        ))
    } else if players > 0 {
        AutoRestart::Skip(format!(
            "{players} player(s) are connected, so the server was not restarted. Press **Restart server** when they are done to load the new maps."
        ))
    } else {
        AutoRestart::Now
    }
}

/// The text in the first field of a submitted form.
fn modal_text(submitted: &serenity::ModalInteraction) -> String {
    submitted
        .data
        .components
        .iter()
        .flat_map(|row| row.components.iter())
        .find_map(|c| match c {
            serenity::ActionRowComponent::InputText(field) => field.value.clone(),
            _ => None,
        })
        .unwrap_or_default()
}

/// Install maps from Workshop links or direct links, then restart the server if nobody is playing
#[poise::command(slash_command, rename = "add-map")]
pub async fn add_map(ctx: Context<'_>) -> Result<()> {
    let poise::Context::Application(app) = ctx else {
        return Ok(());
    };
    let id = ctx.id().to_string();
    let field =
        serenity::CreateInputText::new(serenity::InputTextStyle::Paragraph, ADD_LABEL, "source")
            .placeholder(ADD_HINT)
            .max_length(4000)
            .required(true);
    let form = serenity::CreateModal::new(id.clone(), ADD_TITLE)
        .components(vec![serenity::CreateActionRow::InputText(field)]);
    // The form is the command's reply, so it has to go out within three seconds.
    app.interaction
        .create_response(ctx, serenity::CreateInteractionResponse::Modal(form))
        .await?;
    // Later messages are follow-ups to it.
    app.has_sent_initial_response.store(true, Ordering::SeqCst);
    let Some(submitted) = serenity::ModalInteractionCollector::new(ctx)
        .author_id(ctx.author().id)
        .custom_ids(vec![id])
        .timeout(FORM_WAIT)
        .await
    else {
        // Closed without submitting.
        return Ok(());
    };
    // Acknowledge the submission so the form closes.
    let _ = submitted
        .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
        .await;
    install_text(ctx, &modal_text(&submitted)).await
}

/// Install what was typed into the form and report how it went.
async fn install_text(ctx: Context<'_>, raw: &str) -> Result<()> {
    let plan = parse::parse_sources(raw);
    if plan.is_empty() {
        let text = "Paste at least one Steam Workshop link or ID, or a direct link to a .vpk or .zip, one per line.";
        ctx.send(done_screen(ADD_TITLE, text, false).first())
            .await?;
        return Ok(());
    }
    let reply = ctx.send(busy(ADD_TITLE, "Working...").first()).await?;
    let fetcher = Fetcher::new()?;
    let (notice, changed) = run::install(ctx, &reply, &fetcher, plan).await;
    // Keep the status line's names in step with what is installed.
    if let Err(e) = load(ctx, &fetcher).await {
        warn!("Could not refresh the map names: {e:#}");
    }
    let text = if changed {
        // The restart's outcome goes first, so a long list of results cannot
        // push it off the end.
        format!("{}\n\n{notice}", restart_after_install(ctx, &reply).await)
    } else {
        notice
    };
    reply
        .edit(ctx, done_screen(ADD_TITLE, &text, changed).reply())
        .await?;
    Ok(())
}

/// Restart the server so the new maps load, unless that would disconnect
/// players or the server is busy. Returns what to tell the admin.
async fn restart_after_install(ctx: Context<'_>, reply: &poise::ReplyHandle<'_>) -> String {
    let app_state = &ctx.data().app_state;
    let phase = app_state.phase.borrow().clone();
    let players = app_state.info.borrow().as_ref().map_or(0, |i| i.players);
    match auto_restart(&phase, players) {
        AutoRestart::Now => restart(ctx, reply).await,
        AutoRestart::Skip(why) => why,
    }
}

/// Restart the game server, showing progress in the panel.
async fn restart(ctx: Context<'_>, reply: &poise::ReplyHandle<'_>) -> String {
    let shared = &ctx.data().app_state;
    let _ = reply
        .edit(ctx, busy(ADD_TITLE, "Stopping the server...").reply())
        .await;
    match stop_for_restart(shared).await {
        Ok(true) => {
            let _ = reply
                .edit(
                    ctx,
                    busy(ADD_TITLE, "Server stopped; starting it again...").reply(),
                )
                .await;
            wait_until_back(shared).await
        }
        Ok(false) => "The server did not stop within 60s. Check the container log.".into(),
        Err(e) => format!("Could not restart: {e:#}"),
    }
}

/// Tests for the form and the restart decision.
#[cfg(test)]
mod tests {
    use super::*;

    /// New maps restart an empty server by themselves, and nobody else's.
    #[test]
    fn installing_restarts_only_an_empty_running_server() {
        assert_eq!(auto_restart(&Phase::Running, 0), AutoRestart::Now);
        assert_eq!(auto_restart(&Phase::Starting, 0), AutoRestart::Now);
        let AutoRestart::Skip(busy) = auto_restart(&Phase::Running, 3) else {
            panic!("a server with players must not be restarted");
        };
        assert!(busy.contains("3 player(s) are connected"), "{busy}");
        assert!(busy.contains("Restart server"), "{busy}");
        // Mid-install, mid-restart or shutting down: leave it alone.
        for phase in [
            Phase::Installing("x".into()),
            Phase::Restarting,
            Phase::Stopping,
        ] {
            assert!(
                matches!(auto_restart(&phase, 0), AutoRestart::Skip(_)),
                "{phase:?}"
            );
        }
    }

    /// The form stays plain and fits Discord's limits; the restart is explained
    /// in the hint inside the field and in the command's description.
    #[test]
    fn the_add_form_is_plain_and_fits_discords_limits() {
        assert_eq!(ADD_TITLE, "Add maps");
        assert!(ADD_LABEL.chars().count() <= 45, "label");
        assert!(
            ADD_HINT.chars().count() <= 100,
            "hint is {} characters",
            ADD_HINT.chars().count()
        );
        assert!(ADD_HINT.contains("Restarts the server if nobody is playing"));
    }
}
