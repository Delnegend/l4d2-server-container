//! The interactive `/maps` panel: a single message the admin navigates with a
//! dropdown and buttons instead of typing subcommands.
//!
//! ```text
//! list --pick--> campaign --Delete--> confirm --Yes--> list
//!   |  \--Add maps--> modal (link or Workshop ID) --> progress --> list
//!   \--Restart--> (confirm if players are connected) --> progress --> list
//! ```
//!
//! The command waits for clicks in a loop, so a panel stays alive for as long
//! as Discord lets the original response be edited (15 minutes); it stops
//! earlier after 5 idle minutes and then removes its buttons. Only the person
//! who ran `/maps` can use their panel, and the panel is private to them.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures_util::StreamExt as _;
use poise::CreateReply;
use poise::serenity_prelude as serenity;
use serenity::{
    ButtonStyle, CreateActionRow, CreateButton, CreateEmbed, CreateEmbedFooter, CreateSelectMenu,
    CreateSelectMenuKind, CreateSelectMenuOption,
};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use tracing::{debug, info};

use crate::bot::{Context, GREEN, RED, YELLOW, clip, stop_for_restart, wait_until_back};
use crate::download::human_size;
use crate::fetch::Fetcher;
use crate::maps::{self, Campaign};
use crate::state::{AppState, Phase};
use crate::workshop;

/// Campaigns shown per page (and offered in the dropdown).
const PAGE_SIZE: usize = 6;
/// A panel with no clicks for this long closes.
const IDLE: Duration = Duration::from_mins(5);
/// Discord lets the original response be edited for 15 minutes.
const LIFETIME: Duration = Duration::from_mins(14);
// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Screen currently shown by the maps panel.
#[derive(Debug, PartialEq, Eq)]
enum View {
    /// Paginated campaign list.
    List,
    /// Index into `Panel::campaigns`.
    Detail(usize),
    /// Exactly the files shown on the confirmation screen are deleted.
    ConfirmDelete {
        /// Name of the campaign being deleted.
        title: String,
        /// Files and sizes presented for confirmation.
        files: Vec<(String, u64)>,
    },
    /// Confirm a restart while players are connected.
    ConfirmRestart {
        /// Number of connected players.
        players: u8,
    },
}

/// Cached state for an interactive panel session.
#[derive(Default)]
struct Panel {
    /// Campaigns currently installed.
    campaigns: Vec<Campaign>,
    /// Number of installed VPK files.
    vpks: usize,
    /// Combined installed size in bytes.
    total: u64,
    /// Workshop titles already fetched, and the IDs already asked about.
    titles: HashMap<String, String>,
    /// Workshop IDs already requested from Steam.
    asked: HashSet<String>,
    /// Current zero-based page.
    page: usize,
    /// A result line shown at the top of the list.
    notice: Option<String>,
    /// The panel changed maps since the server last started.
    restart_pending: bool,
}

impl Panel {
    /// Rescan `addons/`, asking Steam for the titles of numbered files not
    /// asked about yet. Steam being slow or blocked only costs the titles.
    async fn reload(&mut self, fetcher: &Fetcher, addons: PathBuf) -> Result<()> {
        let files = tokio::task::spawn_blocking(move || maps::list(&addons)).await??;
        self.vpks = files.len();
        self.total = files.iter().map(|m| m.size).sum();
        let ids: Vec<String> = maps::workshop_ids(&files)
            .into_iter()
            .filter(|id| !self.asked.contains(id))
            .collect();
        if !ids.is_empty() {
            self.asked.extend(ids.iter().cloned());
            if let Ok(Ok(items)) =
                timeout(Duration::from_secs(10), workshop::details(fetcher, &ids)).await
            {
                self.titles.extend(
                    items
                        .into_iter()
                        .filter(|i| i.result == 1)
                        .map(|i| (i.id, i.title)),
                );
            }
        }
        self.campaigns = maps::group(files, &self.titles);
        self.page = self
            .page
            .min(page_count(self.campaigns.len()).saturating_sub(1));
        Ok(())
    }
}

/// Number of pages needed for the campaign list.
fn page_count(campaigns: usize) -> usize {
    campaigns.div_ceil(PAGE_SIZE).max(1)
}

/// Bounds of a campaign page, clamped to the list length.
fn page_bounds(page: usize, campaigns: usize) -> std::ops::Range<usize> {
    let start = page.saturating_mul(PAGE_SIZE).min(campaigns);
    start..start.saturating_add(PAGE_SIZE).min(campaigns)
}

/// Render the current server phase and player count.
fn status_line(app_state: &AppState) -> String {
    let phase = app_state.phase.borrow().clone();
    let info = app_state.info.borrow().clone();
    match (&phase, &info) {
        (Phase::Running, Some(i)) => format!(
            "Server: **Running** on `{}`, {}/{} players",
            i.map, i.players, i.max_players
        ),
        _ => format!("Server: **{}**", phase.label()),
    }
}

// ---------------------------------------------------------------------------
// Rendering (pure, so it can be checked against Discord's limits in tests)
// ---------------------------------------------------------------------------

/// Embed and controls for one panel screen.
struct Screen {
    /// Message embed displayed to the user.
    embed: CreateEmbed,
    /// Interactive components beneath the embed.
    rows: Vec<CreateActionRow>,
}

