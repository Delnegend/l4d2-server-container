//! The engine behind `/change-map` and `/delete-map`: one private message the
//! admin clicks through, with a dropdown and buttons.
//!
//! The collector that catches clicks is registered once, before the first
//! screen is drawn, and answers every press the moment it arrives (Discord
//! shows an error if a press goes unanswered for three seconds). Creating a
//! collector per press instead leaves a gap while the previous press is
//! handled, and a press landing in it is lost. Each screen is numbered and its
//! buttons carry that number, so a repeated press on a screen that has already
//! done its job is ignored instead of running again.

use std::time::{Duration, Instant};

use anyhow::Result;
use futures_util::StreamExt as _;
use poise::serenity_prelude as serenity;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tracing::{debug, warn};

use super::loaded::{Live, Loaded, live, load};
use super::screen::{Screen, busy, done_screen};
use super::{change_map, delete_map};
use crate::discord::{Context, clip};
use crate::net::fetch::Fetcher;

/// A message with no clicks for this long closes.
const IDLE: Duration = Duration::from_mins(5);
/// Discord lets the original response be edited for 15 minutes.
const LIFETIME: Duration = Duration::from_mins(14);

/// Screen currently shown.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum View {
    /// `/change-map`: choose a campaign, one page of the catalog at a time.
    Play {
        /// Current zero-based page.
        page: usize,
    },
    /// `/change-map`: choose a chapter of one campaign.
    PlayCampaign {
        /// Index into `Catalog::campaigns`.
        campaign: usize,
        /// The screen Back returns to.
        back: Box<Self>,
    },
    /// `/change-map`: confirm switching the map while players are connected.
    ConfirmSwitch {
        /// Index into `Catalog::campaigns`.
        campaign: usize,
        /// Index into that campaign's chapters.
        chapter: usize,
        /// Number of connected players; `None` when it is not known.
        players: Option<u8>,
        /// The screen Cancel returns to.
        back: Box<Self>,
    },
    /// `/delete-map`: choose an installed campaign, one page at a time.
    Pick {
        /// Current zero-based page.
        page: usize,
    },
    /// `/delete-map`: confirm deleting. Exactly these files are deleted.
    ConfirmDelete {
        /// Name of the campaign being deleted.
        title: String,
        /// File names (never shown) and sizes behind the confirmation.
        files: Vec<(String, u64)>,
        /// The screen Cancel returns to.
        back: Box<Self>,
    },
}

/// How a session ended: the text shown in place of the buttons.
pub(super) struct Done {
    /// Whether it went as intended.
    pub(super) ok: bool,
    /// What happened.
    pub(super) text: String,
}

/// One press on a button or choice in a dropdown.
struct Click {
    /// The screen it was made on. Anything but the current one is stale.
    screen: u64,
    /// Which control it was.
    action: String,
    /// The item chosen in the dropdown, if that is what this was.
    picked: Option<usize>,
}

/// One open message: what it shows and what it has loaded.
pub(super) struct Session<'a> {
    /// The command's context, used to edit the message.
    pub(super) ctx: Context<'a>,
    /// The message.
    pub(super) reply: poise::ReplyHandle<'a>,
    /// HTTP access to Steam, with the dpi-proxy fallback.
    pub(super) fetcher: Fetcher,
    /// What has been loaded from disk and Steam.
    pub(super) loaded: Loaded,
    /// Which screen is showing.
    pub(super) view: View,
    /// Set when the session is over; the message then shows this instead.
    pub(super) done: Option<Done>,
    /// This message's id, the command's interaction id.
    id: String,
    /// Counts screens, see the module docs.
    screen: u64,
    /// Title of the message.
    title: &'static str,
    /// The command, so a closed message can say how to open it again.
    command: &'static str,
}

/// The outcome of a draw. Once the session is over its work is done (files
/// deleted, map switched), so a final screen that cannot be shown is only
/// logged: reporting it as a failure would be wrong.
fn finished_draw(finished: bool, drawn: Result<()>) -> Result<()> {
    match drawn {
        Err(e) if finished => {
            warn!("Could not show the final message: {e:#}");
            Ok(())
        }
        other => other,
    }
}

/// Split a button or menu id into the screen it was drawn on and its action.
/// Ids look like `<message>:<screen>:<action>`; other messages' ids give `None`.
fn parse_click<'a>(prefix: &str, custom_id: &'a str) -> Option<(u64, &'a str)> {
    let (screen, action) = custom_id.strip_prefix(prefix)?.split_once(':')?;
    Some((screen.parse().ok()?, action))
}

