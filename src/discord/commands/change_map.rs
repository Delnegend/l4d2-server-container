//! `/change-map`: switch the running server to another campaign or chapter.
//!
//! Pick a campaign from the official ones and the installed ones (25 a page),
//! then a chapter from a dropdown. If players are connected the admin is asked
//! first. See `switch.rs` for how the server is moved.

use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::Result;
use poise::serenity_prelude as serenity;
use serenity::{
    ButtonStyle, CreateActionRow, CreateEmbed, CreateSelectMenu, CreateSelectMenuKind,
    CreateSelectMenuOption,
};

use super::loaded::{Live, Loaded, is_loaded};
use super::restart;
use super::screen::{MENU_MAX, Parts, button, paged, paging_buttons};
use super::session::{Session, View, run_session};
use crate::discord::{Context, GREEN, YELLOW, clip};
use crate::maps::names;
use crate::server::switch;
use crate::state::Phase;

/// Switch the running server to another map
#[poise::command(slash_command, rename = "change-map")]
pub(super) async fn change_map(ctx: Context<'_>) -> Result<()> {
    run_session(ctx, "Switch map", "/change-map", View::Play { page: 0 }).await
}

/// The campaigns the chooser lists, with their index in the catalog: those
/// with at least one chapter. Paging counts only these, so no page is empty
/// and every one of them can be reached.
fn playable(loaded: &Loaded) -> Vec<(usize, &names::CampaignInfo)> {
    loaded
        .catalog
        .campaigns()
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.chapters.is_empty())
        .collect()
}