impl Screen {
    /// For editing the panel message. An empty component list clears the
    /// buttons of the previous screen. Privacy is not repeated here: it is set
    /// once when the message is created and cannot change afterwards.
    fn reply(self) -> CreateReply {
        CreateReply::default()
            .embed(self.embed)
            .components(self.rows)
    }

    /// For the first message, which is private to the admin who ran the command.
    fn first(self) -> CreateReply {
        self.reply().ephemeral(true)
    }
}

/// Build a button scoped to this panel.
fn button(id: &str, action: &str, label: &str, style: ButtonStyle) -> CreateButton {
    CreateButton::new(format!("{id}:{action}"))
        .label(label)
        .style(style)
}

/// Show a progress message without interactive controls.
fn busy(text: &str) -> Screen {
    Screen {
        embed: CreateEmbed::new()
            .title("Custom maps")
            .description(clip(text, 3900))
            .color(YELLOW),
        rows: Vec::new(),
    }
}

/// Render the current view, optionally removing controls when closed.
fn render(view: &View, panel: &Panel, status: &str, id: &str, closed: bool) -> Screen {
    let (embed, mut rows, footer) = match view {
        View::Detail(i) => panel.campaigns.get(*i).map_or_else(
            || list_screen(panel, status, id),
            |campaign| detail_screen(campaign, status, id),
        ),
        View::ConfirmDelete { title, files } => confirm_delete_screen(title, files, id),
        View::ConfirmRestart { players } => confirm_restart_screen(*players, id),
        View::List => list_screen(panel, status, id),
    };
    let footer = if closed {
        rows.clear();
        Some("Panel closed. Run /maps to open it again.".to_string())
    } else {
        footer
    };
    let embed = match footer {
        Some(text) => embed.footer(CreateEmbedFooter::new(clip(&text, 2000))),
        None => embed,
    };
    Screen { embed, rows }
}

/// Rendered embed, components, and optional footer.
type Parts = (CreateEmbed, Vec<CreateActionRow>, Option<String>);

/// Summarize the files and chapters in a campaign.
fn campaign_summary(c: &Campaign) -> String {
    let size: u64 = c.files.iter().map(|f| f.size).sum();
    let mut out = if let [only] = c.files.as_slice() {
        format!("`{}` ({})", only.file, human_size(only.size))
    } else {
        format!("{} files ({})", c.files.len(), human_size(size))
    };
    match c.maps.first() {
        Some((start, _)) => {
            let _ = write!(out, "\n{} chapter(s), starts on `{start}`", c.maps.len());
        }
        None => out.push_str("\nNo maps found inside."),
    }
    clip(&out, 400)
}

/// Render the paginated list of installed campaigns.
fn list_screen(p: &Panel, status: &str, id: &str) -> Parts {
    let pages = page_count(p.campaigns.len());
    let page = p.page.min(pages.saturating_sub(1));
    let shown = page_bounds(page, p.campaigns.len());

    let mut desc = String::new();
    if let Some(notice) = &p.notice {
        let _ = write!(desc, "{}\n\n", clip(notice, 1500));
    }
    desc.push_str(status);
    if p.campaigns.is_empty() {
        desc.push_str("\n\nNo custom maps installed yet. Press **Add maps** to install some.");
    } else {
        desc.push_str("\n\nPick a campaign below to see its chapters or delete it.");
    }
    if p.restart_pending {
        desc.push_str("\n\n**Restart the server to load your changes.**");
    }
    let mut embed = CreateEmbed::new()
        .title("Custom maps")
        .description(clip(&desc, 3900))
        .color(GREEN);

    let mut rows = Vec::new();
    if !shown.is_empty() {
        let mut options = Vec::new();
        for (i, c) in p
            .campaigns
            .iter()
            .enumerate()
            .take(shown.end)
            .skip(shown.start)
        {
            embed = embed.field(clip(&c.title, 100), campaign_summary(c), false);
            options.push(
                CreateSelectMenuOption::new(clip(&c.title, 100), i.to_string()).description(clip(
                    &format!(
                        "{} file(s) | {} | {} chapter(s)",
                        c.files.len(),
                        human_size(c.files.iter().map(|f| f.size).sum()),
                        c.maps.len()
                    ),
                    100,
                )),
            );
        }
        rows.push(CreateActionRow::SelectMenu(
            CreateSelectMenu::new(
                format!("{id}:pick"),
                CreateSelectMenuKind::String { options },
            )
            .placeholder("Pick a campaign for details"),
        ));
    }

    let mut buttons = Vec::new();
    if pages > 1 {
        buttons.push(button(id, "prev", "Previous", ButtonStyle::Secondary).disabled(page == 0));
        buttons.push(
            button(id, "next", "Next", ButtonStyle::Secondary)
                .disabled(page.saturating_add(1) >= pages),
        );
    }
    buttons.push(button(id, "add", "Add maps", ButtonStyle::Success));
    buttons.push(button(id, "refresh", "Refresh", ButtonStyle::Secondary));
    buttons.push(button(
        id,
        "restart",
        "Restart server",
        if p.restart_pending {
            ButtonStyle::Primary
        } else {
            ButtonStyle::Secondary
        },
    ));
    rows.push(CreateActionRow::Buttons(buttons));

    let footer = format!(
        "Page {}/{} | {} campaigns, {} VPKs, {}",
        page.saturating_add(1),
        pages,
        p.campaigns.len(),
        p.vpks,
        human_size(p.total)
    );
    (embed, rows, Some(footer))
}

