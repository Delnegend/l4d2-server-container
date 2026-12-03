//! Discord control: the connection, who may use it, error reporting and the
//! bot's presence mirroring the server (map and player count). The commands
//! themselves are in `commands/`.

mod commands;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use poise::CreateReply;
use poise::serenity_prelude as serenity;
use tokio::sync::Mutex;
use tracing::{debug, error, info, warn};

use crate::config::Discord;
use crate::maps::names::Catalog;
use crate::server::a2s;
use crate::state::{AppState, Phase};

/// Embed color for a healthy server.
const GREEN: u32 = 0x003B_A55D;
/// Embed color for a transitional server state.
const YELLOW: u32 = 0x00FA_A61A;
/// Embed color for a stopped or crashed server.
const RED: u32 = 0x00ED_4245;

/// Shared data available to Discord commands.
struct Data {
    /// Shared server state and controls.
    app_state: Arc<AppState>,
    /// Discord user IDs authorized to run commands.
    allowed: HashSet<u64>,
    /// One map download or delete at a time.
    maps_lock: Mutex<()>,
}

/// Error type used by the command framework.
type Error = anyhow::Error;
/// Command execution context.
type Context<'a> = poise::Context<'a, Data, Error>;

/// Start the Discord client and register its commands.
pub async fn run(discord: Discord, app_state: Arc<AppState>) {
    if discord.allowed_users.is_empty() {
        warn!("DISCORD_ALLOWED_USERS is empty, so nobody can use the bot's commands.");
    }
    let allowed = discord.allowed_users.clone();
    let guild_id = discord.guild_id;

    let options = poise::FrameworkOptions {
        commands: commands::all(),
        command_check: Some(|ctx| Box::pin(check_allowed(ctx))),
        pre_command: |ctx| {
            Box::pin(async move {
                info!(
                    "{} ({}) ran /{}",
                    ctx.author().name,
                    ctx.author().id,
                    ctx.command().qualified_name
                );
            })
        },
        on_error: |error| Box::pin(on_error(error)),
        ..Default::default()
    };

    let framework = poise::Framework::builder()
        .options(options)
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                if let Some(id) = guild_id {
                    // Guild commands carry no install/interaction contexts;
                    // Discord only reads those on global commands.
                    poise::builtins::register_in_guild(
                        ctx,
                        &framework.options().commands,
                        serenity::GuildId::new(id),
                    )
                    .await?;
                }
                serenity::Command::set_global_commands(ctx, global_commands(guild_id.is_some()))
                    .await?;
                let place = guild_id.map_or_else(
                    || "in every server the bot is in, and in DMs with the bot".into(),
                    |id| format!("in server {id}, and in DMs with the bot"),
                );
                info!(
                    "Logged in as {}; commands available {place}.",
                    ready.user.name
                );
                tokio::spawn(presence_loop(ctx.clone(), app_state.clone()));
                Ok(Data {
                    app_state,
                    allowed,
                    maps_lock: Mutex::new(()),
                })
            })
        })
        .build();

    let client = serenity::ClientBuilder::new(&discord.token, serenity::GatewayIntents::GUILDS)
        .framework(framework)
        .await;
    let result = match client {
        Ok(mut client) => client.start().await.map_err(|e| anyhow!(e)),
        Err(e) => Err(anyhow!(e)),
    };
    if let Err(e) = result {
        error!("The bot stopped: {e:#}. The game server keeps running without it.");
    }
}

/// The global command set. It works with either install type: added to a
/// server, or added to an admin's own account ("user install"), which needs
/// no shared server. It is usable in the bot's DMs, and in servers too unless
/// a guild-scoped copy already covers that (which would show twice).
/// Other people's DMs and group DMs are left out, so the commands only show up
/// where the admin meant to use them.
fn global_commands(guild_copy_exists: bool) -> Vec<serenity::CreateCommand> {
    use serenity::{InstallationContext as Install, InteractionContext as Where};
    let mut contexts = vec![Where::BotDm];
    if !guild_copy_exists {
        contexts.insert(0, Where::Guild);
    }
    let mut commands = commands::all();
    for c in &mut commands {
        c.install_context = Some(vec![Install::Guild, Install::User]);
        c.interaction_context = Some(contexts.clone());
    }
    poise::builtins::create_application_commands(&commands)
}

/// Reject commands from users outside the configured allowlist.
async fn check_allowed(ctx: Context<'_>) -> Result<bool> {
    if ctx.data().allowed.contains(&ctx.author().id.get()) {
        return Ok(true);
    }
    warn!(
        "Refused /{} from {} ({}): not in DISCORD_ALLOWED_USERS.",
        ctx.command().qualified_name,
        ctx.author().name,
        ctx.author().id
    );
    ctx.send(
        CreateReply::default()
            .content("You are not allowed to control this server.")
            .ephemeral(true),
    )
    .await?;
    Ok(false)
}

