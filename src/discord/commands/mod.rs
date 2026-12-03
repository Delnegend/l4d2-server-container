//! The slash commands, one file or folder each:
//!
//! | Command | Where |
//! |---|---|
//! | `/status` | `status.rs` |
//! | `/restart` | `restart.rs` |
//! | `/mode` | `mode.rs` |
//! | `/download-map` | `download_map/` (form, parsing, running, installing files, result text) |
//! | `/change-map` | `change_map.rs` |
//! | `/delete-map` | `delete_map.rs` |
//!
//! `/change-map` and `/delete-map` are one message the admin clicks
//! through; `session.rs` is the engine they share and pages campaigns 25 at a
//! time, the most a Discord dropdown holds. Shared by the map commands:
//! `loaded.rs` (the installed maps plus the readable names and the server's
//! state) and `screen.rs` (messages, buttons, paging). What is installed and
//! how to install it live in `maps/`.
//! This file is the list of every command.
//!
//! Map screens show readable names only: file names, Workshop IDs and internal
//! map names stay out of sight (see `maps/names.rs`).

mod change_map;
mod delete_map;
mod download_map;
mod loaded;
mod mode;
mod restart;
mod screen;
mod session;
mod status;
#[cfg(test)]
mod testing;

use crate::discord::{Data, Error};

/// Every slash command, in the order Discord lists them.
pub(super) fn all() -> Vec<poise::Command<Data, Error>> {
    vec![
        status::status(),
        restart::restart(),
        mode::mode(),
        download_map::download_map(),
        change_map::change_map(),
        delete_map::delete_map(),
    ]
}

/// Tests for the command list.
#[cfg(test)]
mod tests {
    use anyhow::{Result, anyhow};

    use super::*;

    #[test]
    /// Every command has a description Discord accepts, and `/download-map` says it restarts.
    fn commands_are_described() -> Result<()> {
        for command in all() {
            let text = command
                .description
                .as_deref()
                .ok_or_else(|| anyhow!("{} has no description", command.name))?;
            anyhow::ensure!(
                (1..=100).contains(&text.chars().count()),
                "{}: description must be 1 to 100 characters: {text}",
                command.name
            );
            if command.name == "download-map" {
                anyhow::ensure!(
                    text.to_lowercase().contains("restart"),
                    "download-map should mention the restart: {text}"
                );
            }
        }
        Ok(())
    }
}
