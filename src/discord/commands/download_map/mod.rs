//! `/download-map`: install maps from Steam Workshop links, Workshop IDs or direct
//! links, then restart the server so they load.
//!
//! The command opens a form as its reply, with one field that takes a link or
//! ID per line. Submitting it installs everything, and restarts the server if
//! something new arrived and nobody is playing (a restart disconnects
//! everyone, so with players on, the admin is told and left to decide).

mod parse;
mod report;
mod run;

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use poise::serenity_prelude as serenity;
use tracing::warn;

use super::loaded::load;
use super::restart::{ALREADY_RESTARTING, stop_for_restart, wait_until_back};
use super::screen::{Screen, busy, done_screen};
use crate::discord::Context;
use crate::net::fetch::Fetcher;
use crate::state::Phase;

/// How long the form may stay open before the command gives up waiting.
const FORM_WAIT: Duration = Duration::from_mins(10);

/// Title of the Download maps form. Kept short and plain; what submitting does is
/// explained in the form's hint and in the panel's text.
const DOWNLOAD_TITLE: &str = "Download maps";
/// Label of the form's one field (Discord allows 45 characters).
const DOWNLOAD_LABEL: &str = "Links or Workshop IDs, one per line";
/// Greyed-out hint inside the empty field (Discord allows 100 characters).
const DOWNLOAD_HINT: &str = "https://steamcommunity.com/sharedfiles/filedetails/?id=...\nRestarts the server if nobody is playing.";

/// Whether to restart the server by itself after maps were installed.
#[derive(Debug, PartialEq, Eq)]
enum AutoRestart {
    /// Restart now.
    Now,
    /// Leave the server running, for this reason.
    Skip(String),
}

/// Decide whether newly installed maps may restart the server right away.
/// Restarting disconnects everyone, so it only happens on a server known to
/// be empty: `None` players (the count is unknown) is not empty.
fn auto_restart(phase: &Phase, players: Option<u8>) -> AutoRestart {
    // Installing maps is no reason to wake a server nobody is on.
    if *phase == Phase::Sleeping {
        return AutoRestart::Skip(
            "The server is asleep (nobody was on it), so it was not started. The new maps load the next time you run `/restart`."
                .into(),
        );
    }
    if !phase.accepts_restart() {
        return AutoRestart::Skip(format!(
            "The server is {}, so it was not restarted. Run `/restart` once it is up to load the new maps.",
            phase.label().to_lowercase()
        ));
    }
    match players {
        Some(0) => AutoRestart::Now,
        Some(players) => AutoRestart::Skip(format!(
            "{players} player(s) are connected, so the server was not restarted. Run `/restart` when they are done to load the new maps."
        )),
        None => AutoRestart::Skip(
            "The number of players is unknown (the server is not answering queries), so it was not restarted. Run `/restart` to load the new maps."
                .into(),
        ),
    }
}

/// The admin's message once the form is submitted. Everything after the form
/// is edited into the reply to the submission, whose token is valid for 15
/// minutes from the submission (the slash command's own token would run out
/// 15 minutes after the command, which the form may already have used up).
struct Progress<'a> {
    /// The command's context, for the connection.
    ctx: Context<'a>,
    /// The form submission the reply belongs to.
    submitted: serenity::ModalInteraction,
}

