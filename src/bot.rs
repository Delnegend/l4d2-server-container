//! Discord control: slash commands through poise, and the bot's presence
//! mirroring the server (map and player count).

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use poise::CreateReply;
use poise::serenity_prelude as serenity;
use tokio::sync::{Mutex, oneshot};
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

use crate::a2s;
use crate::config::Discord;
use crate::names::Catalog;
use crate::state::{AppState, Control, Phase};

/// Embed color for a healthy server.
pub const GREEN: u32 = 0x003B_A55D;
/// Embed color for a transitional server state.
pub const YELLOW: u32 = 0x00FA_A61A;
/// Embed color for a stopped or crashed server.
pub const RED: u32 = 0x00ED_4245;

/// Shared data available to Discord commands.
pub struct Data {
    /// Shared server state and controls.
    pub(crate) app_state: Arc<AppState>,
    /// Discord user IDs authorized to run commands.
    pub(crate) allowed: HashSet<u64>,
    /// One map download or delete at a time.
    pub(crate) maps_lock: Mutex<()>,
}

/// Error type used by the command framework.
pub type Error = anyhow::Error;
/// Command execution context.
pub type Context<'a> = poise::Context<'a, Data, Error>;

/// Start the Discord client and register its commands.
pub async fn run(discord: Discord, app_state: Arc<AppState>) {
    if discord.allowed_users.is_empty() {
        warn!("DISCORD_ALLOWED_USERS is empty, so nobody can use the bot's commands.");
    }
    let allowed = discord.allowed_users.clone();
    let guild_id = discord.guild_id;

    let options = poise::FrameworkOptions {
        commands: command_list(),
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

/// Construct the supported slash commands.
fn command_list() -> Vec<poise::Command<Data, Error>> {
    vec![status(), restart(), maps()]
}

/// The global command set. It works with either install type: added to a
/// server, or added to an admin's own account ("user install"), which needs
/// no shared server. It is usable in the bot's DMs, and in servers too unless
/// a guild-scoped copy already covers that (which would show twice).
/// Other people's DMs and group DMs are left out so replies stay private.
fn global_commands(guild_copy_exists: bool) -> Vec<serenity::CreateCommand> {
    use serenity::{InstallationContext as Install, InteractionContext as Where};
    let mut contexts = vec![Where::BotDm];
    if !guild_copy_exists {
        contexts.insert(0, Where::Guild);
    }
    let mut commands = command_list();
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

// ---------------------------------------------------------------------------
// /status
// ---------------------------------------------------------------------------

/// Format a duration in seconds for display.
fn fmt_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m {s:02}s"),
        _ => format!("{h}h {m:02}m"),
    }
}

/// Show the server's state, current map and who is playing
#[poise::command(slash_command)]
async fn status(ctx: Context<'_>) -> Result<()> {
    ctx.defer().await?;
    let shared = &ctx.data().app_state;
    let s = &shared.settings;
    let phase = shared.phase.borrow().clone();
    let info = shared.info.borrow().clone();
    let uptime = shared
        .started_at
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .map(|t: Instant| fmt_duration(t.elapsed().as_secs()));
    let players = match (shared.query_addr(), &info) {
        (Some(addr), Some(_)) => a2s::query_players(addr).await.ok(),
        _ => None,
    };

    let color = match (&phase, &info) {
        (Phase::Running, Some(_)) => GREEN,
        (Phase::Crashed(_) | Phase::Stopping, _) => RED,
        _ => YELLOW,
    };
    let mut embed = serenity::CreateEmbed::new()
        .title(
            info.as_ref()
                .map_or("Left 4 Dead 2 server", |i| i.name.as_str()),
        )
        .color(color)
        .field("State", phase.label(), true)
        .field("Mode", s.mode.as_str(), true)
        .field("Uptime", uptime.unwrap_or_else(|| "-".into()), true);
    match &info {
        Some(i) => {
            embed = embed
                .field("Map", shared.catalog().label(&i.map), true)
                .field("Players", format!("{}/{}", i.players, i.max_players), true);
        }
        None if phase == Phase::Running => {
            embed = embed.field(
                "Queries",
                format!("Not answering on UDP {}. See the container log.", s.port),
                false,
            );
        }
        None => {}
    }
    if let Some(players) = players.filter(|p| !p.is_empty()) {
        let mut list = String::new();
        for p in players.iter().take(20) {
            let _ = writeln!(
                list,
                "{} | {} pts | {}",
                p.name.replace('`', "'"),
                p.score,
                fmt_duration(
                    Duration::try_from_secs_f32(p.seconds.max(0.0).floor())
                        .map_or(u64::MAX, |duration| duration.as_secs())
                )
            );
        }
        embed = embed.field("Connected", format!("```\n{list}```"), false);
    }
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// /restart
// ---------------------------------------------------------------------------

/// Restart the game server (asks for force if players are connected)
#[poise::command(slash_command)]
async fn restart(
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
            "Back up on `{}` ({}/{} players).",
            i.map, i.players, i.max_players
        ),
        None => {
            "Restarted, but the server is not answering queries yet. Check `/status` in a minute."
                .into()
        }
    }
}

// ---------------------------------------------------------------------------
// /maps
// ---------------------------------------------------------------------------

/// Browse, add and delete custom maps with buttons and menus
#[poise::command(slash_command)]
async fn maps(ctx: Context<'_>) -> Result<()> {
    crate::maps_panel::open(ctx).await
}

/// Cut `s` to at most `max` bytes without splitting a character.
pub fn clip(s: &str, max: usize) -> String {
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
            names == ["status", "restart", "maps"],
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

    #[test]
    /// Durations use the appropriate units.
    fn durations() {
        assert_eq!(fmt_duration(5), "5s");
        assert_eq!(fmt_duration(65), "1m 05s");
        assert_eq!(fmt_duration(3720), "1h 02m");
    }
}