/// Start listening for this message's clicks, answer each at once, and pass it
/// on to the loop.
fn listen(
    ctx: &serenity::Context,
    author: serenity::UserId,
    id: &str,
    clicks: mpsc::UnboundedSender<Click>,
) -> tokio::task::JoinHandle<()> {
    let prefix = format!("{id}:");
    let own_prefix = prefix.clone();
    let http = ctx.http.clone();
    // Only the admin who ran the command (who passed the allow-list check)
    // can drive this message.
    let stream = serenity::ComponentInteractionCollector::new(ctx)
        .author_id(author)
        .filter(move |i| i.data.custom_id.starts_with(&own_prefix))
        .stream();
    tokio::spawn(async move {
        let mut stream = Box::pin(stream);
        while let Some(i) = stream.next().await {
            let Some((screen, action)) = parse_click(&prefix, &i.data.custom_id) else {
                continue;
            };
            let action = action.to_owned();
            let _ = i
                .create_response(&http, serenity::CreateInteractionResponse::Acknowledge)
                .await;
            let picked = match &i.data.kind {
                serenity::ComponentInteractionDataKind::StringSelect { values } => {
                    values.first().and_then(|v| v.parse().ok())
                }
                _ => None,
            };
            if clicks
                .send(Click {
                    screen,
                    action,
                    picked,
                })
                .is_err()
            {
                break;
            }
        }
    })
}

/// Render a view, optionally removing controls when closed.
pub(super) fn render(
    view: &View,
    loaded: &Loaded,
    live: &Live,
    id: &str,
    closed: bool,
    command: &str,
) -> Screen {
    let chooser = || change_map::play_screen(loaded, 0, live, id);
    let (embed, mut rows, footer) = match view {
        View::Play { page } => change_map::play_screen(loaded, *page, live, id),
        View::PlayCampaign { campaign, .. } => {
            change_map::play_campaign_screen(loaded, *campaign, live, id).unwrap_or_else(chooser)
        }
        View::ConfirmSwitch {
            campaign,
            chapter,
            players,
            ..
        } => change_map::confirm_switch_screen(loaded, *campaign, *chapter, *players, id)
            .unwrap_or_else(chooser),
        View::Pick { page } => delete_map::pick_screen(loaded, *page, id),
        View::ConfirmDelete { title, files, .. } => {
            delete_map::confirm_delete_screen(title, files, id)
        }
    };
    let footer = if closed {
        rows.clear();
        Some(format!("Closed. Run {command} again to open it."))
    } else {
        footer
    };
    let mut embed = embed;
    if let Some(text) = footer {
        embed = embed.footer(serenity::CreateEmbedFooter::new(clip(&text, 2000)));
    }
    Screen { embed, rows }
}

/// Open a private message for `command`, load the maps, and run it until the
/// admin finishes, or it goes idle or runs out of time.
pub(super) async fn run_session(
    ctx: Context<'_>,
    title: &'static str,
    command: &'static str,
    view: View,
) -> Result<()> {
    // The 15 minutes Discord allows for editing the reply count from the
    // command, not from when the maps finished loading.
    let started = Instant::now();
    // The first reply may take a while (VPK scan, Steam titles).
    ctx.defer_ephemeral().await?;
    let id = ctx.id().to_string();
    let reply = ctx.send(busy(title, "Loading...").first()).await?;
    let fetcher = Fetcher::new()?;
    let loaded = load(ctx, &fetcher).await?;
    let mut session = Session {
        ctx,
        reply,
        fetcher,
        loaded,
        view,
        done: None,
        id: id.clone(),
        screen: 0,
        title,
        command,
    };
    // Listen before the first screen exists, so no press can fall in a gap.
    let (clicks_tx, clicks_rx) = mpsc::unbounded_channel();
    let listener = listen(ctx.serenity_context(), ctx.author().id, &id, clicks_tx);
    let result = session.run(clicks_rx, started).await;
    listener.abort();
    result
}

impl Session<'_> {
    /// Draw the current screen, how the session ended, or the read-only closed
    /// screen.
    async fn draw(&self, closed: bool) -> Result<()> {
        let screen = self.done.as_ref().map_or_else(
            || {
                let key = format!("{}:{}", self.id, self.screen);
                let live = live(&self.ctx.data().app_state);
                render(&self.view, &self.loaded, &live, &key, closed, self.command)
            },
            |done| done_screen(self.title, &done.text, done.ok),
        );
        self.reply.edit(self.ctx, screen.reply()).await?;
        Ok(())
    }

    /// Show a progress message with no buttons. Best effort.
    pub(super) async fn show(&self, text: &str) {
        let _ = self
            .reply
            .edit(self.ctx, busy(self.title, text).reply())
            .await;
    }

    /// End the session; the message shows `text` in place of the buttons.
    pub(super) fn finish(&mut self, ok: bool, text: String) {
        self.done = Some(Done { ok, text });
    }

    /// Run the loop until the session finishes, goes idle, or runs out of time.
    /// `started` is when the command was received.
    async fn run(
        &mut self,
        mut clicks: mpsc::UnboundedReceiver<Click>,
        started: Instant,
    ) -> Result<()> {
        let mut redraw = true;
        loop {
            if redraw {
                let drawn = self.draw(false).await;
                finished_draw(self.done.is_some(), drawn)?;
            }
            redraw = true;
            if self.done.is_some() {
                return Ok(());
            }
            let wait = IDLE.min(LIFETIME.saturating_sub(started.elapsed()));
            if wait.is_zero() {
                break;
            }
            let Ok(Some(click)) = timeout(wait, clicks.recv()).await else {
                break;
            };
            if click.screen != self.screen {
                debug!(
                    "Ignoring a press from an older screen ({}, now {}).",
                    click.screen, self.screen
                );
                redraw = false;
                continue;
            }
            // Move on first, so a repeat of this press is stale.
            self.screen = self.screen.saturating_add(1);
            debug!(
                "{} action `{}` (now screen {}).",
                self.command, click.action, self.screen
            );
            self.click(&click.action, click.picked).await;
        }
        // Idle or out of time: leave a read-only snapshot instead of dead buttons.
        let _ = self.draw(true).await;
        Ok(())
    }

    /// Carry out a press: the shared Back and Cancel, or the current screen's own.
    async fn click(&mut self, action: &str, picked: Option<usize>) {
        if matches!(action, "back" | "cancel") {
            let current = std::mem::replace(&mut self.view, View::Play { page: 0 });
            self.view = match current {
                View::PlayCampaign { back, .. }
                | View::ConfirmSwitch { back, .. }
                | View::ConfirmDelete { back, .. } => *back,
                other => other,
            };
            return;
        }
        match self.view {
            View::Play { .. } | View::PlayCampaign { .. } | View::ConfirmSwitch { .. } => {
                self.change_click(action, picked).await;
            }
            View::Pick { .. } | View::ConfirmDelete { .. } => {
                self.delete_click(action, picked).await;
            }
        }
    }
}