impl Progress<'_> {
    /// Replace the message with `screen`.
    async fn edit(&self, screen: Screen) -> Result<()> {
        self.submitted
            .edit_response(self.ctx, screen.into_edit())
            .await?;
        Ok(())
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
#[poise::command(slash_command, rename = "download-map")]
pub(super) async fn download_map(ctx: Context<'_>) -> Result<()> {
    let poise::Context::Application(app) = ctx else {
        return Ok(());
    };
    let id = ctx.id().to_string();
    let field = serenity::CreateInputText::new(
        serenity::InputTextStyle::Paragraph,
        DOWNLOAD_LABEL,
        "source",
    )
    .placeholder(DOWNLOAD_HINT)
    .max_length(4000)
    .required(true);
    let form = serenity::CreateModal::new(id.clone(), DOWNLOAD_TITLE)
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
    // Answer the submission with a private "thinking" message, which closes the
    // form and which the progress and the result are then edited into.
    submitted
        .create_response(
            ctx,
            serenity::CreateInteractionResponse::Defer(
                serenity::CreateInteractionResponseMessage::new().ephemeral(true),
            ),
        )
        .await?;
    let raw = modal_text(&submitted);
    install_text(&Progress { ctx, submitted }, &raw).await
}

/// Install what was typed into the form and report how it went.
async fn install_text(progress: &Progress<'_>, raw: &str) -> Result<()> {
    let ctx = progress.ctx;
    let plan = parse::parse_sources(raw);
    if plan.is_empty() {
        let text = "Paste at least one Steam Workshop link or ID, or a direct link to a .vpk or .zip, one per line.";
        progress
            .edit(done_screen(DOWNLOAD_TITLE, text, false))
            .await?;
        return Ok(());
    }
    progress.edit(busy(DOWNLOAD_TITLE, "Working...")).await?;
    let fetcher = Fetcher::new()?;
    let (notice, changed) = run::install(progress, &fetcher, plan).await;
    // Keep the status line's names in step with what is installed.
    if let Err(e) = load(ctx, &fetcher).await {
        warn!("Could not refresh the map names: {e:#}");
    }
    let text = if changed {
        // The restart's outcome goes first, so a long list of results cannot
        // push it off the end.
        format!("{}\n\n{notice}", restart_after_install(progress).await)
    } else {
        notice
    };
    progress
        .edit(done_screen(DOWNLOAD_TITLE, &text, changed))
        .await?;
    Ok(())
}

/// Restart the server so the new maps load, unless that would disconnect
/// players (or might, the count being unknown) or the server is busy. Returns
/// what to tell the admin.
async fn restart_after_install(progress: &Progress<'_>) -> String {
    let app_state = &progress.ctx.data().app_state;
    let phase = app_state.phase.borrow().clone();
    let players = app_state.players_online();
    match auto_restart(&phase, players) {
        AutoRestart::Now => {
            // Taken together with the decision, before anything is awaited.
            let Some(_restart) = app_state.try_begin_restart() else {
                return format!(
                    "{ALREADY_RESTARTING} If the new maps are missing afterwards, run `/restart`."
                );
            };
            restart(progress).await
        }
        AutoRestart::Skip(why) => why,
    }
}

/// Restart the game server, showing progress in the panel.
async fn restart(progress: &Progress<'_>) -> String {
    let shared = &progress.ctx.data().app_state;
    let _ = progress
        .edit(busy(DOWNLOAD_TITLE, "Stopping the server..."))
        .await;
    match stop_for_restart(shared).await {
        Ok(true) => {
            let _ = progress
                .edit(busy(DOWNLOAD_TITLE, "Server stopped; starting it again..."))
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
        assert_eq!(auto_restart(&Phase::Running, Some(0)), AutoRestart::Now);
        assert_eq!(auto_restart(&Phase::Starting, Some(0)), AutoRestart::Now);
        let AutoRestart::Skip(busy) = auto_restart(&Phase::Running, Some(3)) else {
            panic!("a server with players must not be restarted");
        };
        assert!(busy.contains("3 player(s) are connected"), "{busy}");
        assert!(busy.contains("/restart"), "{busy}");
        // Nobody can say who is on: leave it alone and say why.
        let AutoRestart::Skip(unknown) = auto_restart(&Phase::Running, None) else {
            panic!("a server with an unknown player count must not be restarted");
        };
        assert!(unknown.contains("unknown"), "{unknown}");
        // Asleep: an install does not wake it, and the admin is told so.
        let AutoRestart::Skip(asleep) = auto_restart(&Phase::Sleeping, Some(0)) else {
            panic!("an install must not wake a sleeping server");
        };
        assert!(
            asleep.contains("asleep") && asleep.contains("/restart"),
            "{asleep}"
        );
        // Mid-install, mid-restart or shutting down: leave it alone.
        for phase in [
            Phase::Installing("x".into()),
            Phase::Restarting,
            Phase::Stopping,
        ] {
            assert!(
                matches!(auto_restart(&phase, Some(0)), AutoRestart::Skip(_)),
                "{phase:?}"
            );
        }
    }

    /// The form stays plain and fits Discord's limits; the restart is explained
    /// in the hint inside the field and in the command's description.
    #[test]
    fn the_add_form_is_plain_and_fits_discords_limits() {
        assert_eq!(DOWNLOAD_TITLE, "Download maps");
        assert!(DOWNLOAD_LABEL.chars().count() <= 45, "label");
        assert!(
            DOWNLOAD_HINT.chars().count() <= 100,
            "hint is {} characters",
            DOWNLOAD_HINT.chars().count()
        );
        assert!(DOWNLOAD_HINT.contains("Restarts the server if nobody is playing"));
    }
}
