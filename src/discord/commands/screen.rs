//! The pieces the map screens are built from: the message (`Screen`), buttons,
//! progress and result screens, and paging for dropdowns.

use poise::CreateReply;
use poise::serenity_prelude as serenity;
use serenity::{ButtonStyle, CreateActionRow, CreateButton, CreateEmbed};

use crate::discord::{GREEN, YELLOW, clip};

/// Most options a dropdown can hold, per Discord.
pub(super) const MENU_MAX: usize = 25;

/// Embed and controls for one screen.
pub(super) struct Screen {
    /// Message embed displayed to the user.
    pub(super) embed: CreateEmbed,
    /// Interactive components beneath the embed.
    pub(super) rows: Vec<CreateActionRow>,
}

impl Screen {
    /// For editing the message. An empty component list clears the buttons of
    /// the previous screen. Privacy is not repeated here: it is set once when
    /// the message is created and cannot change afterwards.
    pub(super) fn reply(self) -> CreateReply {
        CreateReply::default()
            .embed(self.embed)
            .components(self.rows)
    }

    /// For editing a message through its interaction (a reply to a button
    /// press or a form submission, not a message the bot sent itself).
    pub(super) fn into_edit(self) -> serenity::EditInteractionResponse {
        self.reply()
            .to_slash_initial_response_edit(serenity::EditInteractionResponse::new())
    }

    /// For the first message, which is private to the admin who ran the command.
    pub(super) fn first(self) -> CreateReply {
        self.reply().ephemeral(true)
    }
}

/// Rendered embed, components, and optional footer.
pub(super) type Parts = (CreateEmbed, Vec<CreateActionRow>, Option<String>);

/// Build a button scoped to one message.
pub(super) fn button(id: &str, action: &str, label: &str, style: ButtonStyle) -> CreateButton {
    CreateButton::new(format!("{id}:{action}"))
        .label(label)
        .style(style)
}

/// Show a progress message without interactive controls.
pub(super) fn busy(title: &str, text: &str) -> Screen {
    Screen {
        embed: CreateEmbed::new()
            .title(title)
            .description(clip(text, 3900))
            .color(YELLOW),
        rows: Vec::new(),
    }
}

/// Show how a command ended, without interactive controls.
pub(super) fn done_screen(title: &str, text: &str, ok: bool) -> Screen {
    Screen {
        embed: CreateEmbed::new()
            .title(title)
            .description(clip(text, 3900))
            .color(if ok { GREEN } else { YELLOW }),
        rows: Vec::new(),
    }
}

/// One page of a list that a dropdown shows [`MENU_MAX`] at a time.
pub(super) struct Section {
    /// Zero-based page, clamped to the list.
    pub(super) page: usize,
    /// How many pages the list has.
    pub(super) pages: usize,
    /// First item on the page.
    pub(super) start: usize,
    /// One past the last item on the page.
    pub(super) end: usize,
}

/// Work out which part of a list of `total` items is on `page`.
pub(super) fn paged(page: usize, total: usize) -> Section {
    let pages = total.div_ceil(MENU_MAX).max(1);
    let page = page.min(pages.saturating_sub(1));
    let start = page.saturating_mul(MENU_MAX).min(total);
    let end = start.saturating_add(MENU_MAX).min(total);
    Section {
        page,
        pages,
        start,
        end,
    }
}

/// A "Previous / Next" pair, for the screens that page.
pub(super) fn paging_buttons(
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

/// Tests for the message builders.
#[cfg(test)]
mod tests {
    use super::*;

    /// An edit carries the embed, and clears the previous screen's buttons.
    #[test]
    fn an_edit_replaces_the_embed_and_clears_the_buttons() {
        let edit = serde_json::to_value(busy("Title", "Working...").into_edit()).unwrap();
        assert_eq!(edit["embeds"][0]["title"], "Title");
        assert_eq!(edit["components"], serde_json::json!([]));
    }
}