/// Tests for what the two commands share: clicks, and every screen against Discord's limits.
#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::super::testing::{assert_within_limits, loaded, running};
    use super::*;

    /// Every screen the two commands can show.
    fn every_view(l: &Loaded) -> Vec<View> {
        let files = l.campaigns[0]
            .files
            .iter()
            .map(|f| (f.file.clone(), f.size))
            .collect();
        let stock_count = l
            .catalog
            .campaigns()
            .len()
            .saturating_sub(l.campaigns.len());
        let chooser = || Box::new(View::Play { page: 0 });
        vec![
            View::Play { page: 0 },
            View::Play { page: 1 },
            View::PlayCampaign {
                campaign: 0,
                back: chooser(),
            },
            View::PlayCampaign {
                campaign: stock_count,
                back: chooser(),
            },
            View::ConfirmSwitch {
                campaign: 0,
                chapter: 0,
                players: Some(3),
                back: chooser(),
            },
            View::Pick { page: 0 },
            View::Pick { page: 1 },
            View::ConfirmDelete {
                title: l.campaigns[0].title.clone(),
                files,
                back: Box::new(View::Pick { page: 0 }),
            },
        ]
    }

    /// Every screen fits Discord's limits, even with huge titles and many maps.
    #[test]
    fn every_screen_fits_discords_limits() {
        let live = running();
        for (count, long) in [(1, false), (7, false), (40, true)] {
            let l = loaded(count, long);
            for (n, view) in every_view(&l).iter().enumerate() {
                let s = render(view, &l, &live, "123456789012345678", false, "/x");
                assert_within_limits(&s, &format!("view {n} with {count} campaigns"));
                let closed = render(view, &l, &live, "1", true, "/x");
                assert!(closed.rows.is_empty(), "a closed screen has no buttons");
                assert_within_limits(&closed, "closed");
            }
        }
        // Nothing installed, and not even the official campaigns found yet.
        let empty = Loaded::default();
        for view in [View::Play { page: 0 }, View::Pick { page: 0 }] {
            assert_within_limits(&render(&view, &empty, &live, "1", false, "/x"), "empty");
        }
    }

    /// A final screen that cannot be drawn is not a failure of the work it reports.
    #[test]
    fn a_failed_final_draw_is_not_an_error() {
        let failed = || Err(anyhow::anyhow!("token expired"));
        assert!(finished_draw(true, failed()).is_ok());
        assert!(finished_draw(false, failed()).is_err());
        assert!(finished_draw(true, Ok(())).is_ok());
        assert!(finished_draw(false, Ok(())).is_ok());
    }

    /// Ids carry the screen they were drawn on; other messages' ids are not ours.
    #[test]
    fn clicks_carry_their_screen_and_belong_to_one_message() {
        assert_eq!(parse_click("42:", "42:7:playpick"), Some((7, "playpick")));
        assert_eq!(parse_click("42:", "42:0:confirm"), Some((0, "confirm")));
        assert_eq!(parse_click("42:", "43:7:playpick"), None);
        assert_eq!(parse_click("42:", "142:7:playpick"), None);
        assert_eq!(parse_click("42:", "42:x:playpick"), None);
        assert_eq!(parse_click("42:", "42:7"), None);
    }

    /// Every button and menu a screen draws parses back to that screen.
    #[test]
    fn drawn_controls_parse_back_to_their_screen() {
        let live = running();
        // Enough campaigns that both choosers have more than one page.
        let l = loaded(30, false);
        let mut seen = HashSet::new();
        for view in &every_view(&l) {
            let screen = render(view, &l, &live, "42:9", false, "/x");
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
            "playpick", "playprev", "playnext", "chapter", "switch", "delpick", "delprev",
            "delnext", "confirm", "cancel",
        ] {
            assert!(seen.contains(action), "no control draws `{action}`");
        }
    }
}
