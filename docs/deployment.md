# Deployment & Operations

The server runs from one published image plus a `data/` folder. The image holds
no game files: on first start the container downloads them (about 10 GB once
unpacked) into `data/`.

| Step | What happens |
|---|---|
| 1. First start | The container finds the newest packaged game release on GitHub, downloads it in parts, checks the checksums, and unpacks it into `data/`. The log shows a progress bar per part. |
| 2. Every later start | It checks GitHub again. If the game files are current, it moves on. If a newer release exists, it updates them first. |
| 3. While it runs | Every six hours it checks again and installs a newer release by itself when nobody is playing; see [maintenance.md](maintenance.md#updating-the-game). |
| 4. Ready | The game server starts and logs `Self-check OK: server answers A2S queries`. |

## Run with Podman Compose or Docker Compose

`compose.yml` uses `userns_mode: keep-id`, a Podman setting, and the project's
own `just` commands default to Podman. Examples below use `podman compose`.

1. Download the compose file:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/Delnegend/l4d2-server-container/main/compose.yml -o compose.yml
   ```

2. Start the server:

   ```bash
   podman compose up -d
   ```

3. Watch the startup log:

   ```bash
   podman compose logs -f
   ```

Settings go in a `.env` file next to `compose.yml`; see
[configuration.md](configuration.md). The file is optional.

Done when the log shows `Self-check OK: server answers A2S queries`: the server
is discoverable. If it shows `SELF-CHECK FAILED` instead, see
[troubleshooting.md](troubleshooting.md#the-server-is-not-showing-up).

## Run with Container CLI

```bash
podman run -d --name l4d2-server \
  --restart unless-stopped \
  -p 27015:27015/tcp -p 27015:27015/udp \
  -e SERVER_NAME="Left 4 Dead 2 Dedicated Server" \
  -v ./data:/data:Z \
  ghcr.io/delnegend/l4d2-server-container:latest
```

- The image also exposes UDP `26901` (`STEAM_PORT`, the Steam communication
  port). Forward it as well if you use port mappings.
- With rootless Podman, add `--userns=keep-id --user 1000:1000` (what
  `compose.yml` sets) so `./data` is writable by the container user.

## GitHub access and rate limits

The server asks GitHub for the newest game release on every start. If GitHub
reports a rate limit, add a read-only `GITHUB_TOKEN` to `.env` (compose passes
the whole file to the container). Keep the token out of version-controlled
files; `.env` is already in `.gitignore`.

| Situation | Result |
|---|---|
| GitHub unreachable, game files already in `data/` | Warning in the log, starts on the files it has. |
| GitHub unreachable, `data/` empty | Refuses to start. Fix the network and restart. |

## Logs & Verification

Monitor server status, Steam connection, and player slots:

```bash
podman compose logs -f
```

What to look for: see [troubleshooting.md](troubleshooting.md#reading-the-boot-log).

## Upgrades

There are two separate things to update, and they update differently.

| What | How | Needs |
|---|---|---|
| The image (the program, the mods and the config it writes) | `podman compose pull`, then `podman compose up -d` | A new image release |
| The game files | Nothing: the daemon installs a newer game release by itself when nobody is playing (or at the next container start). | Nothing |

```bash
podman compose pull
podman compose up -d
```

There is no setting that holds the game back to an older build; see
[maintenance.md](maintenance.md#updating-the-game).
