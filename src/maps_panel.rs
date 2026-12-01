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
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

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
use crate::names::{self, CampaignInfo, Catalog};
use crate::state::{AppState, Phase};
use crate::switch;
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
    /// Exactly the files behind the confirmation screen are deleted.
    ConfirmDelete {
        /// Name of the campaign being deleted.
        title: String,
        /// File names (never shown) and sizes behind the confirmation.
        files: Vec<(String, u64)>,
    },
    /// Confirm a restart while players are connected.
    ConfirmRestart {
        /// Number of connected players.
        players: u8,
    },
    /// Choose which campaign to switch to, one page of the catalog at a time.
    Play {
        /// Current zero-based page.
        page: usize,
    },
    /// Choose a chapter of one campaign to switch to.
    PlayCampaign {
        /// Index into `Catalog::campaigns`.
        campaign: usize,
        /// The screen Back returns to.
        back: Box<Self>,
    },
    /// Confirm switching the map while players are connected.
    ConfirmSwitch {
        /// Index into `Catalog::campaigns`.
        campaign: usize,
        /// Index into that campaign's chapters.
        chapter: usize,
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
    /// Every campaign the server could switch to, with readable names.
    catalog: Arc<Catalog>,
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
            "Server: **Running** on {}, {}/{} players",
            app_state.catalog().label(&i.map),
            i.players,
            i.max_players
        ),
        _ => format!("Server: **{}**", phase.label()),
    }
}

/// What the screens need to know about the running server.
#[derive(Default)]
struct Live {
    /// The server's state as one line.
    status: String,
    /// When the server process started, if it is running.
    started: Option<SystemTime>,
}

/// Gather what the screens show about the running server.
fn live(app_state: &AppState) -> Live {
    let since = *app_state
        .started_at
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Live {
        status: status_line(app_state),
        started: since.and_then(|at| SystemTime::now().checked_sub(at.elapsed())),
    }
}

/// Whether the server has loaded a campaign. An addon written after the
/// server started is not loaded until the server restarts.
fn is_loaded(campaign: &CampaignInfo, started: Option<SystemTime>) -> bool {
    match (campaign.custom, campaign.newest_file, started) {
        (true, Some(newest), Some(started)) => newest <= started,
        _ => true,
    }
}