/// Render a campaign's files and chapters.
fn detail_screen(c: &Campaign, status: &str, id: &str) -> Parts {
    let mut desc = String::from("**Files**\n");
    for f in c.files.iter().take(8) {
        let _ = write!(desc, "`{}` ({})", f.file, human_size(f.size));
        if let Some(t) = f.steam_title.as_deref().filter(|t| *t != c.title) {
            let _ = write!(desc, " Steam: {}", clip(t, 80));
        }
        desc.push('\n');
    }
    if c.files.len() > 8 {
        let _ = writeln!(
            desc,
            "...and {} more files",
            c.files.len().saturating_sub(8)
        );
    }
    desc.push_str("\n**Chapters**\n");
    if c.maps.is_empty() {
        desc.push_str("No maps found inside.\n");
    }
    for (n, (map, display)) in c.maps.iter().take(20).enumerate() {
        let _ = write!(desc, "{}. `{}`", n.saturating_add(1), clip(map, 80));
        if !display.is_empty() && !display.eq_ignore_ascii_case(map) {
            let _ = write!(desc, " {}", clip(display, 80));
        }
        if n == 0 {
            desc.push_str(" (start)");
        }
        desc.push('\n');
    }
    if c.maps.len() > 20 {
        let _ = writeln!(desc, "...and {} more", c.maps.len().saturating_sub(20));
    }
    let _ = write!(desc, "\n{status}");
    let embed = CreateEmbed::new()
        .title(clip(&c.title, 250))
        .description(clip(&desc, 3900))
        .color(GREEN);
    let rows = vec![CreateActionRow::Buttons(vec![
        button(id, "back", "Back", ButtonStyle::Secondary),
        button(id, "delete", "Delete", ButtonStyle::Danger),
    ])];
    let footer = "Switch map in game: !map <name> in chat, or sm_map <name> in the console.";
    (embed, rows, Some(footer.to_string()))
}

/// Render the confirmation for deleting campaign files.
fn confirm_delete_screen(title: &str, files: &[(String, u64)], id: &str) -> Parts {
    let mut desc = String::from("These files will be removed from the server:\n");
    for (file, size) in files.iter().take(15) {
        let _ = writeln!(desc, "`{file}` ({})", human_size(*size));
    }
    if files.len() > 15 {
        let _ = writeln!(desc, "...and {} more", files.len().saturating_sub(15));
    }
    desc.push_str(
        "\nYou can add the map again later. A running server keeps it loaded until it restarts.",
    );
    let embed = CreateEmbed::new()
        .title(clip(&format!("Delete {title}?"), 250))
        .description(clip(&desc, 3900))
        .color(RED);
    let rows = vec![CreateActionRow::Buttons(vec![
        button(id, "confirm", "Yes, delete", ButtonStyle::Danger),
        button(id, "cancel", "Cancel", ButtonStyle::Secondary),
    ])];
    (embed, rows, None)
}

/// Render the confirmation for restarting with connected players.
fn confirm_restart_screen(players: u8, id: &str) -> Parts {
    let embed = CreateEmbed::new()
        .title("Restart the server?")
        .description(format!(
            "{players} player(s) are connected and will be disconnected."
        ))
        .color(YELLOW);
    let rows = vec![CreateActionRow::Buttons(vec![
        button(id, "confirm_restart", "Restart anyway", ButtonStyle::Danger),
        button(id, "cancel", "Cancel", ButtonStyle::Secondary),
    ])];
    (embed, rows, None)
}

// ---------------------------------------------------------------------------
// Adding maps
// ---------------------------------------------------------------------------

/// A direct download or one or more Workshop IDs.
enum Source {
    /// A direct download, with a file name to fall back on.
    Direct {
        /// Download URL.
        url: String,
        /// Suggested file name.
        hint: String,
    },
    /// Steam Workshop items or collections.
    Workshop(Vec<String>),
}

/// Parse a user-provided download URL or Workshop reference.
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

/// Describe an installed VPK and its first chapter.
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

/// Render the result of each requested installation.
fn render_outcomes(outcomes: &[maps::Outcome]) -> String {
    let mut text = String::new();
    for o in outcomes {
        let line = match &o.result {
            Ok(maps::Done::Installed(m)) => format!("Installed {}", describe(m)),
            Ok(maps::Done::Updated(m)) => format!("Updated {}", describe(m)),
            Ok(maps::Done::Current) => format!("Already up to date: {}", o.label),
            Err(why) => format!("Skipped {}: {why}", o.label),
        };
        let _ = writeln!(text, "{line}");
    }
    text
}

/// Whether any installation added or replaced a file.
fn changed_any(outcomes: &[maps::Outcome]) -> bool {
    outcomes.iter().any(|o| {
        matches!(
            o.result,
            Ok(maps::Done::Installed(_) | maps::Done::Updated(_))
        )
    })
}