/// Render the campaign chooser: the official campaigns and the installed ones.
pub(super) fn play_screen(loaded: &Loaded, page: usize, live: &Live, id: &str) -> Parts {
    let campaigns = playable(loaded);
    let at = paged(page, campaigns.len());
    let mut options = Vec::new();
    for (i, c) in campaigns.iter().take(at.end).skip(at.start) {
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
    let mut desc = format!("{}\n\n", clip(&live.status, 3500));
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
    if at.pages > 1 {
        rows.push(CreateActionRow::Buttons(paging_buttons(
            id, "playprev", "playnext", at.page, at.pages,
        )));
    }
    let footer = (at.pages > 1).then(|| {
        format!(
            "Page {}/{} | {} campaigns",
            at.page.saturating_add(1),
            at.pages,
            campaigns.len()
        )
    });
    (embed, rows, footer)
}

/// A chapter's label in the dropdown. The game's own names already start with
/// their number ("1: Hotel"); the others get one, so the menu always shows the
/// order.
fn chapter_label(position: usize, name: &str) -> String {
    let digits = name.chars().take_while(char::is_ascii_digit).count();
    let numbered = digits > 0 && name.get(digits..).is_some_and(|rest| rest.starts_with(':'));
    if numbered {
        clip(name, 100)
    } else {
        clip(&format!("{}: {name}", position.saturating_add(1)), 100)
    }
}

/// Render the chapter chooser for one campaign.
pub(super) fn play_campaign_screen(
    loaded: &Loaded,
    campaign: usize,
    live: &Live,
    id: &str,
) -> Option<Parts> {
    let c = loaded.catalog.campaigns().get(campaign)?;
    let loaded = is_loaded(c, live.started);
    let mut desc = if loaded {
        String::from("Pick a chapter to switch the server to it.\n")
    } else {
        String::from("**Added after the server started. Restart the server to switch to it.**\n")
    };
    // A dropdown holds only so many options, and nothing else lists the rest.
    if loaded && c.chapters.len() > MENU_MAX {
        let _ = writeln!(
            desc,
            "\nThe menu shows the first {MENU_MAX} of {} chapters.",
            c.chapters.len()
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
                CreateSelectMenuOption::new(chapter_label(i, &chapter.name), i.to_string())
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
pub(super) fn confirm_switch_screen(
    loaded: &Loaded,
    campaign: usize,
    chapter: usize,
    players: Option<u8>,
    id: &str,
) -> Option<Parts> {
    let c = loaded.catalog.campaigns().get(campaign)?;
    let chapter = c.chapters.get(chapter)?;
    let who = players.map_or_else(
        || {
            String::from(
                "The number of players is unknown (the server is not answering queries), so some may be connected. They would all",
            )
        },
        |n| format!("{n} player(s) are connected. They will all"),
    );
    let embed = CreateEmbed::new()
        .title("Switch the map?")
        .description(clip(
            &format!(
                "{who} be moved to **{}**.",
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

impl Session<'_> {
    /// Carry out a press on one of the Switch map screens.
    pub(super) async fn change_click(&mut self, action: &str, picked: Option<usize>) {
        match action {
            "playpick" => {
                if let Some(index) = picked.filter(|&i| i < self.loaded.catalog.campaigns().len()) {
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
                let last = paged(0, playable(&self.loaded).len())
                    .pages
                    .saturating_sub(1);
                if let View::Play { page } = &mut self.view {
                    *page = if action == "playprev" {
                        page.saturating_sub(1)
                    } else {
                        page.saturating_add(1).min(last)
                    };
                }
            }
            "chapter" => self.chapter_chosen(picked).await,
            "switch" => {
                let target = match &self.view {
                    View::ConfirmSwitch {
                        campaign, chapter, ..
                    } => Some((*campaign, *chapter)),
                    _ => None,
                };
                if let Some((campaign, chapter)) = target {
                    self.switch_map(campaign, chapter).await;
                }
            }
            _ => {}
        }
    }

    /// A chapter was picked: switch at once, or ask first when players are on.
    async fn chapter_chosen(&mut self, picked: Option<usize>) {
        let campaign = match &self.view {
            View::PlayCampaign { campaign, .. } => Some(*campaign),
            _ => None,
        };
        let (Some(campaign), Some(chapter)) = (campaign, picked) else {
            return;
        };
        let valid = self
            .loaded
            .catalog
            .campaigns()
            .get(campaign)
            .is_some_and(|c| chapter < c.chapters.len());
        if !valid {
            return;
        }
        // Unknown while the server is running counts as "maybe": ask first.
        let players = self.ctx.data().app_state.players_online();
        if players == Some(0) {
            self.switch_map(campaign, chapter).await;
        } else {
            let current = std::mem::replace(&mut self.view, View::Play { page: 0 });
            self.view = View::ConfirmSwitch {
                campaign,
                chapter,
                players,
                back: Box::new(current),
            };
        }
    }

    /// Move the running server to a chapter and report how it went. Shows
    /// readable names only.
    async fn switch_map(&mut self, campaign: usize, chapter: usize) {
        let catalog = Arc::clone(&self.loaded.catalog);
        let target = catalog
            .campaigns()
            .get(campaign)
            .and_then(|c| c.chapters.get(chapter).map(|ch| (c, ch)));
        let Some((c, ch)) = target else {
            self.finish(false, "That map is no longer available.".to_string());
            return;
        };
        let label = names::join_label(&c.title, &ch.name);
        let app_state = &self.ctx.data().app_state;
        let phase = app_state.phase.borrow().clone();
        if phase == Phase::Sleeping {
            // Nobody was on it, so waking it costs no one their game.
            self.show("The server was asleep because nobody was on it. Waking it...")
                .await;
            if let Err(why) = restart::wake(app_state).await {
                self.finish(false, format!("Could not wake the server: {why}."));
                return;
            }
        } else if phase != Phase::Running {
            self.finish(
                false,
                format!(
                    "Can't switch right now: the server is {}.",
                    phase.label().to_lowercase()
                ),
            );
            return;
        }
        self.show(&format!("Switching to **{label}**...")).await;
        match switch::change_map(app_state, &ch.map).await {
            Ok(()) => self.finish(true, format!("Switched to **{label}**.")),
            Err(e) => self.finish(false, format!("Could not switch to **{label}**: {e:#}")),
        }
    }
}

/// Tests for the Switch map screens.
#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};

    use super::super::loaded::is_loaded;
    use super::super::screen::paged;
    use super::super::session::render;
    use super::super::testing::{
        assert_hides_internal_names, assert_within_limits, buttons, has_dropdown, loaded,
        option_values, running, stock,
    };
    use super::*;
    use crate::maps::names;

    /// The dropdown numbers every chapter once; the message does not list them.
    #[test]
    fn chapters_are_listed_only_in_the_dropdown() {
        assert_eq!(chapter_label(0, "1: Hotel"), "1: Hotel");
        assert_eq!(chapter_label(0, "Alpinecreek"), "1: Alpinecreek");
        assert_eq!(chapter_label(2, "Chapter 3"), "3: Chapter 3");
        assert_eq!(chapter_label(9, "10: Tenth"), "10: Tenth");
        assert_eq!(chapter_label(0, "12 Angry Men"), "1: 12 Angry Men");
        assert_eq!(chapter_label(0, &"x".repeat(300)).chars().count(), 100);

        let live = running();
        let view = View::PlayCampaign {
            campaign: 0,
            back: Box::new(View::Play { page: 0 }),
        };
        let l = loaded(1, false);
        let screen = render(&view, &l, &live, "1", false, "/change-map");
        let embed = serde_json::to_string(&screen.embed).unwrap();
        let menu = serde_json::to_string(&screen.rows).unwrap();
        for k in 0..4 {
            assert!(
                !embed.contains(&format!("{k}: Chapter")),
                "the message lists chapter {k}"
            );
        }
        assert!(
            menu.contains("\"label\":\"0: Chapter\"") && menu.contains("\"label\":\"3: Chapter\"")
        );
        // Past the dropdown's limit, the message says some chapters are not shown.
        let long = loaded(1, true);
        let over = render(&view, &long, &live, "1", false, "/change-map");
        assert!(
            serde_json::to_string(&over.embed)
                .unwrap()
                .contains("first 25 of 30 chapters")
        );
    }

    /// Campaign and chapter screens show no file name, Workshop ID or internal map name.
    #[test]
    fn switch_screens_show_no_internal_names() {
        let live = running();
        let l = loaded(13, false);
        let stock_count = l
            .catalog
            .campaigns()
            .len()
            .saturating_sub(l.campaigns.len());
        let back = || Box::new(View::Play { page: 0 });
        let views = [
            View::Play { page: 0 },
            View::Play { page: 1 },
            View::PlayCampaign {
                campaign: 0,
                back: back(),
            },
            View::PlayCampaign {
                campaign: stock_count,
                back: back(),
            },
            View::ConfirmSwitch {
                campaign: 0,
                chapter: 0,
                players: Some(3),
                back: back(),
            },
        ];
        for (n, view) in views.iter().enumerate() {
            let screen = render(view, &l, &live, "42:9", false, "/change-map");
            assert_hides_internal_names(&l, &screen, &format!("switch screen {n}"));
        }
    }

    /// A campaign added after the server started cannot be switched to yet.
    #[test]
    fn maps_added_after_start_wait_for_a_restart() {
        let tick = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
        let mut l = loaded(1, false);
        let mut custom = names::custom_info(&l.campaigns[0]);
        custom.newest_file = Some(tick(2000));
        l.catalog = Arc::new(l.catalog.with_custom(vec![custom.clone()]));
        let stock_count = l
            .catalog
            .campaigns()
            .len()
            .saturating_sub(l.campaigns.len());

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
            is_loaded(&l.catalog.campaigns()[0], Some(tick(1))),
            "official maps always are"
        );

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
            back: Box::new(View::Play { page: 0 }),
        };
        assert!(
            !has_dropdown(&render(&view, &l, &stale, "1", false, "/change-map")),
            "no chapter menu before a restart"
        );
        assert!(
            has_dropdown(&render(&view, &l, &fresh, "1", false, "/change-map")),
            "a chapter menu after it"
        );
    }

    /// However many maps a server has, every one is reachable: 25 a page, never
    /// more than the dropdown holds.
    #[test]
    fn every_campaign_is_reachable_however_many_there_are() {
        let live = running();
        // 60 installed plus the 13 official ones.
        let l = loaded(60, false);
        let total = l.catalog.campaigns().len();
        assert_eq!(total, 73);
        let pages = paged(0, total).pages;
        assert_eq!(pages, 3);
        let mut seen = HashSet::new();
        for page in 0..pages {
            let screen = render(&View::Play { page }, &l, &live, "1", false, "/change-map");
            let on_page = option_values(&screen);
            assert!(on_page.len() <= 25, "page {page} lists {}", on_page.len());
            seen.extend(on_page);
        }
        assert_eq!(seen.len(), total, "every campaign is on some page");
    }

    /// Campaigns without chapters are not paged over, so no page is empty and
    /// every playable campaign is on some page.
    #[test]
    fn campaigns_without_chapters_do_not_make_empty_pages() {
        let live = running();
        let mut campaigns = stock(80, false);
        for (n, c) in campaigns.iter_mut().enumerate() {
            if n % 2 == 1 || n >= 60 {
                c.chapters.clear();
            }
        }
        let l = Loaded {
            campaigns: Vec::new(),
            catalog: Arc::new(names::Catalog::new(campaigns)),
        };
        // 30 campaigns have chapters: two pages, not four.
        assert_eq!(playable(&l).len(), 30);
        let pages = paged(0, playable(&l).len()).pages;
        assert_eq!(pages, 2);
        let mut seen = HashSet::new();
        for page in 0..pages {
            let screen = render(&View::Play { page }, &l, &live, "1", false, "/change-map");
            assert!(has_dropdown(&screen), "page {page} has no maps");
            seen.extend(option_values(&screen));
        }
        let expected: HashSet<String> = (0..60).step_by(2).map(|n| n.to_string()).collect();
        assert_eq!(seen, expected);
        // A page past the end shows the last one, which is never empty.
        let past = render(
            &View::Play { page: 9 },
            &l,
            &live,
            "1",
            false,
            "/change-map",
        );
        assert!(has_dropdown(&past));
        // Nothing playable at all says so.
        let none = Loaded::default();
        let screen = render(
            &View::Play { page: 0 },
            &none,
            &live,
            "1",
            false,
            "/change-map",
        );
        assert!(!has_dropdown(&screen));
        assert_eq!(screen.rows.len(), 0);
    }

    /// A very long status line is cut to fit the message.
    #[test]
    fn a_huge_status_line_is_clipped() {
        let live = Live {
            status: "Server: **Running** on ".to_string() + &"Dài ".repeat(5000),
            started: None,
        };
        let l = loaded(3, false);
        let screen = render(
            &View::Play { page: 0 },
            &l,
            &live,
            "1",
            false,
            "/change-map",
        );
        assert_within_limits(&screen, "play screen with a huge status");
    }

    /// The confirmation says when the number of players is not known.
    #[test]
    fn the_confirmation_names_the_player_count_or_says_it_is_unknown() {
        let l = loaded(1, false);
        let text = |players| {
            let (embed, _, _) = confirm_switch_screen(&l, 0, 0, players, "1").unwrap();
            serde_json::to_string(&embed).unwrap()
        };
        assert!(text(Some(3)).contains("3 player(s) are connected"));
        assert!(text(None).contains("unknown"));
    }

    /// The paging buttons are only on when there is somewhere to go.
    #[test]
    fn paging_buttons_follow_the_page() {
        let live = running();
        let l = loaded(30, false);
        let page = |page| render(&View::Play { page }, &l, &live, "1", false, "/change-map");
        assert_eq!(
            buttons(&page(0)),
            [("Previous".to_string(), true), ("Next".to_string(), false)]
        );
        assert_eq!(
            buttons(&page(1)),
            [("Previous".to_string(), false), ("Next".to_string(), true)]
        );
        // One page: no paging buttons at all.
        let few = loaded(3, false);
        let screen = render(
            &View::Play { page: 0 },
            &few,
            &live,
            "1",
            false,
            "/change-map",
        );
        assert_eq!(screen.rows.len(), 1, "just the dropdown");
    }
}
