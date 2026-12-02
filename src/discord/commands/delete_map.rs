//! `/delete-map`: delete an installed custom campaign.
//!
//! Pick from the installed campaigns (25 a page), confirm, and its files go.
//! The running server keeps the map loaded until it restarts.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::{Result, bail};
use poise::serenity_prelude as serenity;
use serenity::{
    ButtonStyle, CreateActionRow, CreateEmbed, CreateSelectMenu, CreateSelectMenuKind,
    CreateSelectMenuOption,
};
use tracing::{info, warn};

use super::loaded::{Loaded, load};
use super::screen::{Parts, button, paged, paging_buttons};
use super::session::{Session, View, run_session};
use crate::discord::{Context, GREEN, RED, clip};
use crate::maps::installed::{Campaign, list};
use crate::net::download::human_size;

/// Delete an installed custom map
#[poise::command(slash_command, rename = "delete-map")]
pub(super) async fn delete_map(ctx: Context<'_>) -> Result<()> {
    run_session(ctx, "Delete map", "/delete-map", View::Pick { page: 0 }).await
}

/// Total size of a campaign's files.
fn campaign_size(c: &Campaign) -> u64 {
    c.files.iter().map(|f| f.size).sum()
}

/// Render the chooser of installed campaigns.
pub(super) fn pick_screen(loaded: &Loaded, page: usize, id: &str) -> Parts {
    let at = paged(page, loaded.campaigns.len());
    let options: Vec<CreateSelectMenuOption> = loaded
        .campaigns
        .iter()
        .enumerate()
        .take(at.end)
        .skip(at.start)
        .map(|(i, c)| {
            CreateSelectMenuOption::new(clip(&c.title, 100), i.to_string()).description(clip(
                &format!(
                    "{} | {} chapter(s)",
                    human_size(campaign_size(c)),
                    c.maps.len()
                ),
                100,
            ))
        })
        .collect();
    let desc = if options.is_empty() {
        "No custom maps are installed."
    } else {
        "Pick the campaign to delete. The running server keeps it loaded until it restarts."
    };
    let embed = CreateEmbed::new()
        .title("Delete map")
        .description(desc)
        .color(GREEN);

    let mut rows = Vec::new();
    if !options.is_empty() {
        rows.push(CreateActionRow::SelectMenu(
            CreateSelectMenu::new(
                format!("{id}:delpick"),
                CreateSelectMenuKind::String { options },
            )
            .placeholder("Pick a campaign"),
        ));
    }
    if at.pages > 1 {
        rows.push(CreateActionRow::Buttons(paging_buttons(
            id, "delprev", "delnext", at.page, at.pages,
        )));
    }
    let footer = (at.pages > 1).then(|| {
        format!(
            "Page {}/{} | {} campaigns",
            at.page.saturating_add(1),
            at.pages,
            loaded.campaigns.len()
        )
    });
    (embed, rows, footer)
}

/// Render the confirmation for deleting a campaign's files.
pub(super) fn confirm_delete_screen(title: &str, files: &[(String, u64)], id: &str) -> Parts {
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
                let r = delete(&addons, &n).map_err(|e| format!("{e:#}"));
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
                warn!("Could not delete {name}: {why}");
                let _ = writeln!(text, "Could not delete one of the files: {why}.");
            }
        }
    }
    if deleted > 0 {
        text = format!("Deleted {deleted} file(s) of **{title}**.\n{text}");
    }
    (text, deleted > 0)
}