/// The catalog entry for installed campaign number `i` of the panel's list.
fn info_for(panel: &Panel, i: usize) -> Option<&CampaignInfo> {
    panel
        .catalog
        .campaigns()
        .get(panel.catalog.stock_count().saturating_add(i))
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

/// Most options a dropdown can hold, per Discord.
const MENU_MAX: usize = 25;

/// Render the current view, optionally removing controls when closed.
fn render(view: &View, panel: &Panel, live: &Live, id: &str, closed: bool) -> Screen {
    let list = || list_screen(panel, live, id);
    let (embed, mut rows, footer) = match view {
        View::Detail(i) => panel.campaigns.get(*i).map_or_else(list, |campaign| {
            detail_screen(campaign, info_for(panel, *i), live, id)
        }),
        View::ConfirmDelete { title, files } => confirm_delete_screen(title, files, id),
        View::ConfirmRestart { players } => confirm_restart_screen(*players, id),
        View::Play { page } => play_screen(panel, *page, live, id),
        View::PlayCampaign { campaign, .. } => play_campaign_screen(panel, *campaign, live, id)
            .unwrap_or_else(|| play_screen(panel, 0, live, id)),
        View::ConfirmSwitch {
            campaign,
            chapter,
            players,
        } => confirm_switch_screen(panel, *campaign, *chapter, *players, id).unwrap_or_else(list),
        View::List => list(),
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

/// Total size of a campaign's files.
fn campaign_size(c: &Campaign) -> u64 {
    c.files.iter().map(|f| f.size).sum()
}

/// Summarize an installed campaign by its size and chapters. File names and
/// internal map names are not shown.
fn campaign_summary(c: &Campaign, info: Option<&CampaignInfo>) -> String {
    let mut out = format!(
        "{} | {} chapter(s)",
        human_size(campaign_size(c)),
        c.maps.len()
    );
    match info.and_then(|i| i.chapters.first()) {
        Some(first) => {
            let _ = write!(out, "\nStarts at {}", first.name);
        }
        None => out.push_str("\nNo maps found inside."),
    }
    clip(&out, 400)
}

/// A "Previous / Next" pair, for the screens that page.
fn paging_buttons(
    id: &str,
    prev: &str,
    next: &str,
    page: usize,
    pages: usize,
) -> Vec<CreateButton> {
    vec![
        button(id, prev, "Previous", ButtonStyle::Secondary).disabled(page == 0),
        button(id, next, "Next", ButtonStyle::Secondary).disabled(page.saturating_add(1) >= pages),
    ]
}

/// Render the paginated list of installed campaigns.
fn list_screen(p: &Panel, live: &Live, id: &str) -> Parts {
    let pages = page_count(p.campaigns.len());
    let page = p.page.min(pages.saturating_sub(1));
    let shown = page_bounds(page, p.campaigns.len());

    let mut desc = String::new();
    if let Some(notice) = &p.notice {
        let _ = write!(desc, "{}\n\n", clip(notice, 1500));
    }
    desc.push_str(&live.status);
    if p.campaigns.is_empty() {
        desc.push_str("\n\nNo custom maps installed yet. Press **Add maps** to install some, or **Switch map** to play the official campaigns.");
    } else {
        desc.push_str("\n\nPick a campaign below to see its chapters or delete it, or press **Switch map** to change the map the server is playing.");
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
            embed = embed.field(
                clip(&c.title, 100),
                campaign_summary(c, info_for(p, i)),
                false,
            );
            options.push(
                CreateSelectMenuOption::new(clip(&c.title, 100), i.to_string()).description(clip(
                    &format!(
                        "{} | {} chapter(s)",
                        human_size(campaign_size(c)),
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

    rows.push(CreateActionRow::Buttons(vec![
        button(id, "add", "Add maps", ButtonStyle::Success),
        button(id, "play", "Switch map", ButtonStyle::Secondary),
        button(id, "refresh", "Refresh", ButtonStyle::Secondary),
        button(
            id,
            "restart",
            "Restart server",
            if p.restart_pending {
                ButtonStyle::Primary
            } else {
                ButtonStyle::Secondary
            },
        ),
    ]));
    if pages > 1 {
        rows.push(CreateActionRow::Buttons(paging_buttons(
            id, "prev", "next", page, pages,
        )));
    }

    let footer = format!(
        "Page {}/{} | {} campaigns, {}",
        page.saturating_add(1),
        pages,
        p.campaigns.len(),
        human_size(p.total)
    );
    (embed, rows, Some(footer))
}

/// Render a campaign's chapters.
fn detail_screen(c: &Campaign, info: Option<&CampaignInfo>, live: &Live, id: &str) -> Parts {
    let loaded = info.is_none_or(|i| is_loaded(i, live.started));
    let mut desc = String::from("**Chapters**\n");
    let chapters = info.map_or(&[][..], |i| i.chapters.as_slice());
    if chapters.is_empty() {
        desc.push_str("No maps found inside.\n");
    }
    for (n, chapter) in chapters.iter().take(20).enumerate() {
        let _ = writeln!(desc, "{}. {}", n.saturating_add(1), clip(&chapter.name, 80));
    }
    if chapters.len() > 20 {
        let _ = writeln!(desc, "...and {} more", chapters.len().saturating_sub(20));
    }
    let _ = write!(
        desc,
        "\n{} in {} file(s)\n",
        human_size(campaign_size(c)),
        c.files.len()
    );
    if !loaded {
        desc.push_str(
            "\n**Added after the server started. Restart the server to switch to it.**\n",
        );
    }
    let _ = write!(desc, "\n{}", live.status);
    let embed = CreateEmbed::new()
        .title(clip(&c.title, 250))
        .description(clip(&desc, 3900))
        .color(GREEN);
    let rows = vec![CreateActionRow::Buttons(vec![
        button(id, "back", "Back", ButtonStyle::Secondary),
        button(id, "play", "Play", ButtonStyle::Success).disabled(!loaded || chapters.is_empty()),
        button(id, "delete", "Delete", ButtonStyle::Danger),
    ])];
    (embed, rows, None)
}

/// Render the confirmation for deleting a campaign's files.
fn confirm_delete_screen(title: &str, files: &[(String, u64)], id: &str) -> Parts {
    let size: u64 = files.iter().map(|(_, size)| *size).sum();
    let desc = format!(
        "This removes {} file(s) ({}) from the server.\n\nYou can add the map again later. A running server keeps it loaded until it restarts.",
        files.len(),
        human_size(size)
    );
    let embed = CreateEmbed::new()
        .title(clip(&format!("Delete {title}?"), 250))
        .description(desc)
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

/// Render the campaign chooser: the official campaigns and the installed ones.
fn play_screen(p: &Panel, page: usize, live: &Live, id: &str) -> Parts {
    let campaigns = p.catalog.campaigns();
    let pages = campaigns.len().div_ceil(MENU_MAX).max(1);
    let page = page.min(pages.saturating_sub(1));
    let start = page.saturating_mul(MENU_MAX).min(campaigns.len());
    let end = start.saturating_add(MENU_MAX).min(campaigns.len());

    let mut options = Vec::new();
    for (i, c) in campaigns.iter().enumerate().take(end).skip(start) {
        if c.chapters.is_empty() {
            continue;
        }
        let kind = if !c.custom {
            "Official"
        } else if is_loaded(c, live.started) {
            "Installed"
        } else {
            "Restart needed"
        };
        options.push(
            CreateSelectMenuOption::new(clip(&c.title, 100), i.to_string())
                .description(format!("{kind} | {} chapter(s)", c.chapters.len())),
        );
    }
    let mut desc = format!("{}\n\n", live.status);
    if options.is_empty() {
        desc.push_str("No maps found.");
    } else {
        desc.push_str("Pick a campaign, then a chapter.");
    }
    let embed = CreateEmbed::new()
        .title("Switch map")
        .description(desc)
        .color(GREEN);

    let mut rows = Vec::new();
    if !options.is_empty() {
        rows.push(CreateActionRow::SelectMenu(
            CreateSelectMenu::new(
                format!("{id}:playpick"),
                CreateSelectMenuKind::String { options },
            )
            .placeholder("Pick a campaign"),
        ));
    }
    let mut buttons = vec![button(id, "back", "Back", ButtonStyle::Secondary)];
    if pages > 1 {
        buttons.extend(paging_buttons(id, "playprev", "playnext", page, pages));
    }
    rows.push(CreateActionRow::Buttons(buttons));
    let footer = (pages > 1).then(|| {
        format!(
            "Page {}/{} | {} campaigns",
            page.saturating_add(1),
            pages,
            campaigns.len()
        )
    });
    (embed, rows, footer)
}

/// Render the chapter chooser for one campaign.
fn play_campaign_screen(p: &Panel, campaign: usize, live: &Live, id: &str) -> Option<Parts> {
    let c = p.catalog.campaigns().get(campaign)?;
    let loaded = is_loaded(c, live.started);
    let mut desc = String::new();
    for (n, chapter) in c.chapters.iter().take(MENU_MAX).enumerate() {
        let _ = writeln!(desc, "{}. {}", n.saturating_add(1), clip(&chapter.name, 80));
    }
    if c.chapters.len() > MENU_MAX {
        let _ = writeln!(
            desc,
            "...and {} more",
            c.chapters.len().saturating_sub(MENU_MAX)
        );
    }
    if loaded {
        desc.push_str("\nPick a chapter to switch the server to it.\n");
    } else {
        desc.push_str(
            "\n**Added after the server started. Restart the server to switch to it.**\n",
        );
    }
    let _ = write!(desc, "\n{}", live.status);
    let embed = CreateEmbed::new()
        .title(clip(&c.title, 250))
        .description(clip(&desc, 3900))
        .color(GREEN);

    let mut rows = Vec::new();
    if loaded && !c.chapters.is_empty() {
        let options = c
            .chapters
            .iter()
            .enumerate()
            .take(MENU_MAX)
            .map(|(i, chapter)| {
                CreateSelectMenuOption::new(clip(&chapter.name, 100), i.to_string())
            })
            .collect();
        rows.push(CreateActionRow::SelectMenu(
            CreateSelectMenu::new(
                format!("{id}:chapter"),
                CreateSelectMenuKind::String { options },
            )
            .placeholder("Pick a chapter"),
        ));
    }
    rows.push(CreateActionRow::Buttons(vec![button(
        id,
        "back",
        "Back",
        ButtonStyle::Secondary,
    )]));
    Some((embed, rows, None))
}

/// Render the confirmation for changing the map under connected players.
fn confirm_switch_screen(
    p: &Panel,
    campaign: usize,
    chapter: usize,
    players: u8,
    id: &str,
) -> Option<Parts> {
    let c = p.catalog.campaigns().get(campaign)?;
    let chapter = c.chapters.get(chapter)?;
    let embed = CreateEmbed::new()
        .title("Switch the map?")
        .description(clip(
            &format!(
                "{players} player(s) are connected. They will all be moved to **{}**.",
                names::join_label(&c.title, &chapter.name)
            ),
            3900,
        ))
        .color(YELLOW);
    let rows = vec![CreateActionRow::Buttons(vec![
        button(id, "switch", "Switch anyway", ButtonStyle::Danger),
        button(id, "cancel", "Cancel", ButtonStyle::Secondary),
    ])];
    Some((embed, rows, None))
}

// ---------------------------------------------------------------------------
// Adding maps
// ---------------------------------------------------------------------------

/// How many lines of the Add maps box are used; later ones are rejected.
const MAX_LINES: usize = 25;

/// What a line of the Add maps box can be: a direct download or Workshop IDs.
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

/// Parse one line: a download URL or a Workshop link or ID.
fn parse_line(line: &str) -> Result<Source, &'static str> {
    let s = line.trim();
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
        return Err("not a Steam Workshop link or ID, or an http(s) link to a .vpk or .zip");
    }
    Ok(Source::Workshop(ids))
}

/// Everything the Add maps box asked for.
#[derive(Default)]
struct Plan {
    /// Direct downloads as (URL, suggested file name), in the order given.
    direct: Vec<(String, String)>,
    /// Workshop IDs from every Workshop line, merged so that items two lines
    /// share (or require) are only fetched once.
    workshop: Vec<String>,
    /// Lines that are neither, each with the reason.
    rejected: Vec<(String, &'static str)>,
}

impl Plan {
    /// Whether nothing at all was entered.
    const fn is_empty(&self) -> bool {
        self.direct.is_empty() && self.workshop.is_empty() && self.rejected.is_empty()
    }
}

/// Split the text of the Add maps box into a plan: one link or ID per line,
/// blank lines ignored, repeats dropped, and at most [`MAX_LINES`] lines used.
fn parse_sources(raw: &str) -> Plan {
    let mut plan = Plan::default();
    let lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    for (n, line) in lines.enumerate() {
        if n >= MAX_LINES {
            plan.rejected
                .push((line.to_string(), "beyond the first 25 lines"));
            continue;
        }
        match parse_line(line) {
            Ok(Source::Direct { url, hint }) => {
                if !plan.direct.iter().any(|(known, _)| *known == url) {
                    plan.direct.push((url, hint));
                }
            }
            Ok(Source::Workshop(ids)) => {
                for id in ids {
                    if !plan.workshop.contains(&id) {
                        plan.workshop.push(id);
                    }
                }
            }
            Err(why) => plan.rejected.push((line.to_string(), why)),
        }
    }
    plan
}

/// Describe an installed campaign by its title, size and chapter count. The
/// file name falls back in only when the addon has no title at all.
fn describe(m: &maps::MapFile) -> String {
    let title = m
        .local_title()
        .map_or_else(|| m.stem().to_string(), str::to_string);
    let chapters = match &m.mission {
        Some(mission) if !mission.maps.is_empty() => mission.maps.len(),
        _ => m.maps.len(),
    };
    format!(
        "**{title}** ({}), {chapters} chapter(s)",
        human_size(m.size)
    )
}

/// Count the outcomes by kind, as one line like "2 installed, 1 skipped".
fn summary(outcomes: &[maps::Outcome]) -> String {
    let (mut installed, mut updated, mut current, mut skipped) = (0usize, 0usize, 0usize, 0usize);
    for o in outcomes {
        let counter = match &o.result {
            Ok(maps::Done::Installed(_)) => &mut installed,
            Ok(maps::Done::Updated(_)) => &mut updated,
            Ok(maps::Done::Current) => &mut current,
            Err(_) => &mut skipped,
        };
        *counter = counter.saturating_add(1);
    }
    [
        (installed, "installed"),
        (updated, "updated"),
        (current, "already up to date"),
        (skipped, "skipped"),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} {what}"))
    .collect::<Vec<_>>()
    .join(", ")
}

/// Render the result of each requested installation, with a count on top
/// when there were several.
fn render_outcomes(outcomes: &[maps::Outcome]) -> String {
    let mut text = String::new();
    if outcomes.len() > 1 {
        let _ = write!(text, "**{}**\n\n", summary(outcomes));
    }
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

/// Progress prefix like "(2/3) " when a plan has several steps.
fn step_prefix(step: usize, steps: usize) -> String {
    if steps > 1 {
        format!("({step}/{steps}) ")
    } else {
        String::new()
    }
}

/// Download one direct link, reporting progress text on `tx`.
async fn run_direct(
    (url, hint): &(String, String),
    prefix: &str,
    fetcher: &Fetcher,
    addons: &std::path::Path,
    max: u64,
    tx: &watch::Sender<String>,
) -> Vec<maps::Outcome> {
    let name = maps::sanitize(hint);
    let installed = maps::add(addons, fetcher, url, hint, max, |done, total| {
        tx.send_replace(match total {
            Some(t) if t > 0 => format!(
                "{prefix}Downloading `{name}`: {} of {} ({}%)",
                human_size(done),
                human_size(t),
                u128::from(done)
                    .saturating_mul(100)
                    .checked_div(u128::from(t))
                    .unwrap_or_default()
            ),
            _ => format!("{prefix}Downloading `{name}`: {}", human_size(done)),
        });
    })
    .await;
    match installed {
        Ok(files) => files
            .into_iter()
            .map(|m| maps::Outcome {
                label: m.file.clone(),
                result: Ok(maps::Done::Installed(m)),
            })
            .collect(),
        Err(e) => vec![maps::Outcome {
            label: format!("`{name}`"),
            result: Err(format!("{e:#}")),
        }],
    }
}

/// Look up Workshop items (collections expanded, required items added), then
/// download them. `Err` means the lookup itself failed.
async fn run_workshop(
    ids: &[String],
    prefix: &str,
    fetcher: &Fetcher,
    addons: &std::path::Path,
    max: u64,
    tx: &watch::Sender<String>,
) -> Result<Vec<maps::Outcome>, String> {
    tx.send_replace(format!(
        "{prefix}Looking up {} Workshop item(s)...",
        ids.len()
    ));
    let ids = workshop::expand(fetcher, ids).await;
    let items = workshop::details(fetcher, &ids)
        .await
        .map_err(|e| format!("Steam lookup failed: {e:#}"))?;
    if items.is_empty() {
        return Err("Steam returned no items for those links or IDs.".to_string());
    }
    let items = workshop::with_required(fetcher, items, |note| {
        tx.send_replace(format!("{prefix}{note}"));
    })
    .await
    .map_err(|e| format!("checking required items failed: {e:#}"))?;
    Ok(maps::add_workshop(addons, fetcher, items, max, |note| {
        tx.send_replace(format!("{prefix}{note}"));
    })
    .await)
}

/// Carry out a plan: the Workshop batch first, then each direct link, then
/// report the rejected lines. One failure does not stop the rest.
async fn run_plan(
    plan: Plan,
    fetcher: &Fetcher,
    addons: &std::path::Path,
    max: u64,
    tx: &watch::Sender<String>,
) -> Vec<maps::Outcome> {
    let steps = plan
        .direct
        .len()
        .saturating_add(usize::from(!plan.workshop.is_empty()));
    let mut step = 0usize;
    let mut outcomes = Vec::new();
    if !plan.workshop.is_empty() {
        step = step.saturating_add(1);
        let prefix = step_prefix(step, steps);
        match run_workshop(&plan.workshop, &prefix, fetcher, addons, max, tx).await {
            Ok(found) => outcomes.extend(found),
            Err(why) => outcomes.push(maps::Outcome {
                label: "Steam Workshop".to_string(),
                result: Err(why),
            }),
        }
    }
    for direct in &plan.direct {
        step = step.saturating_add(1);
        let prefix = step_prefix(step, steps);
        outcomes.extend(run_direct(direct, &prefix, fetcher, addons, max, tx).await);
    }
    for (line, why) in plan.rejected {
        outcomes.push(maps::Outcome {
            label: format!("`{}`", clip(&line, 60)),
            result: Err(why.to_string()),
        });
    }
    outcomes
}

/// Run an install while keeping the panel's progress text fresh. Returns the
/// notice to show afterwards and whether any file changed.
async fn install(
    ctx: Context<'_>,
    reply: &poise::ReplyHandle<'_>,
    fetcher: &Fetcher,
    plan: Plan,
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
    let job = run_plan(plan, fetcher, &addons, max, &tx);
    tokio::pin!(job);
    let mut tick = tokio::time::interval(Duration::from_secs(4));
    let outcomes = loop {
        tokio::select! {
            done = &mut job => break done,
            _ = tick.tick() => {
                // Progress is best-effort; a failed edit must not stop the download.
                let text = rx.borrow().clone();
                let _ = reply.edit(ctx, busy(&text).reply()).await;
            }
        }
    };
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
        let live = live(&self.ctx.data().app_state);
        let screen = render(&self.view, &self.panel, &live, &key, closed);
        self.reply.edit(self.ctx, screen.reply()).await?;
        Ok(())
    }

    /// Show a progress message with no buttons. Best effort.
    async fn show(&self, text: &str) {
        let _ = self.reply.edit(self.ctx, busy(text).reply()).await;
    }

    /// Rescan the maps folder.
    async fn reload(&mut self) -> Result<()> {
        self.panel
            .reload(&self.fetcher, self.addons.clone())
            .await?;
        // Share the readable names with the rest of the bot, too.
        let app_state = &self.ctx.data().app_state;
        let custom = self
            .panel
            .campaigns
            .iter()
            .map(names::custom_info)
            .collect();
        let catalog = app_state.catalog().with_custom(custom);
        self.panel.catalog = Arc::new(catalog.clone());
        app_state.set_catalog(catalog);
        Ok(())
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
            "Links or Workshop IDs, one per line",
            "source",
        )
        .placeholder("https://steamcommunity.com/sharedfiles/filedetails/?id=...\nhttps://example.org/campaign.zip")
        .max_length(4000)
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
        let plan = parse_sources(raw);
        if plan.is_empty() {
            self.panel.notice = Some(
                "Paste at least one Steam Workshop link or ID, or a direct link to a .vpk or .zip, one per line."
                    .to_string(),
            );
        } else {
            let (notice, changed) = install(self.ctx, &self.reply, &self.fetcher, plan).await;
            self.panel.notice = Some(notice);
            self.panel.restart_pending |= changed;
            self.show("Refreshing...").await;
            self.reload().await?;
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
            "back" => {
                self.view = match std::mem::replace(&mut self.view, View::List) {
                    View::PlayCampaign { back, .. } => *back,
                    _ => View::List,
                };
            }
            "cancel" => self.view = View::List,
            "play" | "playpick" | "playprev" | "playnext" | "chapter" | "switch" => {
                self.play_click(action, picked).await;
            }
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

    /// Carry out a press on the Switch map screens.
    async fn play_click(&mut self, action: &str, picked: Option<usize>) {
        match action {
            "play" => {
                let stock = self.panel.catalog.stock_count();
                let next = match &self.view {
                    View::Detail(i) => View::PlayCampaign {
                        campaign: stock.saturating_add(*i),
                        back: Box::new(View::Detail(*i)),
                    },
                    _ => View::Play { page: 0 },
                };
                self.view = next;
            }
            "playpick" => {
                if let Some(index) = picked.filter(|&i| i < self.panel.catalog.campaigns().len()) {
                    let page = if let View::Play { page } = &self.view {
                        *page
                    } else {
                        0
                    };
                    self.view = View::PlayCampaign {
                        campaign: index,
                        back: Box::new(View::Play { page }),
                    };
                }
            }
            "playprev" | "playnext" => {
                let last = self
                    .panel
                    .catalog
                    .campaigns()
                    .len()
                    .div_ceil(MENU_MAX)
                    .max(1)
                    .saturating_sub(1);
                if let View::Play { page } = &mut self.view {
                    *page = if action == "playprev" {
                        page.saturating_sub(1)
                    } else {
                        page.saturating_add(1).min(last)
                    };
                }
            }
            "chapter" => {
                let campaign = match &self.view {
                    View::PlayCampaign { campaign, .. } => Some(*campaign),
                    _ => None,
                };
                if let (Some(campaign), Some(chapter)) = (campaign, picked) {
                    let valid = self
                        .panel
                        .catalog
                        .campaigns()
                        .get(campaign)
                        .is_some_and(|c| chapter < c.chapters.len());
                    if valid {
                        let players = self
                            .ctx
                            .data()
                            .app_state
                            .info
                            .borrow()
                            .as_ref()
                            .map_or(0, |i| i.players);
                        if players > 0 {
                            self.view = View::ConfirmSwitch {
                                campaign,
                                chapter,
                                players,
                            };
                        } else {
                            self.switch_map(campaign, chapter).await;
                        }
                    }
                }
            }
            "switch" => {
                let target = match &self.view {
                    View::ConfirmSwitch {
                        campaign, chapter, ..
                    } => Some((*campaign, *chapter)),
                    _ => None,
                };
                if let Some((campaign, chapter)) = target {
                    self.switch_map(campaign, chapter).await;
                } else {
                    self.view = View::List;
                }
            }
            _ => {}
        }
    }

    /// Move the running server to a chapter and report how it went. Shows
    /// readable names only.
    async fn switch_map(&mut self, campaign: usize, chapter: usize) {
        let catalog = Arc::clone(&self.panel.catalog);
        let target = catalog
            .campaigns()
            .get(campaign)
            .and_then(|c| c.chapters.get(chapter).map(|ch| (c, ch)));
        self.view = View::List;
        let Some((c, ch)) = target else {
            self.panel.notice = Some("That map is no longer available.".to_string());
            return;
        };
        let label = names::join_label(&c.title, &ch.name);
        let app_state = &self.ctx.data().app_state;
        let phase = app_state.phase.borrow().clone();
        if phase != Phase::Running {
            self.panel.notice = Some(format!(
                "Can't switch right now: the server is {}.",
                phase.label().to_lowercase()
            ));
            return;
        }
        self.show(&format!("Switching to **{label}**...")).await;
        self.panel.notice = Some(match switch::change_map(app_state, &ch.map).await {
            Ok(()) => format!("Switched to **{label}**."),
            Err(e) => format!("Could not switch to **{label}**: {e:#}"),
        });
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
pub async fn open(ctx: Context<'_>) -> Result<()> {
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
                    modified: None,
                })
                .collect(),
            maps: (0..if long { 60 } else { 5 })
                .map(|k| (format!("map_{k}_{}", "m".repeat(60)), "Chương ".repeat(40)))
                .collect(),
        }
    }

    /// Official-looking campaigns with recognisable internal map names.
    fn stock(count: usize, long: bool) -> Vec<CampaignInfo> {
        (0..count)
            .map(|n| CampaignInfo {
                title: if long {
                    format!("Official {n} {}", "Dài ".repeat(100))
                } else {
                    format!("Official {n}")
                },
                chapters: (0..if long { 30 } else { 4 })
                    .map(|k| names::Chapter {
                        map: format!("c{n}m{k}_secretmap"),
                        name: if long {
                            "Chương ".repeat(40)
                        } else {
                            format!("{k}: Chapter")
                        },
                    })
                    .collect(),
                custom: false,
                newest_file: None,
            })
            .collect()
    }

    /// A panel with `count` installed campaigns and 13 official ones.
    fn panel(count: usize, long: bool, notice: Option<String>) -> Panel {
        let campaigns: Vec<Campaign> = (0..count).map(|n| campaign(n, long)).collect();
        let catalog = Catalog::new(stock(13, long))
            .with_custom(campaigns.iter().map(names::custom_info).collect());
        Panel {
            campaigns,
            vpks: count.checked_mul(2).unwrap(),
            total: 5 << 30,
            notice,
            restart_pending: true,
            catalog: Arc::new(catalog),
            ..Panel::default()
        }
    }

    /// A running server whose start time is unknown.
    fn running() -> Live {
        Live {
            status: "Server: **Running** on Dead Center - 1: Hotel, 0/8 players".to_string(),
            started: None,
        }
    }

    /// Every screen a panel can show, for a panel with installed campaigns.
    fn every_view(p: &Panel) -> Vec<View> {
        let files = p.campaigns[0]
            .files
            .iter()
            .map(|f| (f.file.clone(), f.size))
            .collect();
        let stock_count = p.catalog.stock_count();
        vec![
            View::List,
            View::Detail(0),
            View::ConfirmDelete {
                title: p.campaigns[0].title.clone(),
                files,
            },
            View::ConfirmRestart { players: 4 },
            View::Play { page: 0 },
            View::Play { page: 1 },
            View::PlayCampaign {
                campaign: 0,
                back: Box::new(View::Play { page: 0 }),
            },
            View::PlayCampaign {
                campaign: stock_count,
                back: Box::new(View::Detail(0)),
            },
            View::ConfirmSwitch {
                campaign: 0,
                chapter: 0,
                players: 3,
            },
        ]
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
        let live = running();
        for (count, long) in [(1, false), (7, false), (40, true)] {
            let p = panel(count, long, notice.clone());
            for page in 0..page_count(count) {
                let p = Panel {
                    page,
                    ..panel(count, long, notice.clone())
                };
                let s = render(&View::List, &p, &live, "123456789012345678", false);
                assert_within_limits(&s, &format!("list {count} p{page}"));
            }
            for (n, view) in every_view(&p).iter().enumerate() {
                let s = render(view, &p, &live, "123456789012345678", false);
                assert_within_limits(&s, &format!("view {n} with {count} campaigns"));
                let closed = render(view, &p, &live, "1", true);
                assert!(closed.rows.is_empty(), "a closed panel has no buttons");
                assert_within_limits(&closed, "closed");
            }
        }
        // No installed campaigns at all, and not even the official ones yet.
        let empty = Panel::default();
        assert_within_limits(
            &render(&View::List, &empty, &live, "1", false),
            "empty list",
        );
        assert_within_limits(
            &render(&View::Play { page: 0 }, &empty, &live, "1", false),
            "empty play",
        );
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
        let live = running();
        let actions = ["Add maps", "Switch map", "Refresh", "Restart server"];
        let one = render(&View::List, &panel(3, false, None), &live, "1", false);
        assert_eq!(
            labels(&one)
                .iter()
                .map(|l| l.0.as_str())
                .collect::<Vec<_>>(),
            actions
        );
        // With several pages the paging buttons get a row of their own.
        let first = render(&View::List, &panel(13, false, None), &live, "1", false);
        assert_eq!(
            labels(&first)[4..],
            [("Previous".to_string(), true), ("Next".to_string(), false)]
        );
        let last_panel = Panel {
            page: 2,
            ..panel(13, false, None)
        };
        let last = render(&View::List, &last_panel, &live, "1", false);
        assert_eq!(
            labels(&last)[4..],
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
        let live = running();
        let p = panel(13, false, None);
        let mut seen = HashSet::new();
        for view in &every_view(&p) {
            let screen = render(view, &p, &live, "42:9", false);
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
            "play",
            "refresh",
            "restart",
            "back",
            "delete",
            "confirm",
            "cancel",
            "confirm_restart",
            "playpick",
            "playprev",
            "playnext",
            "chapter",
            "switch",
        ] {
            assert!(seen.contains(action), "no control draws `{action}`");
        }
    }

    /// No screen shows a file name, a Workshop ID or an internal map name.
    #[test]
    fn no_screen_shows_internal_names() {
        let live = running();
        let p = panel(
            13,
            false,
            Some("Installed **Some Title** (1.0 MB), 3 chapter(s)".into()),
        );
        let mut secrets: Vec<String> = vec![".vpk".into(), "secretmap".into(), "map_0_".into()];
        secrets.extend(
            p.campaigns
                .iter()
                .flat_map(|c| c.files.iter().map(|f| f.file.clone())),
        );
        secrets.extend(
            p.campaigns
                .iter()
                .flat_map(|c| c.maps.iter().map(|(m, _)| m.clone())),
        );
        for (n, view) in every_view(&p).iter().enumerate() {
            let screen = render(view, &p, &live, "42:9", false);
            let shown = format!(
                "{}{}",
                serde_json::to_string(&screen.embed).unwrap(),
                serde_json::to_string(&screen.rows).unwrap()
            );
            for secret in &secrets {
                assert!(
                    !shown.contains(secret.as_str()),
                    "screen {n} shows `{secret}`"
                );
            }
        }
        // What an install reports does not name the file or the map either.
        let installed = maps::MapFile {
            file: "3845250632.vpk".into(),
            size: 75 << 20,
            title: Some("Jade Helm".into()),
            maps: vec!["jh6".into()],
            mission: None,
            modified: None,
        };
        assert_eq!(
            describe(&installed),
            "**Jade Helm** (75.0 MB), 1 chapter(s)"
        );
    }

    /// A campaign added after the server started cannot be switched to yet.
    #[test]
    fn maps_added_after_start_wait_for_a_restart() {
        use std::time::UNIX_EPOCH;
        let tick = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
        let mut p = panel(1, false, None);
        let mut custom = names::custom_info(&p.campaigns[0]);
        custom.newest_file = Some(tick(2000));
        p.catalog = Arc::new(p.catalog.with_custom(vec![custom.clone()]));
        let stock_count = p.catalog.stock_count();

        assert!(is_loaded(&custom, None), "unknown start: assume loaded");
        assert!(
            is_loaded(&custom, Some(tick(3000))),
            "written before the start"
        );
        assert!(
            !is_loaded(&custom, Some(tick(1000))),
            "written after the start"
        );
        assert!(
            is_loaded(&p.catalog.campaigns()[0], Some(tick(1))),
            "official maps always are"
        );

        let selects = |s: &Screen| {
            let rows = serde_json::to_value(&s.rows).unwrap();
            rows.as_array()
                .unwrap()
                .iter()
                .any(|r| r["components"][0]["type"] == 3)
        };
        let stale = Live {
            started: Some(tick(1000)),
            ..running()
        };
        let fresh = Live {
            started: Some(tick(3000)),
            ..running()
        };
        let view = View::PlayCampaign {
            campaign: stock_count,
            back: Box::new(View::List),
        };
        assert!(
            !selects(&render(&view, &p, &stale, "1", false)),
            "no chapter menu before a restart"
        );
        assert!(
            selects(&render(&view, &p, &fresh, "1", false)),
            "a chapter menu after it"
        );
        let detail = render(&View::Detail(0), &p, &stale, "1", false);
        let json = serde_json::to_string(&detail.rows).unwrap();
        assert!(
            json.contains("\"disabled\":true"),
            "the Play button is off: {json}"
        );
    }

    /// One line, one source: Workshop links and bare IDs, or a direct link.
    #[test]
    fn a_single_line_is_one_source() {
        let workshop =
            parse_sources("https://steamcommunity.com/sharedfiles/filedetails/?id=3079158071");
        assert_eq!(workshop.workshop, vec!["3079158071"]);
        assert!(workshop.direct.is_empty() && workshop.rejected.is_empty());

        let direct = parse_sources("https://cdn.example.org/maps/dbd2.zip?x=1");
        assert_eq!(
            direct.direct,
            vec![(
                "https://cdn.example.org/maps/dbd2.zip?x=1".to_string(),
                "dbd2.zip".to_string()
            )]
        );
        assert_eq!(direct.workshop.len(), 0);

        // A look-alike host is a direct link, not Workshop.
        let lookalike = parse_sources("https://steamcommunity.com.evil.example/x?id=12345678");
        assert_eq!(lookalike.direct.len(), 1);
        assert_eq!(lookalike.workshop.len(), 0);
    }

    /// Several lines mix Workshop and direct sources; blanks and repeats vanish.
    #[test]
    fn several_lines_are_several_sources() {
        let plan = parse_sources(
            "https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632\r\n\
             \r\n\
             12345678\n\
             https://x.org/a.zip\n\
             \x20  https://x.org/b.vpk  \n\
             12345678\n\
             https://x.org/a.zip\n\
             https://steamcommunity.com/workshop/filedetails/?id=3845250632\n",
        );
        // Workshop lines merge into one batch, in order, without repeats.
        assert_eq!(plan.workshop, vec!["3845250632", "12345678"]);
        let names: Vec<&str> = plan.direct.iter().map(|(_, hint)| hint.as_str()).collect();
        assert_eq!(names, ["a.zip", "b.vpk"]);
        assert_eq!(plan.rejected.len(), 0);
    }

    /// A bad line is reported by itself and does not spoil the good ones.
    #[test]
    fn a_bad_line_is_rejected_alone() {
        let plan = parse_sources("hello there\n12345678\nftp://x.org/a.zip");
        assert_eq!(plan.workshop, vec!["12345678"]);
        let bad: Vec<&str> = plan
            .rejected
            .iter()
            .map(|(line, _)| line.as_str())
            .collect();
        assert_eq!(bad, ["hello there", "ftp://x.org/a.zip"]);
        assert!(!plan.is_empty());
        assert!(parse_sources("  \n\r\n \t").is_empty());
        assert!(parse_sources("").is_empty());
    }

    /// Only the first lines count, so a giant paste cannot queue endless downloads.
    #[test]
    fn long_pastes_are_capped() {
        let lines: Vec<String> = (0..MAX_LINES + 5)
            .map(|n| format!("1000000{n:02}"))
            .collect();
        let plan = parse_sources(&lines.join("\n"));
        assert_eq!(plan.workshop.len(), MAX_LINES);
        assert_eq!(plan.rejected.len(), 5);
        assert!(
            plan.rejected
                .iter()
                .all(|(_, why)| why.contains("first 25"))
        );
    }

    /// The result of a batch starts with a count; a single result has none.
    #[test]
    fn outcomes_are_counted() {
        let skipped = |why: &str| maps::Outcome {
            label: "x".into(),
            result: Err(why.into()),
        };
        let current = || maps::Outcome {
            label: "y".into(),
            result: Ok(maps::Done::Current),
        };
        let one = render_outcomes(&[skipped("boom")]);
        assert_eq!(one, "Skipped x: boom\n");
        let many = render_outcomes(&[current(), skipped("a"), skipped("b"), current(), current()]);
        assert!(
            many.starts_with("**3 already up to date, 2 skipped**\n\n"),
            "{many}"
        );
        assert_eq!(summary(&[]), "");
        assert!(!changed_any(&[current(), skipped("a")]));
    }

    /// Several sources in one batch, against the real Steam and a local server:
    /// `cargo test live_plan -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "downloads a 63 MB Workshop item from the real Steam"]
    async fn live_plan() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // A tiny web server that answers every request with a sample VPK.
        let body = crate::vpk::tests::sample();
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = server.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut request = [0u8; 2048];
                    let _ = conn.read(&mut request).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = conn.write_all(head.as_bytes()).await;
                    let _ = conn.write_all(&body).await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("l4d2d-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = parse_sources(&format!(
            "3845250632\nhttp://127.0.0.1:{port}/local_test.vpk\nnonsense\n3845250632\n"
        ));
        let (tx, rx) = watch::channel(String::new());
        let outcomes = run_plan(plan, &Fetcher::new().unwrap(), &dir, 1 << 30, &tx).await;
        println!("last progress: {}", rx.borrow().as_str());
        println!("{}", render_outcomes(&outcomes));

        assert_eq!(
            outcomes.len(),
            3,
            "one Workshop item, one direct link, one rejected line"
        );
        assert!(
            matches!(outcomes[0].result, Ok(maps::Done::Installed(_))),
            "Workshop item"
        );
        assert!(
            matches!(outcomes[1].result, Ok(maps::Done::Installed(_))),
            "direct link"
        );
        assert!(outcomes[2].result.is_err(), "the nonsense line");
        assert!(dir.join("3845250632.vpk").is_file());
        assert!(dir.join("local_test.vpk").is_file());
        assert!(changed_any(&outcomes));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