/// Do the download(s) for `source`, reporting progress text on `tx`.
async fn run_add(
    source: Source,
    fetcher: &Fetcher,
    addons: &std::path::Path,
    max: u64,
    tx: &watch::Sender<String>,
) -> Result<Vec<maps::Outcome>, String> {
    match source {
        Source::Direct { url, hint } => {
            let name = maps::sanitize(&hint);
            let installed = maps::add(addons, fetcher, &url, &hint, max, |done, total| {
                tx.send_replace(match total {
                    Some(t) if t > 0 => format!(
                        "Downloading `{name}`: {} of {} ({}%)",
                        human_size(done),
                        human_size(t),
                        u128::from(done)
                            .saturating_mul(100)
                            .checked_div(u128::from(t))
                            .unwrap_or_default()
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
                    label: name,
                    result: Err(format!("{e:#}")),
                }],
            })
        }
        Source::Workshop(ids) => {
            tx.send_replace(format!("Looking up {} Workshop item(s)...", ids.len()));
            let ids = workshop::expand(fetcher, &ids).await;
            let items = workshop::details(fetcher, &ids)
                .await
                .map_err(|e| format!("Steam Workshop lookup failed: {e:#}"))?;
            if items.is_empty() {
                return Err("Steam returned no items for that link or ID.".to_string());
            }
            let items = workshop::with_required(fetcher, items, |note| {
                tx.send_replace(note);
            })
            .await
            .map_err(|e| format!("Checking required Workshop items failed: {e:#}"))?;
            Ok(maps::add_workshop(addons, fetcher, items, max, |note| {
                tx.send_replace(note);
            })
            .await)
        }
    }
}

/// Run an install while keeping the panel's progress text fresh. Returns the
/// notice to show afterwards and whether any file changed.
async fn install(
    ctx: Context<'_>,
    reply: &poise::ReplyHandle<'_>,
    fetcher: &Fetcher,
    source: Source,
) -> (String, bool) {
    let data = ctx.data();
    let Ok(_guard) = data.maps_lock.try_lock() else {
        return (
            "Another map download or delete is running. Try again when it finishes.".into(),
            false,
        );
    };
    let (tx, rx) = watch::channel(String::from("Working..."));
    let addons = data.app_state.settings.addons_dir();
    let max = data.app_state.settings.maps_max_bytes;
    let job = run_add(source, fetcher, &addons, max, &tx);
    tokio::pin!(job);
    let mut tick = tokio::time::interval(Duration::from_secs(4));
    let result = loop {
        tokio::select! {
            r = &mut job => break r,
            _ = tick.tick() => {
                // Progress is best-effort; a failed edit must not stop the download.
                let text = rx.borrow().clone();
                let _ = reply.edit(ctx, busy(&text).reply()).await;
            }
        }
    };
    match result {
        Ok(outcomes) => {
            for o in &outcomes {
                match &o.result {
                    Ok(maps::Done::Installed(m) | maps::Done::Updated(m)) => {
                        info!("Installed {} ({})", m.file, o.label);
                    }
                    Ok(maps::Done::Current) => {}
                    Err(why) => info!("Skipped {}: {why}", o.label),
                }
            }
            (render_outcomes(&outcomes), changed_any(&outcomes))
        }
        Err(why) => (why, false),
    }
}

// ---------------------------------------------------------------------------
// The command
// ---------------------------------------------------------------------------

/// The id of the Add maps box, which is also how its submission is recognised.
fn modal_id(id: &str) -> String {
    format!("{id}:modal")
}

/// Split a button or menu id into the screen it was drawn on and its action.
/// Ids look like `<panel>:<screen>:<action>`; other panels' ids give `None`.
fn parse_click<'a>(prefix: &str, custom_id: &'a str) -> Option<(u64, &'a str)> {
    let (screen, action) = custom_id.strip_prefix(prefix)?.split_once(':')?;
    Some((screen.parse().ok()?, action))
}

/// What the admin did on the panel, passed from the listener to the loop.
enum Input {
    /// A button press or dropdown choice.
    Click {
        /// The screen it was made on. Anything but the current one is stale.
        screen: u64,
        /// Which control it was (`pick`, `refresh`, ...).
        action: String,
        /// The campaign chosen in the dropdown, if that is what this was.
        picked: Option<usize>,
        /// The click itself, needed to open the Add maps box in reply to it.
        interaction: Box<serenity::ComponentInteraction>,
    },
    /// The Add maps box was submitted, with the text typed into it.
    Submit(String),
}

/// The text in the first field of a submitted box.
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

