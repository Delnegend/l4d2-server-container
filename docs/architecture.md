# Architecture

The image is small: Debian, the 32-bit libraries the game needs, the `l4d2d` daemon and the mod files. The ~10 GB game is **not** in it: `l4d2d` downloads the game into the `/data` volume on first start. For settings see [configuration.md](configuration.md); for the 4-survivor cap see [eight-players.md](eight-players.md).

| Question | Answer |
|---|---|
| What is published? | The `server` stage: the 8-player server, which is `base` plus the mod overlay plus `l4d2d`. |
| Where are the game files? | In `/data`, the volume. Downloaded once, updated at start when a newer release exists. |
| What runs as PID 1? | `l4d2d`, a Rust program built from `src/` (see [Runtime](#runtime)). |

## The build graph

Four stages, so that a change in one place rebuilds as little as possible.

```mermaid
graph TD
    base["base<br/>Debian + 32-bit runtime libs"] --> server["server<br/>THE PUBLISHED IMAGE<br/>base + mod overlay + l4d2d<br/>8-player server"]
    mods["mods<br/>mod overlay staging<br/>MetaMod, SourceMod, l4dtoolz"] --> server
    daemon["daemon<br/>compiles l4d2d (Rust)"] --> server
```

| Stage | Published? | What it does |
|---|---|---|
| `base` | no | Installs the 32-bit runtime libraries and creates the `steam` user (UID 1000). No curl, zstd or python3: `l4d2d` downloads, checks and unpacks files itself. |
| `daemon` | no | Compiles `l4d2d` from `src/` with cargo caches mounted. Only the binary is copied out. |
| `mods` | no | Stages the mod overlay at `/opt/l4d2-overlay` (contents below). |
| `server` | **yes** | Starts `FROM base`, copies in the overlay from `mods` first and the `l4d2d` binary from `daemon` last, then sets `l4d2d` as the entrypoint. It is the last stage, so a plain build produces it. |

What the `mods` stage puts in the overlay:

- MetaMod:Source and SourceMod (1.12 branch). `nextmap.smx` is moved to `plugins/disabled/`, and MetaMod's `linux64/` folder is removed (the engine is 32-bit, so that module only causes a harmless `Unable to load plugin "addons/metamod/bin/linux64/server"` message).
- l4dtoolz, which lifts the player cap.
- Five plugins: `left4dhooks`, `l4dmultislots`, `l4d_unreservelobby`, `l4d_CreateSurvivorBot` and `l4d2_block_no_steam_logon` (the No-Steam-logon bypass).

Cache behaviour:

- A change in `src/` rebuilds `daemon` and replaces only the last, small layer of `server` (the binary). `base` and `mods` stay cached.
- The overlay is copied before the binary on purpose: it changes rarely, the daemon often.
- `server.cfg` is written by `l4d2d` (`src/setup/server_cfg.rs`), so changing the config means changing Rust and rebuilding the daemon.
- A change in `assets/` (only `left4dhooks.zip`) rebuilds `mods` and `server`.
- `.dockerignore` is an allow-list (`Cargo.toml`, `Cargo.lock`, `src/`, `assets/`), so other files never enter the build context.

## The mod overlay

The overlay mirrors the `left4dead2/` layout under `/opt/l4d2-overlay`. At every start, `l4d2d` links the overlay into the volume's `addons/` folder: MetaMod, SourceMod, Left 4 DHooks and the No-Steam-logon plugin always, plus `l4dtoolz` and the survivor plugins in the 8-player mode only. `/mode` changes the mode and the supervisor relinks before the next start.

The linking works file by file (real folders, symlinked files), so your own files can sit beside the mod files. Files in `cfg/` are handled differently:

| File | Rule |
|---|---|
| `cfg/sourcemod/l4dmultislots.cfg` | Written by `l4d2d` from text built into the binary, only if missing, so your edits survive. Not part of the overlay. |
| `cfg/server_custom.cfg` | Created empty (with comments) if missing, never overwritten. |
| `cfg/server.cfg` | Written entirely by `l4d2d` at every start, with `server_custom.cfg` appended last. See [configuration.md](configuration.md#config-file-precedence). |

## Where the game files come from

The game is packaged on GitHub, then downloaded by `l4d2d` on the owner's machine.

1. The `Upstream Vanilla Release` workflow (`.github/workflows/vanilla.yml`) runs daily at 03:00 UTC. `scripts/check-vanilla.py` compares Steam's public build ID with the existing `vanilla-*` releases.
2. If there is a new build, `scripts/package-vanilla.sh` downloads both depots with DepotDownloader (Steam's depot download tool), compresses them with zstd level 3 and publishes a `vanilla-<version>` release. Assets over 2 GiB are split into parts, and `sha256sums.txt` is added.
3. At every start, `l4d2d` asks GitHub for the newest `vanilla-*` release of `Delnegend/l4d2-server-container`. If the volume already holds that version it does nothing.
4. Otherwise it downloads the parts into `/data/.download`, checks the SHA-256 sums and unpacks into `/data`.
5. If GitHub cannot be reached and an install exists, it keeps the installed version. With no install it stops with an error.

Two marker files protect the volume:

| File in `/data` | Meaning |
|---|---|
| `.installing` | Exists only while unpacking. If it is still there at the next start, the install is treated as broken and redone. |
| `.vanilla_version` | The installed release tag, such as `vanilla-2.2.4.3`. |
| `.mode` | The player mode chosen with `/mode` (`8players` or `4players`). Missing means 4 players. |

The packaging script downloads two Steam depots, launcher first because it is small, so a stale pin fails in seconds:

| Depot | Files | What it is |
|---|---|---|
| `222863` | 674 | The launcher: `srcds_run`, `srcds_linux`. |
| `222861` | 116 977 | The game: `left4dead2/`, `bin/`, `platform/`. |

## Build arguments

Defaults live as `ARG` lines in the `Dockerfile`; override one with `--build-arg NAME=value`. The Value column of the rows in these two tables is rewritten by `scripts/apply-bump.py`, so keep each row on one line with the value in backticks.

Used by the build:

| Argument | Default | Effect |
|---|---|---|
| `DEBIAN_IMAGE` | `debian:trixie-slim` | Base distribution. |
| `RUST_IMAGE` | `docker.io/library/rust:1.100-slim-trixie` | Compiler image for the `daemon` stage. Same Debian release as `DEBIAN_IMAGE`, so the binary links against the same glibc. |
| `SERVER_VERSION` | `dev` | Stamped as the `org.opencontainers.image.version` label. |
| `SOURCEMOD_BRANCH` | `1.12` | AlliedModders release branch for **both** MetaMod:Source and SourceMod. |
| `L4DTOOLZ_VERSION` / `L4DTOOLZ_BUILD` | `2.5.1` / `2155` | Which l4dtoolz release goes into the overlay. |
| `LEFT4DHOOKS_SHA256` | `1536aac3…` | Checksum for the vendored `assets/left4dhooks.zip`. The build fails if it does not match. |
| `L4D_PLUGINS_REF` | `b5bb423d…` | Commit of [fbef0102/L4D1_2-Plugins](https://github.com/fbef0102/L4D1_2-Plugins) the plugin sources are fetched from, so a rebuild gets the same bytes. |
| `L4D_PLUGINS_REPO` | `https://raw.githubusercontent.com/fbef0102/L4D1_2-Plugins` | Where those sources are fetched from. |
| `BLOCK_LOGON_RELEASE` / `BLOCK_LOGON_ASSET` | `release-…` / `modified…` | Which [blueblur0730/modified-plugins](https://github.com/blueblur0730/modified-plugins) release the No-Steam-logon bypass comes from, and which SourceMod 1.12 zip is unpacked. |

Notes:

- `SOURCEMOD_BRANCH=1.12` is sourcemod.net's **stable** channel (dev is 1.13, 1.11 is legacy). The 5+/8-player plugins are compiled against it; see [eight-players.md](eight-players.md).
- Five pins are rewritten by the update workflow: `L4DTOOLZ_VERSION`, `L4DTOOLZ_BUILD`, `L4D_PLUGINS_REF`, `BLOCK_LOGON_RELEASE` and `BLOCK_LOGON_ASSET`. See [maintenance.md](maintenance.md#automated-update-checks).

## Compression

The published image is pushed with **zstd level 4**, because registry blobs are what consumers download. `just push` passes `--compression-format zstd --compression-level 4` to `podman push`.

- Only the push is affected. Layers in podman's local store keep their own format, so `podman images` shows a size that is not the transfer size.
- Pulling needs a runtime that understands zstd layers: containerd 1.7+, Docker 20.10+ or podman 3+.
- To fall back to gzip, set `L4D2_COMPRESSION=gzip just push` (and `compression=gzip` in the publish workflow).

## The install and the volume

`/data` is the volume and the working directory. It holds the whole game install plus your own files, about 10 GB in total:

```text
/data/
├── srcds_run                  game launcher (from the vanilla release)
├── bin/                       engine libraries (from the vanilla release)
├── left4dead2/
│   ├── cfg/                   server.cfg (regenerated), server_custom.cfg (yours)
│   ├── addons/                your addons + symlinks into /opt/l4d2-overlay
│   ├── maps/                  maps
│   └── scripts/               custom campaign definitions
├── console.log                the server log
├── .vanilla_version           installed release tag
├── .mode                      player mode from /mode (8players or 4players)
└── .installing, .download/    only during an install or update
```

### One engine quirk worth knowing

The engine resolves `exec` (as in `exec somefile.cfg`) against the **install root**: the folder holding `srcds_run`. The `server.cfg` that `l4d2d` writes does not use `exec`, and `l4d2d` appends `server_custom.cfg` to `server.cfg` instead, so nothing relies on it. See [configuration.md](configuration.md#config-file-precedence).

## Runtime

`l4d2d` (source in `src/`) is the container's main process (PID 1). It runs as the unprivileged `steam` user (UID 1000), which owns `/data`.

| Job | What happens |
|---|---|
| Setup, once per container start | Checks the environment, installs or updates the server files (see above), creates the `cfg`, `addons`, `maps` and `scripts` folders, links `bin/steamclient.so` into `~/.steam/sdk32`, links the mod overlay, writes the first-run `l4dmultislots.cfg`, the admins and `server.cfg`. |
| Supervision | Starts `srcds_run -norestart` (which runs `srcds_linux`) in its own process group, with a pipe on its console. Restarts it 10 s after a crash; after 5 crashes within 10 minutes it exits so the container restart policy takes over. Also reaps orphaned processes, which PID 1 must do. |
| Game updates | Every six hours (a fixed schedule) it asks GitHub for a newer game build, downloads it while the game runs, and unpacks it only when the server is asleep or empty, holding a lock the supervisor waits on so the engine never starts on half-replaced files. |
| Status and control | Asks the server over A2S (the server-browser protocol) for map and player count every 15 s. At start it retries a visibility self-check for up to 120 s (12 tries, 10 s apart). After `IDLE_STOP_MINUTES` without players it stops the game and waits (phase `Sleeping`) until a `/restart` wakes it. Runs the optional Discord bot; see [discord.md](discord.md). |

Start order: read settings, start the Discord bot (if `DISCORD_TOKEN` is set), run setup, read the map names, then supervise the engine.

How it stops, on SIGTERM (`podman stop`, `compose down`):

1. Types `quit` on the server console.
2. After 5 s, sends SIGTERM to the process group.
3. After another 5 s, sends SIGKILL.

A second stop signal exits `l4d2d` at once. `compose.yml` sets `stop_grace_period: 20s` so the runtime does not cut the sequence short.

The `data` volume must be writable by UID 1000. The reference `compose.yml` uses `userns_mode: keep-id` with `user: "1000:1000"`.