impl Session<'_> {
    /// Carry out a press on one of the Delete map screens.
    pub(super) async fn delete_click(&mut self, action: &str, picked: Option<usize>) {
        match action {
            "delpick" => {
                if let Some(c) = picked.and_then(|i| self.loaded.campaigns.get(i)) {
                    let title = c.title.clone();
                    let files = c.files.iter().map(|f| (f.file.clone(), f.size)).collect();
                    let current = std::mem::replace(&mut self.view, View::Pick { page: 0 });
                    self.view = View::ConfirmDelete {
                        title,
                        files,
                        back: Box::new(current),
                    };
                }
            }
            "delprev" | "delnext" => {
                let last = paged(0, self.loaded.campaigns.len())
                    .pages
                    .saturating_sub(1);
                if let View::Pick { page } = &mut self.view {
                    *page = if action == "delprev" {
                        page.saturating_sub(1)
                    } else {
                        page.saturating_add(1).min(last)
                    };
                }
            }
            "confirm" => self.confirm_delete().await,
            _ => {}
        }
    }

    /// Delete the files shown on the confirmation screen and end the session.
    async fn confirm_delete(&mut self) {
        let target = match &self.view {
            View::ConfirmDelete { title, files, .. } => Some((title.clone(), files.clone())),
            _ => None,
        };
        let Some((title, files)) = target else {
            return;
        };
        let addons = self.ctx.data().app_state.settings.addons_dir();
        let (mut text, deleted) = delete_files(self.ctx, &addons, &title, &files).await;
        if deleted {
            // Keep the status line's names in step with what is installed.
            let _ = load(self.ctx, &self.fetcher).await;
            text.push_str(
                "\n\nThe running server keeps the map loaded until it restarts. Run `/restart` to unload it.",
            );
        }
        self.finish(deleted, text);
    }
}

/// Delete one custom VPK by file name.
///
/// # Errors
/// Returns an error if the map does not exist or cannot be removed.
fn delete(addons: &Path, name: &str) -> Result<()> {
    let known = list(addons)?;
    let Some(entry) = known.iter().find(|m| m.file == name) else {
        bail!("that file is no longer installed");
    };
    fs::remove_file(addons.join(&entry.file))?;
    Ok(())
}

/// Tests for the Delete map screens and the deletion itself.
#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::super::session::render;
    use super::super::testing::{
        assert_hides_internal_names, buttons, loaded, option_values, running,
    };
    use super::*;
    use crate::maps::testing::Scratch;
    use crate::maps::vpk;

    /// Screens show no file name, Workshop ID or internal map name.
    #[test]
    fn delete_screens_show_no_internal_names() {
        let live = running();
        let l = loaded(13, false);
        let files = l.campaigns[0]
            .files
            .iter()
            .map(|f| (f.file.clone(), f.size))
            .collect();
        let views = [
            View::Pick { page: 0 },
            View::Pick { page: 1 },
            View::ConfirmDelete {
                title: l.campaigns[0].title.clone(),
                files,
                back: Box::new(View::Pick { page: 0 }),
            },
        ];
        for (n, view) in views.iter().enumerate() {
            let screen = render(view, &l, &live, "42:9", false, "/delete-map");
            assert_hides_internal_names(&l, &screen, &format!("delete screen {n}"));
        }
    }

    /// However many maps are installed, every one is reachable: 25 a page,
    /// never more than the dropdown holds.
    #[test]
    fn every_campaign_is_reachable_however_many_there_are() {
        let live = running();
        let l = loaded(60, false);
        let pages = paged(0, 60).pages;
        assert_eq!(pages, 3);
        let mut seen = HashSet::new();
        for page in 0..pages {
            let screen = render(&View::Pick { page }, &l, &live, "1", false, "/delete-map");
            let on_page = option_values(&screen);
            assert!(on_page.len() <= 25, "page {page} lists {}", on_page.len());
            seen.extend(on_page);
        }
        assert_eq!(seen.len(), 60, "every campaign is on some page");
    }

    /// The paging buttons are only on when there is somewhere to go.
    #[test]
    fn paging_buttons_follow_the_page() {
        let live = running();
        let l = loaded(30, false);
        let page = |page| render(&View::Pick { page }, &l, &live, "1", false, "/delete-map");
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
            &View::Pick { page: 0 },
            &few,
            &live,
            "1",
            false,
            "/delete-map",
        );
        assert_eq!(screen.rows.len(), 1, "just the dropdown");
    }

    /// Only a real installed file can be deleted: overlay symlinks and unknown
    /// names are refused.
    #[test]
    fn only_installed_files_can_be_deleted() {
        let s = Scratch::new("delete");
        fs::write(s.addons().join("map.vpk"), vpk::tests::sample()).unwrap();
        std::os::unix::fs::symlink(s.addons().join("map.vpk"), s.addons().join("link.vpk"))
            .unwrap();
        assert!(delete(&s.addons(), "link.vpk").is_err());
        assert!(delete(&s.addons(), "missing.vpk").is_err());
        assert!(s.addons().join("link.vpk").exists());
        delete(&s.addons(), "map.vpk").unwrap();
        assert!(!s.addons().join("map.vpk").exists());
    }
}