/// Start listening for this panel's clicks and box submissions, and answer
/// each one at once (Discord shows an error if a click goes unanswered for
/// three seconds), then pass it on to the panel's loop.
///
/// The collectors are registered here, once, before the first screen is drawn.
/// Creating one per click instead leaves a gap while the previous click is
/// handled, and a click landing in it is lost.
fn listen(
    ctx: &serenity::Context,
    author: serenity::UserId,
    id: &str,
    inputs: mpsc::UnboundedSender<Input>,
) -> tokio::task::JoinHandle<()> {
    let prefix = format!("{id}:");
    let own_prefix = prefix.clone();
    let http = ctx.http.clone();
    // Only the admin who ran the command (who passed the allow-list check)
    // can drive this panel.
    let clicks = serenity::ComponentInteractionCollector::new(ctx)
        .author_id(author)
        .filter(move |i| i.data.custom_id.starts_with(&own_prefix))
        .stream();
    let submits = serenity::ModalInteractionCollector::new(ctx)
        .author_id(author)
        .custom_ids(vec![modal_id(id)])
        .stream();
    tokio::spawn(async move {
        let mut clicks = Box::pin(clicks);
        let mut submits = Box::pin(submits);
        loop {
            let input = tokio::select! {
                Some(i) = clicks.next() => {
                    let Some((screen, action)) = parse_click(&prefix, &i.data.custom_id) else {
                        continue;
                    };
                    let action = action.to_owned();
                    // The Add maps box is itself the reply to its click.
                    if action != "add" {
                        let _ = i
                            .create_response(&http, serenity::CreateInteractionResponse::Acknowledge)
                            .await;
                    }
                    let picked = match &i.data.kind {
                        serenity::ComponentInteractionDataKind::StringSelect { values } => {
                            values.first().and_then(|v| v.parse().ok())
                        }
                        _ => None,
                    };
                    Input::Click { screen, action, picked, interaction: Box::new(i) }
                }
                Some(submitted) = submits.next() => {
                    let _ = submitted
                        .create_response(&http, serenity::CreateInteractionResponse::Acknowledge)
                        .await;
                    Input::Submit(modal_text(&submitted))
                }
                else => break,
            };
            if inputs.send(input).is_err() {
                break;
            }
        }
    })
}

/// One open panel: its message, what it shows and what it has loaded.
struct Session<'a> {
    /// The command's context, used to edit the panel message.
    ctx: Context<'a>,
    /// The panel message.
    reply: poise::ReplyHandle<'a>,
    /// HTTP access to Steam, with the dpi-proxy fallback.
    fetcher: Fetcher,
    /// Where custom maps live.
    addons: PathBuf,
    /// What has been loaded from disk and Steam.
    panel: Panel,
    /// Which screen is showing.
    view: View,
    /// This panel's id, the command's interaction id.
    id: String,
    /// Counts screens. Buttons carry the number of the screen they were drawn
    /// on, so a second press of a button that already did its job is ignored
    /// instead of running again.
    screen: u64,
}

