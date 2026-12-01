//! Discord control: slash commands through poise, and the bot's presence
//! mirroring the server (map and player count).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use poise::CreateReply;
use poise::serenity_prelude as serenity;
use tokio::sync::{Mutex, oneshot};
use tokio::time::timeout;

use crate::a2s;
use crate::config::Discord;
use crate::download::human_size;
use crate::fetch::Fetcher;
use crate::info;
use crate::maps;
use crate::state::{AppState, Control, Phase};
use crate::workshop;

const TAG: &str = "Discord";
const GREEN: u32 = 0x3BA55D;
const YELLOW: u32 = 0xFAA61A;
const RED: u32 = 0xED4245;

pub struct Data {
    app_state: Arc<AppState>,
    allowed: HashSet<u64>,
    /// One map download or delete at a time.
    maps_lock: Mutex<()>,
}

type Error = anyhow::Error;
type Context<'a> = poise::Context<'a, Data, Error>;

pub async fn run(discord: Discord, app_state: Arc<AppState>) {
    if discord.allowed_users.is_empty() {
        info!(
            TAG,
            "WARNING: DISCORD_ALLOWED_USERS is empty, so nobody can use the bot's commands."
        );
    }
    let allowed = discord.allowed_users.clone();
    let guild_id = discord.guild_id;

    let options = poise::FrameworkOptions {
        commands: command_list(),
        command_check: Some(|ctx| Box::pin(check_allowed(ctx))),
        pre_command: |ctx| {
            Box::pin(async move {
                info!(
                    TAG,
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
                let place = match guild_id {
                    Some(id) => format!("in server {id}, and in DMs with the bot"),
                    None => "in every server the bot is in, and in DMs with the bot".into(),
                };
                info!(
                    TAG,
                    "Logged in as {}; commands available {place}.", ready.user.name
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
        eprintln!("[{TAG}] The bot stopped: {e:#}. The game server keeps running without it.");
    }
}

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

async fn check_allowed(ctx: Context<'_>) -> Result<bool> {
    if ctx.data().allowed.contains(&ctx.author().id.get()) {
        return Ok(true);
    }
    info!(
        TAG,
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

async fn on_error(error: poise::FrameworkError<'_, Data, Error>) {
    match error {
        // Already answered in check_allowed.
        poise::FrameworkError::CommandCheckFailed { .. } => {}
        poise::FrameworkError::Command { error, ctx, .. } => {
            eprintln!(
                "[{TAG}] /{} failed: {error:#}",
                ctx.command().qualified_name
            );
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
                eprintln!("[{TAG}] Error while handling an error: {e}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Presence
// ---------------------------------------------------------------------------

fn presence(phase: &Phase, info: Option<&a2s::Info>) -> (String, serenity::OnlineStatus) {
    use serenity::OnlineStatus::*;
    match (phase, info) {
        (Phase::Running, Some(i)) => (
            format!("{} | {}/{} players", i.map, i.players, i.max_players),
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

async fn presence_loop(ctx: serenity::Context, app_state: Arc<AppState>) {
    let mut phase_rx = app_state.phase.subscribe();
    let mut info_rx = app_state.info.subscribe();
    let mut last = None;
    loop {
        let current = {
            let phase = phase_rx.borrow_and_update().clone();
            let info = info_rx.borrow_and_update().clone();
            presence(&phase, info.as_ref())
        };
        if last.as_ref() != Some(&current) {
            let (text, status) = current.clone();
            let text = clip(&text, 128);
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
        .unwrap()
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
            embed = embed.field("Map", format!("`{}`", i.map), true).field(
                "Players",
                format!("{}/{}", i.players, i.max_players),
                true,
            );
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
                fmt_duration(p.seconds.max(0.0) as u64)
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
    let (done, stopped) = oneshot::channel();
    shared.control.send(Control::Restart { done }).await?;
    if timeout(Duration::from_secs(60), stopped).await.is_err() {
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

    let mut info_rx = shared.info.subscribe();
    let back = timeout(Duration::from_secs(180), info_rx.wait_for(|i| i.is_some()))
        .await
        .ok()
        .and_then(|r| r.ok().and_then(|i| i.clone()));
    let text = match back {
        Some(i) => format!(
            "Back up on `{}` ({}/{} players).",
            i.map, i.players, i.max_players
        ),
        None => {
            "Restarted, but the server is not answering queries yet. Check `/status` in a minute."
                .into()
        }
    };
    reply
        .edit(ctx, CreateReply::default().content(text))
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// /maps
// ---------------------------------------------------------------------------

/// Manage custom maps (addon VPKs)
#[poise::command(
    slash_command,
    subcommands("maps_list", "maps_add", "maps_delete"),
    subcommand_required
)]
async fn maps(_: Context<'_>) -> Result<()> {
    Ok(())
}

/// Cut `s` to at most `max` bytes without splitting a character.
fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max.saturating_sub(3);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

/// Take the map lock, or tell the user another map job is running. Waiting
/// instead would let Discord's 3-second reply deadline pass.
async fn maps_guard<'a>(ctx: Context<'a>) -> Result<Option<tokio::sync::MutexGuard<'a, ()>>> {
    match ctx.data().maps_lock.try_lock() {
        Ok(guard) => Ok(Some(guard)),
        Err(_) => {
            ctx.send(
                CreateReply::default()
                    .content(
                        "Another map download or delete is running. Try again when it finishes.",
                    )
                    .ephemeral(true),
            )
            .await?;
            Ok(None)
        }
    }
}

/// Workshop titles for files named after Workshop IDs. Best effort: a slow
/// or unreachable Steam just means no titles.
async fn steam_titles(ids: &[String]) -> HashMap<String, String> {
    if ids.is_empty() {
        return HashMap::new();
    }
    let fetcher = Fetcher::new();
    match timeout(Duration::from_secs(10), workshop::details(&fetcher, ids)).await {
        Ok(Ok(items)) => items
            .into_iter()
            .filter(|i| i.result == 1)
            .map(|i| (i.id, i.title))
            .collect(),
        _ => HashMap::new(),
    }
}

fn campaign_field(c: &maps::Campaign) -> (String, String) {
    let mut value = String::new();
    for f in &c.files {
        let _ = write!(value, "`{}` {}", f.file, human_size(f.size));
        if let Some(t) = f.steam_title.as_deref().filter(|t| *t != c.title) {
            let _ = write!(value, " (Steam: {t})");
        }
        value.push('\n');
    }
    if c.maps.is_empty() {
        value.push_str("No maps found inside.");
    }
    const SHOWN: usize = 10;
    for (i, (map, display)) in c.maps.iter().take(SHOWN).enumerate() {
        let _ = write!(value, "{}. `{map}`", i + 1);
        if !display.is_empty() && !display.eq_ignore_ascii_case(map) {
            let _ = write!(value, " {display}");
        }
        if i == 0 {
            value.push_str(" (start)");
        }
        value.push('\n');
    }
    if c.maps.len() > SHOWN {
        let _ = write!(value, "...and {} more", c.maps.len() - SHOWN);
    }
    (clip(&c.title, 250), clip(value.trim_end(), 1020))
}

/// List the custom maps installed on the server, grouped by campaign
#[poise::command(slash_command, rename = "list")]
async fn maps_list(ctx: Context<'_>) -> Result<()> {
    ctx.defer().await?;
    let addons = ctx.data().app_state.settings.addons_dir();
    let files = tokio::task::spawn_blocking(move || maps::list(&addons)).await??;
    let vpks = files.len();
    let total: u64 = files.iter().map(|m| m.size).sum();
    let titles = steam_titles(&maps::workshop_ids(&files)).await;
    let campaigns = maps::group(files, &titles);

    let mut embed = serenity::CreateEmbed::new()
        .title("Custom maps")
        .color(GREEN);
    if campaigns.is_empty() {
        embed = embed.description("No custom maps installed. Add one with `/maps add`.");
    } else {
        // Discord caps an embed at 25 fields and 6000 characters.
        let mut used = 200;
        let mut shown = 0;
        for c in &campaigns {
            let (name, value) = campaign_field(c);
            if shown == 24 || used + name.len() + value.len() > 5500 {
                break;
            }
            used += name.len() + value.len();
            shown += 1;
            embed = embed.field(name, value, false);
        }
        if shown < campaigns.len() {
            embed = embed.field(
                "More",
                format!("{} more campaigns not shown.", campaigns.len() - shown),
                false,
            );
        }
        embed = embed.footer(serenity::CreateEmbedFooter::new(format!(
            "{} campaigns, {vpks} VPKs, {}. Switch map: !map <name> in chat, or sm_map <name> in the console.",
            campaigns.len(),
            human_size(total)
        )));
    }
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

enum Source {
    /// A direct download, with a file name to fall back on.
    Direct { url: String, hint: String },
    /// Steam Workshop items or collections.
    Workshop(Vec<String>),
}

fn parse_source(raw: &str) -> Result<Source, &'static str> {
    let s = raw.trim();
    if s.starts_with("https://") || s.starts_with("http://") {
        let host = s
            .split("://")
            .nth(1)
            .and_then(|r| r.split(['/', '?', '#', ':']).next())
            .unwrap_or("")
            .to_lowercase();
        if host != "steamcommunity.com" && !host.ends_with(".steamcommunity.com") {
            return Ok(Source::Direct {
                url: s.to_string(),
                hint: maps::name_from_url(s),
            });
        }
    }
    let ids = workshop::extract_ids(s);
    if ids.is_empty() {
        return Err(
            "Give a Steam Workshop link or ID (items or collections), or a direct https:// link to a .vpk or .zip.",
        );
    }
    Ok(Source::Workshop(ids))
}

fn describe(m: &maps::MapFile) -> String {
    let mut line = format!("`{}` ({})", m.file, human_size(m.size));
    if let Some(title) = m.local_title() {
        let _ = write!(line, " {title}");
    }
    let chapters: Vec<&str> = match &m.mission {
        Some(mission) if !mission.maps.is_empty() => {
            mission.maps.iter().map(|(name, _)| name.as_str()).collect()
        }
        _ => m.maps.iter().map(String::as_str).collect(),
    };
    if let Some(first) = chapters.first() {
        let _ = write!(line, ", {} map(s), starts on `{first}`", chapters.len());
    }
    line
}

fn render_outcomes(outcomes: &[maps::Outcome]) -> String {
    let mut text = String::new();
    let mut changed = 0;
    for o in outcomes {
        let line = match &o.result {
            Ok(maps::Done::Installed(m)) => {
                changed += 1;
                format!("Installed {}", describe(m))
            }
            Ok(maps::Done::Updated(m)) => {
                changed += 1;
                format!("Updated {}", describe(m))
            }
            Ok(maps::Done::Current) => format!("Already up to date: {}", o.label),
            Err(why) => format!("Skipped {}: {why}", o.label),
        };
        let _ = writeln!(text, "{line}");
    }
    if changed > 0 {
        text.push_str("\nRun `/restart` to load the changes.");
    }
    text
}

/// Install maps from Steam Workshop, a direct link, or an uploaded file
#[poise::command(slash_command, rename = "add")]
async fn maps_add(
    ctx: Context<'_>,
    #[description = "Steam Workshop link or ID (items or collections), or a direct link to a .vpk/.zip"]
    source: Option<String>,
    #[description = "A .vpk or .zip file (Discord caps upload size; use source for big campaigns)"]
    file: Option<serenity::Attachment>,
) -> Result<()> {
    let source = match (source, file) {
        (Some(raw), None) => match parse_source(&raw) {
            Ok(s) => s,
            Err(why) => {
                ctx.send(CreateReply::default().content(why).ephemeral(true))
                    .await?;
                return Ok(());
            }
        },
        (None, Some(file)) => Source::Direct {
            url: file.url.clone(),
            hint: file.filename.clone(),
        },
        _ => {
            ctx.send(
                CreateReply::default()
                    .content("Give either `source` or `file`, not both.")
                    .ephemeral(true),
            )
            .await?;
            return Ok(());
        }
    };

    let data = ctx.data();
    let Some(_guard) = maps_guard(ctx).await? else {
        return Ok(());
    };
    let reply = ctx.say("Working...").await?;
    let (tx, rx) = tokio::sync::watch::channel(String::from("Working..."));
    let tx = &tx;
    let addons = data.app_state.settings.addons_dir();
    let max = data.app_state.settings.maps_max_bytes;
    let fetcher = Fetcher::new();

    let job = async {
        match source {
            Source::Direct { url, hint } => {
                let name = maps::sanitize(&hint);
                let label = name.clone();
                let installed = maps::add(&addons, &fetcher, &url, &hint, max, |done, total| {
                    tx.send_replace(match total {
                        Some(t) if t > 0 => format!(
                            "Downloading `{name}`: {} of {} ({}%)",
                            human_size(done),
                            human_size(t),
                            done * 100 / t
                        ),
                        _ => format!("Downloading `{name}`: {}", human_size(done)),
                    });
                })
                .await;
                Ok(match installed {
                    Ok(files) => files
                        .into_iter()
                        .map(|m| maps::Outcome {
                            label: m.file.clone(),
                            result: Ok(maps::Done::Installed(m)),
                        })
                        .collect(),
                    Err(e) => vec![maps::Outcome {
                        label,
                        result: Err(format!("{e:#}")),
                    }],
                })
            }
            Source::Workshop(ids) => {
                tx.send_replace(format!("Looking up {} Workshop item(s)...", ids.len()));
                let ids = workshop::expand(&fetcher, &ids).await;
                let items = workshop::details(&fetcher, &ids)
                    .await
                    .map_err(|e| format!("Steam Workshop lookup failed: {e:#}"))?;
                if items.is_empty() {
                    return Err("Steam returned no items for that link or ID.".to_string());
                }
                let items = workshop::with_required(&fetcher, items, |note| {
                    tx.send_replace(note);
                })
                .await
                .map_err(|e| format!("Checking required Workshop items failed: {e:#}"))?;
                Ok(maps::add_workshop(&addons, &fetcher, items, max, |note| {
                    tx.send_replace(note);
                })
                .await)
            }
        }
    };
    tokio::pin!(job);
    let mut tick = tokio::time::interval(Duration::from_secs(4));
    tick.tick().await;
    let result: Result<Vec<maps::Outcome>, String> = loop {
        tokio::select! {
            r = &mut job => break r,
            _ = tick.tick() => {
                let text = clip(&rx.borrow(), 1900);
                // Progress is best-effort; a failed edit must not stop the download.
                let _ = reply.edit(ctx, CreateReply::default().content(text)).await;
            }
        }
    };

    let text = match result {
        Ok(outcomes) => {
            for o in &outcomes {
                match &o.result {
                    Ok(maps::Done::Installed(m) | maps::Done::Updated(m)) => {
                        info!(TAG, "Installed {} ({})", m.file, o.label);
                    }
                    Ok(maps::Done::Current) => {}
                    Err(why) => info!(TAG, "Skipped {}: {why}", o.label),
                }
            }
            render_outcomes(&outcomes)
        }
        Err(why) => why,
    };
    reply
        .edit(ctx, CreateReply::default().content(clip(&text, 1900)))
        .await?;
    Ok(())
}

async fn autocomplete_map(ctx: Context<'_>, partial: &str) -> serenity::CreateAutocompleteResponse {
    let mut choices = Vec::new();
    // Autocomplete skips command checks, so gate it here too.
    if ctx.data().allowed.contains(&ctx.author().id.get()) {
        let addons = ctx.data().app_state.settings.addons_dir();
        let found = tokio::task::spawn_blocking(move || maps::list(&addons))
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        let needle = partial.to_lowercase();
        choices = found
            .into_iter()
            .filter(|m| {
                m.file.to_lowercase().contains(&needle)
                    || m.local_title()
                        .is_some_and(|t| t.to_lowercase().contains(&needle))
            })
            .take(25)
            .map(|m| {
                let label = match m.local_title() {
                    Some(t) => format!("{} | {t}", m.file),
                    None => m.file.clone(),
                };
                serenity::AutocompleteChoice::new(clip(&label, 100), m.file)
            })
            .collect();
    }
    serenity::CreateAutocompleteResponse::new().set_choices(choices)
}

/// Delete a custom map
#[poise::command(slash_command, rename = "delete")]
async fn maps_delete(
    ctx: Context<'_>,
    #[description = "File name, as shown by /maps list"]
    #[autocomplete = "autocomplete_map"]
    name: String,
) -> Result<()> {
    let data = ctx.data();
    let Some(_guard) = maps_guard(ctx).await? else {
        return Ok(());
    };
    let addons = data.app_state.settings.addons_dir();
    let target = name.clone();
    let result = tokio::task::spawn_blocking(move || maps::delete(&addons, &target)).await?;
    let text = match result {
        Ok(()) => {
            info!(TAG, "Deleted {name}");
            format!("Deleted `{name}`. Run `/restart` to unload it from the running server.")
        }
        Err(e) => format!("{e:#}"),
    };
    ctx.say(text).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contexts_of(commands: &[serenity::CreateCommand]) -> Vec<(String, String, String)> {
        commands
            .iter()
            .map(|c| {
                let v = serde_json::to_value(c).unwrap();
                (
                    v["name"].as_str().unwrap().to_string(),
                    v["integration_types"].to_string(),
                    v["contexts"].to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn global_commands_reach_dms_without_doubling_a_guild_copy() {
        // 0 = guild install / guild, 1 = user install / bot DM
        for (name, install, contexts) in contexts_of(&global_commands(false)) {
            assert_eq!(install, "[0,1]", "{name}");
            assert_eq!(contexts, "[0,1]", "{name}");
        }
        let with_guild = contexts_of(&global_commands(true));
        let names: Vec<_> = with_guild.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(names, ["status", "restart", "maps"]);
        for (name, install, contexts) in with_guild {
            assert_eq!(install, "[0,1]", "{name}");
            assert_eq!(contexts, "[1]", "{name}");
        }
    }

    #[test]
    fn sources() {
        match parse_source("https://steamcommunity.com/sharedfiles/filedetails/?id=3079158071") {
            Ok(Source::Workshop(ids)) => assert_eq!(ids, vec!["3079158071"]),
            _ => panic!("workshop link not recognised"),
        }
        match parse_source(" 12345678 23456789 ") {
            Ok(Source::Workshop(ids)) => assert_eq!(ids.len(), 2),
            _ => panic!("bare IDs not recognised"),
        }
        match parse_source("https://cdn.example.org/maps/dbd2.zip?x=1") {
            Ok(Source::Direct { url, hint }) => {
                assert_eq!(url, "https://cdn.example.org/maps/dbd2.zip?x=1");
                assert_eq!(hint, "dbd2.zip");
            }
            _ => panic!("direct link not recognised"),
        }
        // A look-alike host is a direct link, not Workshop.
        assert!(matches!(
            parse_source("https://steamcommunity.com.evil.example/x?id=12345678"),
            Ok(Source::Direct { .. })
        ));
        assert!(parse_source("hello").is_err());
    }

    #[test]
    fn clip_respects_characters() {
        assert_eq!(clip("short", 10), "short");
        let long = "Đêm Trắng ".repeat(20);
        let cut = clip(&long, 50);
        assert!(cut.len() <= 50 && cut.ends_with("..."));
    }

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(5), "5s");
        assert_eq!(fmt_duration(65), "1m 05s");
        assert_eq!(fmt_duration(3720), "1h 02m");
    }
}
