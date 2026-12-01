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

# Format, lint and unit-test the daemon in daemon/
just check

# Run full smoke tests (scratch volume boot, A2S query check, plugin stack verification)
just smoke
```

The container's main process is `l4d2d`, a Rust program in `daemon/`:

| File | Does |
|---|---|
| `src/bootstrap.rs` | Install/update the server files, link mods, write admins and `server.cfg` |
| `src/supervisor.rs` | Run the engine, restart it on crash or request, stop it cleanly, reap orphans |
| `src/a2s.rs` | Server-browser queries (map, players) and the visibility self-check |
| `src/bot.rs` | Discord slash commands and presence |
| `src/maps_panel.rs` | The interactive `/maps` panel: screens, button and dropdown handling, the Add modal. Screens are built by pure functions, and a test checks all of them against Discord's size limits. |
| `src/maps.rs`, `src/vpk.rs` | Custom map install/list/delete, campaign grouping, reading VPK contents (maps, addoninfo, mission files) |
| `src/workshop.rs` | Steam Workshop lookups: IDs, collections, required items, multi-part uploads |
| `src/fetch.rs` | HTTP that retries through an embedded [dpi-proxy](https://github.com/Delnegend/dpi-proxy) (a git dependency pinned by commit) when the direct request fails |

Tests that talk to real services are marked ignored, run them on purpose:
`WORKSHOP=<id> cargo test live_ -- --ignored --nocapture` in `daemon/` (Steam,
including a download into a temporary folder), and `L4D2_PORT=27015` for the
A2S query test against a running server.

To move to a newer dpi-proxy, change `rev` in `daemon/Cargo.toml` to the new
commit and run `cargo update -p dpi-proxy`.

## Contribution Workflow

1. Create a topic branch off `main`.
2. Run `just verify` before committing (`just check` alone for daemon-only changes).
3. Keep documentation aligned with build argument defaults and the environment variables `daemon/src/config.rs` reads.