impl Session<'_> {
    /// Draw the current screen (or the read-only closed one).
    async fn draw(&self, closed: bool) -> Result<()> {
        let key = format!("{}:{}", self.id, self.screen);
        let status = status_line(&self.ctx.data().app_state);
        let screen = render(&self.view, &self.panel, &status, &key, closed);
        self.reply.edit(self.ctx, screen.reply()).await?;
        Ok(())
    }

    /// Show a progress message with no buttons. Best effort.
    async fn show(&self, text: &str) {
        let _ = self.reply.edit(self.ctx, busy(text).reply()).await;
    }

    /// Rescan the maps folder.
    async fn reload(&mut self) -> Result<()> {
        self.panel.reload(&self.fetcher, self.addons.clone()).await
    }

    /// Run the loop until the panel goes idle or runs out of time.
    async fn run(&mut self, mut inputs: mpsc::UnboundedReceiver<Input>) -> Result<()> {
        let started = Instant::now();
        let mut redraw = true;
        loop {
            if redraw {
                self.draw(false).await?;
            }
            redraw = true;
            let wait = IDLE.min(LIFETIME.saturating_sub(started.elapsed()));
            if wait.is_zero() {
                break;
            }
            let Ok(Some(input)) = timeout(wait, inputs.recv()).await else {
                break;
            };
            match input {
                Input::Submit(raw) => {
                    self.screen = self.screen.saturating_add(1);
                    self.submit(&raw).await?;
                }
                Input::Click { screen, .. } if screen != self.screen => {
                    debug!(
                        "Ignoring a press from an older screen ({screen}, now {}).",
                        self.screen
                    );
                    redraw = false;
                }
                Input::Click {
                    action,
                    interaction,
                    ..
                } if action == "add" => {
                    self.add_box(&interaction).await?;
                    redraw = false;
                }
                Input::Click { action, picked, .. } => {
                    // Move on first, so a repeat of this press is stale.
                    self.screen = self.screen.saturating_add(1);
                    debug!("Panel action `{action}` (now screen {}).", self.screen);
                    self.click(&action, picked).await?;
                }
            }
        }
        // Idle or out of time: leave a read-only snapshot instead of dead buttons.
        let _ = self.draw(true).await;
        Ok(())
    }

    /// Open the Add maps box in reply to the press of its button.
    async fn add_box(&self, press: &serenity::ComponentInteraction) -> Result<()> {
        let field = serenity::CreateInputText::new(
            serenity::InputTextStyle::Paragraph,
            "Workshop link or ID, or a direct link",
            "source",
        )
        .placeholder("https://steamcommunity.com/sharedfiles/filedetails/?id=...")
        .max_length(1000)
        .required(true);
        let modal = serenity::CreateModal::new(modal_id(&self.id), "Add maps")
            .components(vec![serenity::CreateActionRow::InputText(field)]);
        press
            .create_response(self.ctx, serenity::CreateInteractionResponse::Modal(modal))
            .await?;
        Ok(())
    }

    /// Install what was typed into the Add maps box.
    async fn submit(&mut self, raw: &str) -> Result<()> {
        self.panel.notice = None;
        match parse_source(raw) {
            Err(why) => self.panel.notice = Some(why.to_string()),
            Ok(source) => {
                let (notice, changed) = install(self.ctx, &self.reply, &self.fetcher, source).await;
                self.panel.notice = Some(notice);
                self.panel.restart_pending |= changed;
                self.show("Refreshing...").await;
                self.reload().await?;
            }
        }
        self.view = View::List;
        Ok(())
    }

    /// Carry out a button press or dropdown choice.
    async fn click(&mut self, action: &str, picked: Option<usize>) -> Result<()> {
        self.panel.notice = None;
        match action {
            "pick" => {
                if let Some(index) = picked.filter(|&i| i < self.panel.campaigns.len()) {
                    self.view = View::Detail(index);
                }
            }
            "back" | "cancel" => self.view = View::List,
            "prev" => self.panel.page = self.panel.page.saturating_sub(1),
            "next" => {
                let last = page_count(self.panel.campaigns.len()).saturating_sub(1);
                self.panel.page = self.panel.page.saturating_add(1).min(last);
            }
            "refresh" => {
                self.show("Refreshing...").await;
                self.reload().await?;
                self.view = View::List;
            }
            "delete" => {
                if let View::Detail(index) = self.view
                    && let Some(c) = self.panel.campaigns.get(index)
                {
                    self.view = View::ConfirmDelete {
                        title: c.title.clone(),
                        files: c.files.iter().map(|f| (f.file.clone(), f.size)).collect(),
                    };
                }
            }
            "confirm" => {
                if let View::ConfirmDelete { title, files } = &self.view {
                    let (notice, changed) =
                        delete_files(self.ctx, &self.addons, title, files).await;
                    self.panel.notice = Some(notice);
                    self.panel.restart_pending |= changed;
                    self.reload().await?;
                }
                self.view = View::List;
            }
            "restart" => self.view = self.restart_clicked().await,
            "confirm_restart" => {
                self.panel.notice = Some(restart(self.ctx, &self.reply).await);
                self.panel.restart_pending = false;
                self.view = View::List;
            }
            _ => {}
        }
        Ok(())
    }

    /// Choose whether restarting needs confirmation or can proceed immediately.
    async fn restart_clicked(&mut self) -> View {
        let app_state = &self.ctx.data().app_state;
        let phase = app_state.phase.borrow().clone();
        let players = app_state.info.borrow().as_ref().map_or(0, |i| i.players);
        if !phase.accepts_restart() {
            self.panel.notice = Some(format!(
                "Can't restart right now: the server is {}.",
                phase.label().to_lowercase()
            ));
            View::List
        } else if players > 0 {
            View::ConfirmRestart { players }
        } else {
            self.panel.notice = Some(restart(self.ctx, &self.reply).await);
            self.panel.restart_pending = false;
            View::List
        }
    }
}

/// Open and run an interactive custom-map management panel.
///
/// # Errors
/// Returns an error if Discord interaction or the initial map scan fails.
pub async fn open(ctx: Context<'_>, file: Option<serenity::Attachment>) -> Result<()> {
    // The first reply may take a while (VPK scan, Steam titles).
    ctx.defer_ephemeral().await?;
    let id = ctx.id().to_string();
    let reply = ctx.send(busy("Loading custom maps...").first()).await?;
    let mut session = Session {
        ctx,
        reply,
        fetcher: Fetcher::new()?,
        addons: ctx.data().app_state.settings.addons_dir(),
        panel: Panel::default(),
        view: View::List,
        id: id.clone(),
        screen: 0,
    };

    // Listen before the first screen exists, so no press can fall in a gap.
    let (inputs_tx, inputs_rx) = mpsc::unbounded_channel();
    let listener = listen(ctx.serenity_context(), ctx.author().id, &id, inputs_tx);
    let result = async {
        if let Some(file) = file {
            let source = Source::Direct {
                url: file.url.clone(),
                hint: file.filename.clone(),
            };
            let (notice, changed) = install(ctx, &session.reply, &session.fetcher, source).await;
            session.panel.notice = Some(notice);
            session.panel.restart_pending |= changed;
        }
        session.show("Loading custom maps...").await;
        session.reload().await?;
        session.run(inputs_rx).await
    }
    .await;
    listener.abort();
    result
}

