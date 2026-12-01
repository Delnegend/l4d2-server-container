<div align="center">

# L4D2 Server Container

**Left 4 Dead 2 Linux dedicated server container with 8-player co-op support and instant boot times.**

[![CI](https://badgers.space/github/checks/Delnegend/l4d2-server-container/main?corner_radius=0&label=build)](https://github.com/Delnegend/l4d2-server-container/actions)
[![Release](https://badgers.space/github/release/Delnegend/l4d2-server-container?corner_radius=0&color=ea7233)](https://github.com/Delnegend/l4d2-server-container/releases)
[![License](https://badgers.space/badge/license/MIT/007ec6?corner_radius=0)](LICENSE)

</div>

---

## Quick Start

Get your server running in less than 60 seconds:

```bash
# 1. Download configuration
curl -fsSL https://raw.githubusercontent.com/Delnegend/l4d2-server-container/main/compose.yaml -o compose.yaml

# 2. Start the server
podman compose up -d

# 3. View startup logs
podman compose logs -f
```

Look for `Self-check OK: server answers A2S queries` in the log to confirm the server is public and discoverable.

## Highlights

- **Instant startup**: The ~10 GB game install is baked into the base image layer, booting within seconds without runtime downloads.
- **8-Player co-op out of the box**: Pre-configured with SourceMod, MetaMod, l4dtoolz, and the 5+ survivor plugin stack.
- **Clean host storage**: Game files stay read-only in the image; your host volume only stores ~50 MB of configs, maps, and logs.
- **Flexible server modes**: Set `SERVER_MODE` to `8players` (default), `sourcemod` (4-player with admin tools), or `vanilla` (pure 4-player stock server).
- **Unprivileged security**: Runs safely as standard non-root user `steam` (UID 1000) with automatic visibility self-checks.
- **Discord control (optional)**: A bot with `/status`, `/restart` and `/maps`, a button-driven panel to browse, add (Steam Workshop links and collections included) and delete maps, usable in a server or straight from a DM, showing the live map and player count as its status. Only the Discord IDs you list can use it.

## Documentation

- **[Architecture](docs/architecture.md)**: Multi-stage build graph, cache optimization, and volume symlinking.
- **[Discord](docs/discord.md)**: Discord control bot: setup, commands, and who may use it.
- **[Development](docs/development.md)**: Prerequisites, building local images, running smoke tests, and contribution workflow.
- **[Deployment](docs/deployment.md)**: Deployment via Podman Compose or Docker Compose, container CLI, logs, and upgrades. See [configuration](docs/configuration.md), [8-player setup](docs/eight-players.md), [mods](docs/mods.md), [maintenance](docs/maintenance.md), and [troubleshooting](docs/troubleshooting.md).

## License

[MIT](LICENSE)