/// Report command and framework errors to users and logs.
async fn on_error(error: poise::FrameworkError<'_, Data, Error>) {
    match error {
        // Already answered in check_allowed.
        poise::FrameworkError::CommandCheckFailed { .. } => {}
        poise::FrameworkError::Command { error, ctx, .. } => {
            error!("/{} failed: {error:#}", ctx.command().qualified_name);
            let _ = ctx
                .send(
                    CreateReply::default()
                        .content(format!("Failed: {error:#}"))
                        .ephemeral(true),
                )
                .await;
        }
        other => {
            if let Err(e) = poise::builtins::on_error(other).await {
                error!("Error while handling an error: {e}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Presence
// ---------------------------------------------------------------------------

/// Derive the Discord presence from the server state and query data.
fn presence(
    phase: &Phase,
    info: Option<&a2s::Info>,
    catalog: &Catalog,
) -> (String, serenity::OnlineStatus) {
    use serenity::OnlineStatus::{DoNotDisturb, Idle, Online};
    match (phase, info) {
        (Phase::Running, Some(i)) => (
            format!(
                "{} | {}/{} players",
                catalog.label(&i.map),
                i.players,
                i.max_players
            ),
            Online,
        ),
        (Phase::Running, None) => ("Up, but not answering queries".into(), Idle),
        (Phase::Installing(note), _) => (format!("Installing: {note}"), DoNotDisturb),
        (Phase::Starting, _) => ("Starting up".into(), Idle),
        (Phase::Restarting, _) => ("Restarting".into(), Idle),
        (Phase::Crashed(_), _) => ("Crashed, restarting".into(), DoNotDisturb),
        (Phase::Stopping, _) => ("Shutting down".into(), DoNotDisturb),
        (Phase::Sleeping, _) => ("Sleeping, no players. /restart wakes it".into(), Idle),
    }
}

/// Publish presence changes while respecting Discord's rate limit.
async fn presence_loop(ctx: serenity::Context, app_state: Arc<AppState>) {
    let mut phase_rx = app_state.phase.subscribe();
    let mut info_rx = app_state.info.subscribe();
    let mut last = None;
    loop {
        let current = {
            let phase = phase_rx.borrow_and_update().clone();
            let info = info_rx.borrow_and_update().clone();
            presence(&phase, info.as_ref(), &app_state.catalog())
        };
        if last.as_ref() != Some(&current) {
            let (text, status) = current.clone();
            let text = clip(&text, 128);
            debug!("Setting the bot's status to {status:?}: {text}");
            ctx.set_presence(Some(serenity::ActivityData::custom(text)), status);
            last = Some(current);
            // Presence updates are rate limited; never send more than one per 5s.
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        tokio::select! {
            r = phase_rx.changed() => if r.is_err() { return },
            r = info_rx.changed() => if r.is_err() { return },
        }
    }
}

/// Cut `s` to at most `max` bytes without splitting a character.
fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max.saturating_sub(3);
    while !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    format!("{}...", s.get(..end).unwrap_or_default())
}

/// Tests for command visibility and display formatting.
#[cfg(test)]
mod tests {
    use super::*;

    /// Extract serialized names and installation and interaction contexts.
    fn contexts_of(commands: &[serenity::CreateCommand]) -> Result<Vec<(String, String, String)>> {
        commands
            .iter()
            .map(|c| {
                let v = serde_json::to_value(c)?;
                Ok((
                    v.get("name")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| anyhow!("missing command name"))?
                        .to_string(),
                    v.get("integration_types")
                        .ok_or_else(|| anyhow!("missing integration types"))?
                        .to_string(),
                    v.get("contexts")
                        .ok_or_else(|| anyhow!("missing contexts"))?
                        .to_string(),
                ))
            })
            .collect()
    }

    #[test]
    /// Global commands include DMs without duplicating guild commands.
    fn global_commands_reach_dms_without_doubling_a_guild_copy() -> Result<()> {
        // 0 = guild install / guild, 1 = user install / bot DM
        for (name, install, contexts) in contexts_of(&global_commands(false))? {
            anyhow::ensure!(
                install == "[0,1]",
                "{name}: unexpected install types: {install}"
            );
            anyhow::ensure!(
                contexts == "[0,1]",
                "{name}: unexpected contexts: {contexts}"
            );
        }
        let with_guild = contexts_of(&global_commands(true))?;
        let names: Vec<_> = with_guild.iter().map(|c| c.0.as_str()).collect();
        anyhow::ensure!(
            names
                == [
                    "status",
                    "restart",
                    "mode",
                    "download-map",
                    "change-map",
                    "delete-map"
                ],
            "unexpected commands: {names:?}"
        );
        for (name, install, contexts) in with_guild {
            anyhow::ensure!(
                install == "[0,1]",
                "{name}: unexpected install types: {install}"
            );
            anyhow::ensure!(contexts == "[1]", "{name}: unexpected contexts: {contexts}");
        }
        Ok(())
    }

    #[test]
    /// Clipping does not split a UTF-8 character.
    fn clip_respects_characters() {
        assert_eq!(clip("short", 10), "short");
        let long = "Đêm Trắng ".repeat(20);
        let cut = clip(&long, 50);
        assert!(cut.len() <= 50 && cut.ends_with("..."));
    }
}