/// Delete the files of one campaign; returns the notice and whether any went.
async fn delete_files(
    ctx: Context<'_>,
    addons: &std::path::Path,
    title: &str,
    files: &[(String, u64)],
) -> (String, bool) {
    let data = ctx.data();
    let Ok(_guard) = data.maps_lock.try_lock() else {
        return (
            "Another map download or delete is running. Try again when it finishes.".into(),
            false,
        );
    };
    let addons = addons.to_path_buf();
    let names: Vec<String> = files.iter().map(|(n, _)| n.clone()).collect();
    let results = tokio::task::spawn_blocking(move || {
        names
            .into_iter()
            .map(|n| {
                let r = maps::delete(&addons, &n).map_err(|e| format!("{e:#}"));
                (n, r)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let mut deleted = 0usize;
    let mut text = String::new();
    for (name, result) in &results {
        match result {
            Ok(()) => {
                deleted = deleted.saturating_add(1);
                info!("Deleted {name}");
            }
            Err(why) => {
                let _ = writeln!(text, "Could not delete `{name}`: {why}");
            }
        }
    }
    if deleted > 0 {
        text = format!("Deleted {deleted} file(s) of **{title}**.\n{text}");
    }
    (text, deleted > 0)
}

/// Restart the game server, showing progress in the panel.
async fn restart(ctx: Context<'_>, reply: &poise::ReplyHandle<'_>) -> String {
    let shared = &ctx.data().app_state;
    let _ = reply
        .edit(ctx, busy("Stopping the server...").reply())
        .await;
    match stop_for_restart(shared).await {
        Ok(true) => {
            let _ = reply
                .edit(ctx, busy("Server stopped; starting it again...").reply())
                .await;
            wait_until_back(shared).await
        }
        Ok(false) => "The server did not stop within 60s. Check the container log.".into(),
        Err(e) => format!("Could not restart: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps::CampaignFile;
    use serde_json::Value;

    fn campaign(n: usize, long: bool) -> Campaign {
        let title = if long {
            format!("Đêm Trắng {n} {}", "Dài ".repeat(120))
        } else {
            format!("Campaign {n}")
        };
        let file_name = if long {
            format!("{}.vpk", "x".repeat(90))
        } else {
            format!(
                "{}.vpk",
                3_000_000_000u64
                    .checked_add(u64::try_from(n).unwrap())
                    .unwrap()
            )
        };
        Campaign {
            title,
            files: (0..if long { 30 } else { 2 })
                .map(|k| CampaignFile {
                    file: format!("{k}_{file_name}"),
                    size: 900 * 1024 * 1024,
                    steam_title: Some("Steam title ".repeat(30)),
                })
                .collect(),
            maps: (0..if long { 60 } else { 5 })
                .map(|k| (format!("map_{k}_{}", "m".repeat(60)), "Chương ".repeat(40)))
                .collect(),
        }
    }

    fn panel(count: usize, long: bool, notice: Option<String>) -> Panel {
        Panel {
            campaigns: (0..count).map(|n| campaign(n, long)).collect(),
            vpks: count.checked_mul(2).unwrap(),
            total: 5 << 30,
            notice,
            restart_pending: true,
            ..Panel::default()
        }
    }

    fn chars(v: &Value) -> usize {
        v.as_str().map_or(0, |s| s.chars().count())
    }

    /// Discord's published limits for embeds and components.
    fn assert_within_limits(screen: &Screen, what: &str) {
        let e = serde_json::to_value(&screen.embed).unwrap();
        let mut total = chars(&e["title"])
            .checked_add(chars(&e["description"]))
            .unwrap();
        assert!(chars(&e["title"]) <= 256, "{what}: title");
        assert!(chars(&e["description"]) <= 4096, "{what}: description");
        let fields = e["fields"].as_array().cloned().unwrap_or_default();
        assert!(fields.len() <= 25, "{what}: fields");
        for f in &fields {
            assert!(chars(&f["name"]) <= 256, "{what}: field name");
            assert!(chars(&f["value"]) <= 1024, "{what}: field value");
            total = total
                .checked_add(chars(&f["name"]))
                .unwrap()
                .checked_add(chars(&f["value"]))
                .unwrap();
        }
        let footer = chars(&e["footer"]["text"]);
        assert!(footer <= 2048, "{what}: footer");
        total = total.checked_add(footer).unwrap();
        assert!(total <= 6000, "{what}: embed is {total} chars");

        let rows = serde_json::to_value(&screen.rows).unwrap();
        let rows = rows.as_array().unwrap();
        assert!(rows.len() <= 5, "{what}: rows");
        for row in rows {
            let comps = row["components"].as_array().unwrap();
            match comps[0]["type"].as_u64().unwrap() {
                2 => {
                    assert!(comps.len() <= 5, "{what}: buttons per row");
                    for b in comps {
                        assert!(chars(&b["custom_id"]) <= 100, "{what}: button id");
                        assert!(chars(&b["label"]) <= 80, "{what}: button label");
                    }
                }
                3 => {
                    assert_eq!(comps.len(), 1, "{what}: a menu fills its row");
                    let menu = &comps[0];
                    assert!(chars(&menu["custom_id"]) <= 100);
                    assert!(chars(&menu["placeholder"]) <= 150);
                    let options = menu["options"].as_array().unwrap();
                    assert!((1..=25).contains(&options.len()), "{what}: options");
                    for o in options {
                        assert!(chars(&o["label"]) <= 100, "{what}: option label");
                        assert!(chars(&o["value"]) <= 100, "{what}: option value");
                        assert!(chars(&o["description"]) <= 100, "{what}: option desc");
                    }
                }
                other => panic!("{what}: unexpected component type {other}"),
            }
        }
    }

    #[test]
    fn every_screen_fits_discords_limits() {
        let notice = Some("Skipped a thing: it broke. ".repeat(400));
        for (count, long) in [(0, false), (1, false), (7, false), (40, true)] {
            let p = panel(count, long, notice.clone());
            let status = "Server: **Running** on `c1m1_hotel`, 0/8 players";
            for page in 0..page_count(count) {
                let p = Panel {
                    page,
                    ..panel(count, long, notice.clone())
                };
                let s = render(&View::List, &p, status, "123456789012345678", false);
                assert_within_limits(&s, &format!("list {count} p{page}"));
            }
            if count > 0 {
                let s = render(&View::Detail(0), &p, status, "123456789012345678", false);
                assert_within_limits(&s, &format!("detail {count}"));
                let files = p.campaigns[0]
                    .files
                    .iter()
                    .map(|f| (f.file.clone(), f.size))
                    .collect();
                let view = View::ConfirmDelete {
                    title: p.campaigns[0].title.clone(),
                    files,
                };
                assert_within_limits(&render(&view, &p, status, "1", false), "confirm delete");
            }
            let s = render(&View::ConfirmRestart { players: 4 }, &p, status, "1", false);
            assert_within_limits(&s, "confirm restart");
            let s = render(&View::List, &p, status, "1", true);
            assert_within_limits(&s, "closed");
            assert!(s.rows.is_empty(), "a closed panel has no buttons");
        }
        assert_within_limits(&busy(&"x".repeat(9000)), "busy");
    }

    #[test]
    fn list_buttons_follow_the_page() {
        let labels = |s: &Screen| -> Vec<(String, bool)> {
            let rows = serde_json::to_value(&s.rows).unwrap();
            rows.as_array()
                .unwrap()
                .iter()
                .flat_map(|r| r["components"].as_array().unwrap().clone())
                .filter(|c| c["type"] == 2)
                .map(|c| {
                    (
                        c["label"].as_str().unwrap().to_string(),
                        c["disabled"].as_bool().unwrap_or(false),
                    )
                })
                .collect()
        };
        let one = render(&View::List, &panel(3, false, None), "s", "1", false);
        assert_eq!(
            labels(&one)
                .iter()
                .map(|l| l.0.as_str())
                .collect::<Vec<_>>(),
            ["Add maps", "Refresh", "Restart server"]
        );
        let first = render(&View::List, &panel(13, false, None), "s", "1", false);
        assert_eq!(
            labels(&first)[..2],
            [("Previous".to_string(), true), ("Next".to_string(), false)]
        );
        let last_panel = Panel {
            page: 2,
            ..panel(13, false, None)
        };
        let last = render(&View::List, &last_panel, "s", "1", false);
        assert_eq!(
            labels(&last)[..2],
            [("Previous".to_string(), false), ("Next".to_string(), true)]
        );
        // The last page holds the remainder: 13 = 6 + 6 + 1.
        let rows = serde_json::to_value(&last.rows).unwrap();
        assert_eq!(
            rows[0]["components"][0]["options"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn pages() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(6), 1);
        assert_eq!(page_count(7), 2);
        assert_eq!(page_bounds(0, 0), 0..0);
        assert_eq!(page_bounds(1, 7), 6..7);
        assert_eq!(page_bounds(9, 7), 7..7);
    }

    /// Ids carry the screen they were drawn on; other panels' ids are not ours.
    #[test]
    fn clicks_carry_their_screen_and_belong_to_one_panel() {
        assert_eq!(parse_click("42:", "42:7:pick"), Some((7, "pick")));
        assert_eq!(
            parse_click("42:", "42:0:confirm_restart"),
            Some((0, "confirm_restart"))
        );
        assert_eq!(parse_click("42:", "43:7:pick"), None);
        assert_eq!(parse_click("42:", "142:7:pick"), None);
        assert_eq!(parse_click("42:", "42:x:pick"), None);
        assert_eq!(parse_click("42:", "42:7"), None);
        assert_eq!(modal_id("42"), "42:modal");
    }

    /// Every button and menu a screen draws parses back to that screen.
    #[test]
    fn drawn_controls_parse_back_to_their_screen() {
        let status = "Server: **Running**";
        let p = panel(13, false, None);
        let files = p.campaigns[0]
            .files
            .iter()
            .map(|f| (f.file.clone(), f.size))
            .collect();
        let views = [
            View::List,
            View::Detail(0),
            View::ConfirmDelete {
                title: "t".into(),
                files,
            },
            View::ConfirmRestart { players: 2 },
        ];
        let mut seen = HashSet::new();
        for view in &views {
            let screen = render(view, &p, status, "42:9", false);
            let rows = serde_json::to_value(&screen.rows).unwrap();
            for row in rows.as_array().unwrap() {
                for c in row["components"].as_array().unwrap() {
                    let id = c["custom_id"].as_str().unwrap();
                    let (n, action) = parse_click("42:", id).expect(id);
                    assert_eq!(n, 9, "{id}");
                    seen.insert(action.to_string());
                }
            }
        }
        for action in [
            "pick",
            "prev",
            "next",
            "add",
            "refresh",
            "restart",
            "back",
            "delete",
            "confirm",
            "cancel",
            "confirm_restart",
        ] {
            assert!(seen.contains(action), "no control draws `{action}`");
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
}
