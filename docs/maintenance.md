# Maintenance

Most upkeep is automatic. This page says what runs by itself, what you do by
hand, and how to check an update before players use it.

| Thing | Updated by | You do |
|---|---|---|
| Game files | The **Upstream Vanilla Release** workflow publishes each new Valve build; the daemon installs it by itself when nobody is playing | Nothing |
| Pins in the `Dockerfile` (l4dtoolz, 5+ plugins, No-Steam-logon bypass) | The **Upstream updates** workflow opens a pull request daily and merges it after CI | Nothing |
| MetaMod and SourceMod | Resolved to the newest build at each image build | Nothing |
| `left4dhooks` | Nobody (no upstream feed) | Replace the file by hand |
| Image version and tags | The **Release** workflow, from commit messages | Nothing, or press the button |

## Updating the game

The game is not in the image, and you cannot hold it back to an old build.
The daemon updates the game by itself; restarting the container works too.

1. On every start, and then every six hours (00:00, 06:00, 12:00 and 18:00
   UTC), `l4d2d` (the container's own program) asks GitHub for the newest
   `vanilla-*` release of `Delnegend/l4d2-server-container`.
2. It compares that tag with the one recorded in `data/.vanilla_version`. If
   they match, it does nothing.
3. If they differ, it downloads the parts, checks them against
   `sha256sums.txt`, and unpacks them into `data/`.

To update right now, restart the container:

```bash
podman compose restart
```

Limits to know:

- A scheduled check downloads a newer build while the game keeps running, but
  unpacks it only when the server is asleep or running with nobody on. With
  players on (or an unknown count), the files wait and the next check tries
  again. The game is stopped for the unpacking and starts again by itself.
- A download that fails its checksum is thrown away and fetched again at the
  next check. If unpacking itself fails, the files are half replaced: the
  daemon exits, and the container's restart policy starts it again, which
  detects that and installs the game again.
- `/status` shows the installed build and, while one is waiting, the newer one.
  The bot says nothing else about updates.
- Discord `/restart` restarts only the game server. It does not look for an
  update.
- There is no way to pin the game version: the newest `vanilla-*` release is
  always installed.
- With GitHub unreachable and game files already in `data/`, the server starts
  on what it has. With nothing installed, it refuses to start. See
  [troubleshooting.md](troubleshooting.md#the-server-will-not-start).
- How the releases are made: [Vanilla server releases](#vanilla-server-releases).

## Automated update checks

`.github/workflows/updates.yml` runs daily at 02:00 UTC (and when `Dockerfile`
changes on `main`). `scripts/resolve-upstream.py` compares these pins with
upstream:

| Pin | Upstream signal |
|---|---|
| `L4DTOOLZ_VERSION` / `L4DTOOLZ_BUILD` | newest stable [lakwsh/l4dtoolz](https://github.com/lakwsh/l4dtoolz) release shipping a `l4dtoolz-<version>-<build>.zip` |
| `L4D_PLUGINS_REF` | head commit of [fbef0102/L4D1_2-Plugins](https://github.com/fbef0102/L4D1_2-Plugins) |
| `BLOCK_LOGON_RELEASE` / `BLOCK_LOGON_ASSET` | newest [modified-plugins](https://github.com/blueblur0730/modified-plugins) release shipping a `modified-plugins-sm-1.12-<date>.zip` |

If any pin is stale:

1. The workflow opens **one** pull request. `scripts/apply-bump.py` rewrites the
   `ARG` defaults and the matching rows in
   [architecture.md](architecture.md#build-arguments).
2. The pull request merges only after the whole CI run passes, including
   `Check (just verify)`, and only if its head still matches the tested commit.
   GitHub may hold bot runs for maintainer approval.
3. Every run, stale or not, edits one issue named `Upstream pin state` in place,
   so it reads as a status board.

What `Check (just verify)` proves: it boots the built image, waits for the A2S
self-check, requires the right plugin files for each player mode (it boots the 8-player and then the 4-player mode), and fails on any `Unknown command`
the new build introduced. The three survivor-stack plugins are compiled from the
pinned sources during the image build; a missing source or a compiler failure
stops the build.

Good to know:

- An open bump that can no longer merge (something landed on `main` and edited
  the same lines) is closed as superseded and replaced by a fresh one.
- Branches no open pull request uses are cleaned up in the same pass.
- Run it by hand from **Actions → Upstream updates → Run workflow**.
- Merging a bump does **not** publish an image. Releasing is a separate run; see
  [When it runs](#when-it-runs).

## Updating MetaMod and SourceMod

Both resolve to the **newest build on the branch** at image build time, so there
is nothing to bump. The status issue shows the current builds.

| `SOURCEMOD_BRANCH` | Channel | Notes |
|---|---|---|
| `1.12` (default) | stable | What the 5+/8-player plugins are compiled against. |
| `1.13` | dev | `SOURCEMOD_BRANCH=1.13 just build` |
| `1.11` | legacy | Unsupported: less functional with the 5+ plugins ([eight-players.md](eight-players.md)). |

## Updating the 5+ plugins

Three of the four come from [fbef0102/L4D1_2-Plugins](https://github.com/fbef0102/L4D1_2-Plugins),
pinned to a commit (`L4D_PLUGINS_REF`). The daily check opens a pull request
when the head moves. By hand:

```bash
podman build --build-arg L4D_PLUGINS_REF=<sha> -t localhost/l4d2:dev .
```

Edit the `ARG L4D_PLUGINS_REF` line **and** its row in
[architecture.md](architecture.md#build-arguments) to keep them in sync.

The fourth, `left4dhooks`, is a forum attachment, so it is vendored at
`assets/left4dhooks.zip` and checked against `LEFT4DHOOKS_SHA256`. No workflow
can watch it. To replace it: drop the new archive in, then update the checksum.
The build enforces the checksum.

## Updating l4dtoolz

Two arguments, because the release asset name carries both:

```bash
podman build \
  --build-arg L4DTOOLZ_VERSION=<version> --build-arg L4DTOOLZ_BUILD=<build> \
  -t localhost/l4d2:dev .
```

- Both must match a real asset named `l4dtoolz-<version>-<build>.zip`.
- A release that ships only the rolling `l4dtoolz-<version>-main.zip` cannot be
  pinned, and the update workflow skips it.
- The current pin is `ARG L4DTOOLZ_VERSION` in the Dockerfile.

## Updating the No-Steam-logon bypass

This plugin is always loaded; there is no setting for it. It is pinned by
release tag and asset name, because the asset name carries the date:

```bash
podman build \
  --build-arg BLOCK_LOGON_RELEASE=<tag> --build-arg BLOCK_LOGON_ASSET=<file> \
  -t localhost/l4d2:dev .
```

The asset must be the `sm-1.12` one: a plugin compiled against 1.13 will not
load on the SourceMod 1.12 the image builds.

## Releases and tags

`.github/workflows/release.yml` ships the image, and **nobody types a version
number**. [`ietf-tools/semver-action`](https://github.com/ietf-tools/semver-action)
derives it from the Conventional Commit prefixes since the last tag:

| Commit prefix | Version moves |
|---|---|
| `feat:` | minor: `1.0.3` → `1.1.0` |
| `fix:`, `refactor:`, `perf:`, `test:`, `build:` | patch: `1.0.3` → `1.0.4` |
| anything breaking (`BREAKING CHANGE:`) | major: `1.0.3` → `2.0.0` |
| `docs:`, `ci:`, `chore:` | **nothing** |

`build:` counts as a patch because this repository uses it for changes that
ship inside the image: the Dockerfile, the mod stack, the overlay.

The current version lives in `Cargo.toml` (`package.version`, mirrored in
`Cargo.lock`); `just version get` prints it. The release run passes it to the
image build as `SERVER_VERSION`.

### When it runs

The workflow runs every Sunday at 00:00 UTC, or by hand from **Actions →
Release / Build Artifacts → Run workflow**. Both use the same optional `ref`
input ([dispatch modes](https://github.com/Delnegend/actions/blob/main/README.md)):

| `ref` | Result |
|---|---|
| empty | Ships a new release, if the commits earned a version bump |
| a commit SHA | Test-builds it, publishes nothing |
| a version tag | Rebuilds that tag and publishes its release |

The `dry-run` option prints each step (gate, bump, tag, build, publish) without
doing any of it.

Two separate decisions are involved:

| | Decided by | You can override? |
|---|---|---|
| **What version** | the commit messages | No: nothing in the workflow accepts a number |
| **Whether to ship** | the Sunday cron, or you pressing the button | Yes: dispatch with a SHA for a test build, or a tag to republish a ref |

If a run publishes nothing, the commits since the last tag did not earn a bump.
A week of only `docs:`, `ci:` or `chore:` commits ships no image, and the run
ends green on purpose. To change that, fix the commit message (for example
`git commit --amend` to `fix:` instead of `chore:`), not the number.

The `prepare` job creates and pushes the tag *before* the build starts. If the
build then fails, a tag exists with no release. Repair it by re-running with
`ref` set to that tag: it rebuilds and publishes without changing the version.

### The tags themselves

| Tag | Points at |
|---|---|
| `<version>` | the `server` image, for example `:1.0.3` |
| `latest` | the newest release |

That is the whole list: no rolling `1.0` or `1` tags, and no other tags.

The **game build is not part of the tag**. The image holds no game files; each
start installs the newest vanilla release (see [Updating the game](#updating-the-game)).
So `:latest` and `:1.0.3` can run different game builds, and two servers on the
same tag can differ if they started on different days.

To push a locally built image with the same compression (Podman only):

```bash
L4D2_VERSION=1.0.3 just push
```

## Vanilla server releases

These releases are where every server gets its game files.
`.github/workflows/vanilla.yml` (**Upstream Vanilla Release**) checks for an
official Left 4 Dead 2 server update daily at 03:00 UTC, and on demand from
**Actions → Upstream Vanilla Release → Run workflow** (the `force` option
re-packages even if the build already exists).

| Step | What happens |
|---|---|
| 1. Check | `scripts/check-vanilla.py` asks `api.steamcmd.net` for the latest public build ID and the manifests of the launcher (222863) and game (222861) depots. If a `vanilla-*` release already covers that build, the run ends here. |
| 2. Package | `scripts/package-vanilla.sh` downloads both depots with `DepotDownloader`, reads `PatchVersion` from `left4dead2/steam.inf`, and compresses the files with `zstd` level 3. |
| 3. Split | GitHub allows about 2 GiB per release file. The archive is cut into 1900 MiB parts, `l4d2-server-vanilla-<version>.tar.zst.part*`, next to `sha256sums.txt`. |
| 4. Publish | Creates the release `vanilla-<version>` with `--latest=false`, so it never collides with the image's `v1.x.y` releases. |

If a release with that tag exists for a different build, the new one is tagged
`vanilla-<version>-<build id>`. The release notes record the build ID and both
manifest ids. The job has a 60-minute limit.

## Cache behaviour

The multi-stage build is laid out for layer caching:

- `base`: only the 32-bit runtime libraries, `ca-certificates` and `locales`.
- `daemon`: compiles `l4d2d` from `Cargo.toml`, `Cargo.lock` and `src/`.
- `mods`: downloads and stages the plugins into `/opt/l4d2-overlay`, independent
  of the other stages.
- `.dockerignore` keeps everything except `Cargo.toml`, `Cargo.lock`, `src/` and
  `assets/` out of the build, so editing docs or scripts never invalidates a
  layer.
- `server`: starts `FROM base`, copies the overlay from `mods` first and the
  `l4d2d` binary last. A change in `src/` (including the `server.cfg` text in
  `src/setup/server_cfg.rs`) recompiles `daemon` and replaces only that last
  small layer; `base` and `mods` stay cached.

## Post-update checks

After a new game build, before pointing players at it:

| Step | Who | What it proves |
|---|---|---|
| 1. `just smoke` | CI, before it merges a bump | Boots the image on a scratch volume in the 8-player and then the 4-player mode, waits for `Self-check OK: server answers A2S queries` each time, checks the plugin stack loaded, and fails on any `Unknown command` beyond the known engine-internal `mat_bloom_scalefactor_scalar`. |
| 2. Join with one client | You | The map loads and the server answers. The self-check only proves the query layer, not that campaign scripts still run. |
| 3. Check the l4dtoolz cvars | You | `sv_maxplayers` and `precache_all_survivors` must not appear as `Unknown command`. The engine is silent about unknown cvars in config files, so pass them as launch arguments once for a real check. |

## Why the game is not in the image

- The image stays small, so a release or a pull does not move the 10 GB game.
- A game update needs a restart, not an image rebuild.
- The cost: the first start downloads the game from GitHub, and the image tag
  does not pin the game build.
