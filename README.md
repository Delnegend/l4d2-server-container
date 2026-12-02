<div align="center">

# L4D2 Server Container

**Left 4 Dead 2 Linux dedicated server container with 8-player co-op support and fast restarts.**

[![CI](https://badgers.space/github/checks/Delnegend/l4d2-server-container/main?corner_radius=0&label=build)](https://github.com/Delnegend/l4d2-server-container/actions)
[![Release](https://badgers.space/github/release/Delnegend/l4d2-server-container?corner_radius=0&color=ea7233)](https://github.com/Delnegend/l4d2-server-container/releases)
[![License](https://badgers.space/badge/license/MIT/007ec6?corner_radius=0)](LICENSE)

</div>

---

## Quick Start

Three commands. The first start downloads the game (about 10 GB), so the first start takes a while:

```bash
# 1. Download configuration
curl -fsSL https://raw.githubusercontent.com/Delnegend/l4d2-server-container/main/compose.yml -o compose.yml

# 2. Start the server
podman compose up -d

# 3. View startup logs
podman compose logs -f
```

Look for `Self-check OK: server answers A2S queries` in the log to confirm the server is public and discoverable.

## Highlights

- **Fast restarts**: The first start downloads the game (about 10 GB) into your data folder; after that the server boots quickly, and a newer game build is picked up automatically at start.
- **8-Player co-op out of the box**: Pre-configured with SourceMod, MetaMod, l4dtoolz, and the 5+ survivor plugin stack.
- **Small image, game on your volume**: The image holds only the server tools and mods; the game, your configs, maps and logs live in the data folder you mount (about 10 GB in all).
- **Flexible server modes**: Set `SERVER_MODE` to `8players` (default), `sourcemod` (4-player with admin tools), or `vanilla` (pure 4-player stock server).
- **Unprivileged security**: Runs safely as standard non-root user `steam` (UID 1000) with automatic visibility self-checks.
- **Discord control (optional)**: A bot with `/status`, `/restart`, `/download-map`, `/change-map` and `/delete-map`: add maps (Steam Workshop links and collections included), switch the running server to another map and delete maps, usable in a server or straight from a DM, showing the live map and player count as its status. Only the Discord IDs you list can use it.

## Documentation

- **[Architecture](docs/architecture.md)**: Multi-stage build graph, cache optimization, and where the game files come from.
- **[Development](docs/development.md)**: Prerequisites, building local images, running smoke tests, and contribution workflow.
- **[Deployment](docs/deployment.md)**: Deployment via Podman Compose or Docker Compose, container CLI, logs, and upgrades. See [Discord](docs/discord.md), [configuration](docs/configuration.md), [8-player setup](docs/eight-players.md), [mods](docs/mods.md), [maintenance](docs/maintenance.md), and [troubleshooting](docs/troubleshooting.md).

## License

[MIT](LICENSE)
