# Development Guide

## Prerequisites

- Rust 1.85+ with `cargo`, `rustfmt` and `clippy` (for `just check`; the image build brings its own toolchain)
- Podman 3+ or Docker 20.10+ (supporting zstd compressed layers)
- `just` task runner

## Build & Test

```bash
# Build the default 8-player image locally
just build

# Build the vanilla 4-player server without mods
just build-vanilla

# Format, lint and unit-test the daemon
just check

# Run full smoke tests (scratch volume boot, A2S query check, plugin stack verification)
just smoke
```

The container's main process is `l4d2d`, a Rust program in `src/`:

| File | Does |
|---|---|
| `src/bootstrap.rs` | Install/update the server files, link mods, write admins and `server.cfg` |
| `src/supervisor.rs` | Run the engine, restart it on crash or request, stop it cleanly, reap orphans |
| `src/log.rs` | Logging setup: one `tracing` subscriber (level and module on each line, `RUST_LOG` to change the detail) and the banner for configuration errors. Log with `tracing::info!`, `warn!` and `error!`; there is no custom logging macro. |
| `src/a2s.rs` | Server-browser queries (map, players) and the visibility self-check |
| `src/bot.rs` | The Discord connection: who may use the bot, error reporting, the bot's presence, and command registration |
| `src/commands/` | One file or folder per slash command: `status.rs`, `restart.rs`, `add/` (`/add-map`: `mod.rs` the form and restart, `parse.rs` the pasted lines, `run.rs` the batch with progress, `files.rs` downloading and installing, `report.rs` the result text), `set.rs` and `delete.rs`. Shared: `mod.rs` (the command list), `session.rs` (the click handling behind `/set-map` and `/delete-map`), `installed.rs` (listing installed VPKs and grouping them into campaigns), `loaded.rs` (that plus readable names and the server's state), `screen.rs` (messages, buttons, paging). Screens are built by pure functions, and a test checks all of them against Discord's size limits |
| `src/names.rs` | The map catalog: every official and installed campaign with readable names, and the lookup from internal map name to label. Official names come from the game's own VPK text; see [discord.md](discord.md#commands). |
| `src/switch.rs`, `src/rcon.rs` | Switching the running server's map: a small Source RCON client (the address comes from the kernel's TCP table, because the engine only listens on one address) and the `changelevel` + wait-for-arrival logic |
| `src/vpk.rs` | Reading VPK contents (maps, addoninfo, mission files) |
| `src/workshop.rs` | Steam Workshop lookups: IDs, collections, required items, multi-part uploads |
| `src/fetch.rs` | HTTP that retries through an embedded [dpi-proxy](https://github.com/Delnegend/dpi-proxy) (a git dependency pinned by commit) when the direct request fails |

Tests that talk to real services are marked ignored, run them on purpose:
`L4D2_PORT=<port> RCON_PASSWORD=<pw> [CMD=status] cargo test live_rcon -- --ignored --nocapture`
and `PORT=<port> RCON_PASSWORD=<pw> MAP=<map> cargo test live_switch -- --ignored --nocapture`
(a running server), `DATA_DIR=./data cargo test live_stock -- --ignored --nocapture`
(the game's campaign names),
`WORKSHOP=<id> cargo test live_ -- --ignored --nocapture` (Steam,
including a download into a temporary folder), and `L4D2_PORT=27015` for the
A2S query test against a running server.

To move to a newer dpi-proxy, change `rev` in `Cargo.toml` to the new
commit and run `cargo update -p dpi-proxy`.

## Versioning and releases

The version is `package.version` in `Cargo.toml`, mirrored in `Cargo.lock`; there
is no separate version file. `just version get` prints it. Releases are cut by
the release workflow, which works out the next version from the commit messages,
runs `just version set X.Y.Z` (it rewrites both files and nothing else), commits
them, tags `vX.Y.Z` and builds the image with the same number as the
`SERVER_VERSION` build argument. Do not edit the version by hand: the workflow
refuses a version that is not ahead of the latest tag.

The same number is what `l4d2d` prints when it starts (`l4d2d 1.6.4`).

## Contribution Workflow

1. Create a topic branch off `main`.
2. Run `just verify` before committing (`just check` alone for daemon-only changes).
3. Keep documentation aligned with build argument defaults and the environment variables `src/config.rs` reads.
