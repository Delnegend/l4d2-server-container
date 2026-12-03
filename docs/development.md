# Development Guide

Run `just check` while you work and `just verify` before you commit. The container's main process is `l4d2d`, a Rust program in `src/`; everything else is the image around it.

## Prerequisites

| Need | Why |
|---|---|
| Rust 1.88 or newer, with `cargo`, `rustfmt` and `clippy` | For `just check`. The code uses `if let` chains (edition 2024). The image build brings its own toolchain (Rust 1.100, set by `RUST_IMAGE`), and the publish-age settings in `.cargo/config.toml` are enforced from Cargo 1.100. |
| Podman 3+ or Docker 20.10+ | Both understand zstd-compressed layers. Podman is the default; `CONTAINER_ENGINE=docker` switches. |
| `just` | The task runner. |
| `python3` | Used by `just version` and `just sizes`. |
| `pkg-config` and the OpenSSL development files (`libssl-dev` on Debian, `openssl-devel` on Fedora) | The Discord connection uses OpenSSL, so `cargo build` needs its headers. The image build installs them itself. |

## Commands

| Command | What it does |
|---|---|
| `just` | Lists the recipes. |
| `just config` | Prints the resolved image, version, registry, engine and compression settings. |
| `just build` | Builds the image (the `server` stage, the last one) as `localhost/l4d2:<version>` (`dev` unless `L4D2_VERSION` is set). |
| `just check` | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, then `cargo test --locked`. |
| `just smoke` | Builds the image and boots it on a scratch volume (see below). |
| `just verify` | `just check` then `just smoke`: everything CI does. |
| `just up` / `just up-remote` | Run the local image / the published image with compose. |
| `just down`, `just logs`, `just shell` | Stop, follow the log of, or open a shell in the compose container. |
| `just run-in "<cmd>"` | Run one command in the running container. |
| `just sizes` | Image and layer sizes (largest first). |
| `just push` | Tags and pushes the image as zstd level 4. Podman only. |
| `just clean` / `just clean-all` | Remove local images and smoke volumes (`clean-all` also prunes the build cache, so the next build starts cold). Neither touches `./data`. |
| `just version get` / `just version set X.Y.Z` | Print or change the version (see [Versioning and releases](#versioning-and-releases)). |

`EXTRA_BUILD_ARGS` adds flags to the build, and `SOURCEMOD_BRANCH` is passed through to it, for example `SOURCEMOD_BRANCH=1.13 just build`.

### What `just smoke` checks

It uses port 27099 and a throw-away volume under `.smoke/`, boots the image twice on the same volume (the 8-player mode, then the 4-player one, as `/mode` would switch it), and fails at the first problem:

1. The container starts, and `srcds_run` appears on the volume within 300 s (the first boot includes the game download from the `vanilla-*` release; set `GITHUB_TOKEN` to avoid GitHub rate limits).
2. After 35 s, no `[SM]` line in the log says `Unable`, `Error` or `Exception`.
3. The right plugin files exist. 8 players: `left4dhooks`, `l4dmultislots`, `l4d_unreservelobby`, `l4d_CreateSurvivorBot` and `l4d2_block_no_steam_logon`. 4 players: only `left4dhooks` and `l4d2_block_no_steam_logon`, and the other three are gone, which proves the switch relinks the mods.
4. A `Self-check OK` line (the A2S visibility check) appears within 120 s.
5. The boot log has no `Unknown command` except the known `mat_bloom_scalefactor_scalar`.

## Source layout

| Path | What it holds |
|---|---|
| `src/main.rs` | Start-up and shutdown. |
| `src/config.rs` | Settings read from the environment, and the checks that refuse a bad configuration. |
| `src/state.rs` | State shared by the Discord bot and the supervisor. |
| `src/log.rs` | One `tracing` subscriber (level and module on each line; `RUST_LOG` changes the detail) and the banner for configuration errors. Log with `tracing::info!`, `warn!` and `error!`: there is no custom logging macro. |
| `src/setup/` | The start-up setup (files below). |
| `src/setup/bootstrap.rs` | Prepare the install for the engine: link mods, write admins and `server.cfg`. |
| `src/setup/vanilla.rs` | The game files: installed and newest build, download, checksums, unpacking. |
| `src/setup/server_cfg.rs` | The text of `server.cfg` (built from the settings) and the first-run `l4dmultislots.cfg`. |
| `src/server/` | The game process and talking to it (files below). |
| `src/server/supervisor.rs` | Runs the engine, restarts it on crash or request, stops it cleanly, reaps orphans. |
| `src/server/updater.rs` | The six-hourly check for a game update, and installing it when nobody is playing. |
| `src/server/a2s.rs` | Server-browser queries (map, players) and the visibility self-check. |
| `src/server/rcon.rs` | A small Source RCON client. The address comes from the kernel's TCP table, because the engine listens on only one address. |
| `src/server/switch.rs` | The `changelevel` plus wait-for-arrival logic. |
| `src/net/` | `download.rs` (file downloads) and `fetch.rs` (HTTP that retries through an embedded [dpi-proxy](https://github.com/Delnegend/dpi-proxy) when the direct request fails). |
| `src/maps/` | Map files, with no Discord in it (files below). |
| `src/maps/installed.rs` | Lists installed VPKs and groups them into campaigns. |
| `src/maps/install.rs` | Downloads and installs maps. |
| `src/maps/vpk.rs` | Reads VPK contents (maps, addoninfo, mission files). |
| `src/maps/names.rs` | Catalog of every official and installed campaign with readable names. Official names come from the game's own VPK text; see [discord.md](discord.md#commands). |
| `src/maps/workshop.rs` | Steam Workshop lookups: IDs, collections, required items, multi-part uploads. |
| `src/discord/mod.rs` | The connection, who may use the bot, error reporting, the bot's presence and command registration. |
| `src/discord/commands/mod.rs` | The list of every slash command. |
| `src/discord/commands/status.rs`, `restart.rs`, `mode.rs`, `change_map.rs`, `delete_map.rs` | One file per slash command. |
| `src/discord/commands/download_map/` | `/download-map`: `mod.rs` the form and restart, `parse.rs` the pasted lines, `run.rs` the batch with progress, `report.rs` the result text. |
| `src/discord/commands/session.rs` | The click handling behind `/change-map` and `/delete-map`. |
| `src/discord/commands/loaded.rs` | Installed maps plus readable names and the server's state. |
| `src/discord/commands/screen.rs` | Messages, buttons and paging. Screens are built by pure functions, and a test checks all of them against Discord's size limits. |
| `testing.rs` in `src/net/`, `src/maps/` and `src/discord/commands/` | Test helpers only. |

## Tests

`cargo test --locked` (part of `just check`) runs everything that needs no outside service. Tests that talk to real services are marked `#[ignore]`: run them on purpose, with `-- --ignored --nocapture`.

| Test | Command (add `-- --ignored --nocapture`) | Needs |
|---|---|---|
| `live_rcon` | `L4D2_PORT=<port> RCON_PASSWORD=<pw> [CMD=status] cargo test live_rcon` | A running server. |
| `live_switch` | `PORT=<port> RCON_PASSWORD=<pw> MAP=<map> cargo test live_switch` | A running server, and the same settings it was started with. |
| `live_server` | `L4D2_PORT=<port> cargo test live_server` | A running server (A2S query). |
| `live_stock_catalog` | `DATA_DIR=./data cargo test live_stock` | A game install (checks the campaign names). |
| `live_workshop_lookup` | `WORKSHOP=<id> cargo test live_workshop_lookup` | Network access to Steam. |
| `live_install` | `WORKSHOP=<id> cargo test live_install` | Steam; downloads into a temporary folder (`KEEP_DIR=<dir>` keeps it). |
| `live_request_through_dpi_proxy` | `cargo test live_request_through_dpi_proxy` | Steam, through the embedded dpi-proxy. |
| `live_plan` | `cargo test live_plan` | Steam; downloads a Workshop item. |

`<pw>` is the `rcon_password` line in `data/left4dead2/cfg/server.cfg`. It changes at every start, because the daemon makes up a new password each run.

## Code rules

`Cargo.toml` makes the compiler strict, and `just check` fails on any warning:

- `missing_docs` is denied: every item, private ones included, needs a doc comment.
- Clippy `pedantic` and `nursery` are denied.
- Denied in non-test code: `unwrap`, `expect`, `panic`, `todo`, `unreachable`, `unimplemented`, indexing and string slicing, unchecked arithmetic, `as` conversions and `exit`. Tests may use `unwrap`, `expect`, `panic` and indexing (`clippy.toml`).

## Updating dpi-proxy

dpi-proxy is a git dependency pinned by commit. To move to a newer one, change `rev` in `Cargo.toml` to the new commit and run `cargo update -p dpi-proxy`.

## Versioning and releases

The version is `package.version` in `Cargo.toml`, mirrored in `Cargo.lock`. There is no separate version file.

| Command | Effect |
|---|---|
| `just version get` | Prints the version. |
| `just version set X.Y.Z` | Rewrites `Cargo.toml` and `Cargo.lock` and nothing else. Refuses an unchanged or non-`X.Y.Z` version. |

Releases are cut by `.github/workflows/release.yml`, on a manual run or the Sunday 00:00 UTC schedule:

1. It works out the next version from the commit messages since the last tag.
2. It runs `just check`.
3. It runs `just version set X.Y.Z`, commits both files and tags `vX.Y.Z`.
4. It builds the image with the same number as the `SERVER_VERSION` build argument, and publishes it.

Do not edit the version by hand: the workflow refuses a version that is not ahead of the latest tag. The version is also the first line `l4d2d` logs at start: `Left 4 Dead 2 Linux Dedicated Server (l4d2d X.Y.Z)`.

## Contribution workflow

1. Create a topic branch off `main`.
2. Run `just verify` before committing (`just check` alone for daemon-only changes).
3. Keep the docs aligned with the build argument defaults and the environment variables `src/config.rs` reads.
4. If you edit the build argument tables in [architecture.md](architecture.md#build-arguments), keep each row on one line: `scripts/apply-bump.py` rewrites their Value column.
