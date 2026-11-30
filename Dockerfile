# syntax=docker/dockerfile:1.7
#
# Lean multi-stage build for Left 4 Dead 2 Dedicated Server.
# Server files are downloaded into /data on container startup from GitHub release
# assets (vanilla-<version>), keeping the image lean (~150 MB).
#
# Stages, in the order they layer:
#
#   base     - lean runtime with Debian and the 32-bit runtime libs
#   daemon   - compiles l4d2d, the Rust init that installs, supervises and
#              exposes the server over Discord (source in daemon/)
#   mods     - stages the 8-player mod overlay independently for cache efficiency
#   vanilla  - FROM base, adds l4d2d and configuration (vanilla 4-player server)
#   server   - FROM vanilla, adds the mod overlay (published 8-player default server)
#   podman build --target vanilla -t l4d2:vanilla .
#   podman build --target server  -t l4d2:latest  .
#
# Docs: docs/architecture.md, docs/configuration.md, docs/eight-players.md,
#       docs/troubleshooting.md, docs/maintenance.md, docs/discord.md

ARG DEBIAN_IMAGE=debian:trixie-slim
# Same Debian release as DEBIAN_IMAGE, so the binary links against the same glibc.
ARG RUST_IMAGE=docker.io/library/rust:1.100-slim-trixie
ARG SERVER_VERSION=dev

ARG APP_ID=222860
# 222861 is the linux dedicated server: 116 977 files, ~9.5 GB. 222863 is 674
# files, the launcher. The SDK depot is not selected: -os linux never picks it.
ARG GAME_DEPOT=222861
ARG GAME_MANIFEST=4827977561765481436
ARG LAUNCHER_DEPOT=222863
ARG LAUNCHER_MANIFEST=6079433755941992120

ARG DEPOT_DOWNLOADER_VERSION=3.4.0
ARG MAX_DOWNLOADS=16

# AlliedModders release branch for BOTH MetaMod:Source and SourceMod (1.12 stable)
ARG SOURCEMOD_BRANCH=1.12
ARG L4DTOOLZ_VERSION=2.5.1
ARG L4DTOOLZ_BUILD=2155
ARG LEFT4DHOOKS_SHA256=1536aac340787fe6d740a7ac2696c64a3b0fda160e57644a887f5b5481e12675
ARG L4D_PLUGINS_REF=62bef0f60d78afe441410362b870f8d8a69f47f8
ARG L4D_PLUGINS_REPO=https://raw.githubusercontent.com/fbef0102/L4D1_2-Plugins
ARG BLOCK_LOGON_RELEASE=release-2026-09-06
ARG BLOCK_LOGON_ASSET=modified-plugins-sm-1.12-2026-09-06.zip

# ===========================================================================
# base - lean dedicated server runtime dependencies
# ===========================================================================
FROM ${DEBIAN_IMAGE} AS base

ARG SERVER_VERSION

LABEL maintainer="Delnegend <kiennguyen19323@gmail.com>"
LABEL description="Left 4 Dead 2 Dedicated Server, lean runtime"
LABEL org.opencontainers.image.version="${SERVER_VERSION}"

ENV DEBIAN_FRONTEND=noninteractive

# 32-bit runtime dependencies for the Source engine. Downloading, checksumming
# and unpacking the server files is done by l4d2d itself, so no curl, zstd or
# python3 here.
RUN dpkg --add-architecture i386 && \
    apt-get update && \
    apt-get install -y --no-install-recommends \
        ca-certificates \
        lib32gcc-s1 \
        lib32stdc++6 \
        libc6:i386 \
        libcurl4-gnutls-dev:i386 \
        locales \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -m -u 1000 -s /bin/bash steam && \
    mkdir -p /data && \
    chown -R steam:steam /data

USER steam
WORKDIR /data

EXPOSE 27015/tcp 27015/udp 26901/udp

# ===========================================================================
# daemon - builds l4d2d, the container's init process
# ===========================================================================
FROM ${RUST_IMAGE} AS daemon

WORKDIR /src
COPY daemon/Cargo.toml daemon/Cargo.lock ./
COPY daemon/src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked && \
    install -m 0755 target/release/l4d2d /l4d2d

# ===========================================================================
# mods - downloads and stages the 8-player mod overlay independently
# ===========================================================================
FROM ${DEBIAN_IMAGE} AS mods

ARG SOURCEMOD_BRANCH
ARG L4DTOOLZ_VERSION
ARG L4DTOOLZ_BUILD
ARG LEFT4DHOOKS_SHA256
ARG L4D_PLUGINS_REF
ARG L4D_PLUGINS_REPO
ARG BLOCK_LOGON_RELEASE
ARG BLOCK_LOGON_ASSET

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates curl libstdc++6 tar unzip && \
    rm -rf /var/lib/apt/lists/*

# MetaMod:Source + SourceMod (branch 1.12 stable)
RUN set -eux; \
    ovl=/opt/l4d2-overlay/left4dead2; \
    mkdir -p "${ovl}/addons" "${ovl}/cfg/sourcemod"; \
    cd /tmp; \
    mm="$(curl -fsSL "https://mms.alliedmods.net/mmsdrop/${SOURCEMOD_BRANCH}/mmsource-latest-linux")"; \
    curl -fsSL "https://mms.alliedmods.net/mmsdrop/${SOURCEMOD_BRANCH}/${mm}" -o mmsource.tar.gz; \
    sm="$(curl -fsSL "https://sm.alliedmods.net/smdrop/${SOURCEMOD_BRANCH}/sourcemod-latest-linux")"; \
    curl -fsSL "https://sm.alliedmods.net/smdrop/${SOURCEMOD_BRANCH}/${sm}" -o sourcemod.tar.gz; \
    mkdir -p mm sm; \
    tar -xzf mmsource.tar.gz -C mm; \
    tar -xzf sourcemod.tar.gz -C sm; \
    cp -a mm/addons/. "${ovl}/addons/"; \
    cp -a sm/addons/. "${ovl}/addons/"; \
    cp -a sm/cfg/. "${ovl}/cfg/"; \
    rm -rf mm sm mmsource.tar.gz sourcemod.tar.gz; \
    mkdir -p "${ovl}/addons/sourcemod/plugins/disabled"; \
    mv -f "${ovl}/addons/sourcemod/plugins/nextmap.smx" \
          "${ovl}/addons/sourcemod/plugins/disabled/"; \
    rm -rf "${ovl}/addons/metamod/bin/linux64"

# l4dtoolz
RUN set -eux; \
    ovl=/opt/l4d2-overlay/left4dead2; \
    curl -fsSL "https://github.com/lakwsh/l4dtoolz/releases/download/${L4DTOOLZ_VERSION}/l4dtoolz-${L4DTOOLZ_VERSION}-${L4DTOOLZ_BUILD}.zip" -o /tmp/l4dtoolz.zip; \
    unzip -q /tmp/l4dtoolz.zip -d /tmp/l4dtoolz; \
    install -m 0644 /tmp/l4dtoolz/l4dtoolz.so "${ovl}/addons/l4dtoolz.so"; \
    install -m 0644 /tmp/l4dtoolz/l4dtoolz.vdf "${ovl}/addons/l4dtoolz.vdf"; \
    rm -rf /tmp/l4dtoolz /tmp/l4dtoolz.zip

# Left 4 DHooks and 5+ survivor stack
COPY assets/left4dhooks.zip /tmp/left4dhooks.zip

RUN set -eux; \
    ovl=/opt/l4d2-overlay/left4dead2; \
    sm="${ovl}/addons/sourcemod"; \
    echo "${LEFT4DHOOKS_SHA256}  /tmp/left4dhooks.zip" | sha256sum -c -; \
    unzip -q /tmp/left4dhooks.zip -d /tmp; \
    cp -r /tmp/sourcemod/. "${sm}/"; \
    curl -fsSL "${L4D_PLUGINS_REPO}/${L4D_PLUGINS_REF}/l4d_CreateSurvivorBot/gamedata/l4d_CreateSurvivorBot.txt" -o "${sm}/gamedata/l4d_CreateSurvivorBot.txt"; \
    curl -fsSL "${L4D_PLUGINS_REPO}/${L4D_PLUGINS_REF}/l4dmultislots/translations/l4dmultislots.phrases.txt" -o "${sm}/translations/l4dmultislots.phrases.txt"; \
    curl -fsSL "${L4D_PLUGINS_REPO}/${L4D_PLUGINS_REF}/l4d_CreateSurvivorBot/scripting/include/l4d_CreateSurvivorBot.inc" -o "${sm}/scripting/include/l4d_CreateSurvivorBot.inc"; \
    for plugin in l4d_unreservelobby l4dmultislots l4d_CreateSurvivorBot; do \
        curl -fsSL "${L4D_PLUGINS_REPO}/${L4D_PLUGINS_REF}/${plugin}/scripting/${plugin}.sp" -o "${sm}/scripting/${plugin}.sp"; \
    done; \
    curl -fsSL -o /tmp/mc.zip "https://github.com/fbef0102/L4D1_2-Plugins/releases/download/Multi-Colors/multicolors.zip"; \
    unzip -q /tmp/mc.zip -d /tmp/mc; \
    cp -r /tmp/mc/scripting/include/. "${sm}/scripting/include/"; \
    for plugin in l4d_unreservelobby l4dmultislots l4d_CreateSurvivorBot; do \
        "${sm}/scripting/spcomp64" -i"${sm}/scripting/include" -o"${sm}/plugins/${plugin}.smx" "${sm}/scripting/${plugin}.sp"; \
    done; \
    rm -rf /tmp/mc /tmp/mc.zip; \
    rm -rf /tmp/sourcemod /tmp/left4dhooks.zip /tmp/dl

# l4d2_block_no_steam_logon - bypasses "No Steam logon" drops (toggle: BLOCK_NO_STEAM_LOGON)
RUN set -eux; \
    sm=/opt/l4d2-overlay/left4dead2/addons/sourcemod; \
    curl -fsSL -o /tmp/bnsl.zip \
        "https://github.com/blueblur0730/modified-plugins/releases/download/${BLOCK_LOGON_RELEASE}/${BLOCK_LOGON_ASSET}"; \
    unzip -q -o /tmp/bnsl.zip \
        "build/source/l4d2_block_no_steam_logon/plugins/l4d2_block_no_steam_logon.smx" \
        "build/source/l4d2_block_no_steam_logon/gamedata/l4d2_block_no_steam_logon.txt" \
        -d /tmp/bnsl; \
    install -m 0644 /tmp/bnsl/build/source/l4d2_block_no_steam_logon/plugins/l4d2_block_no_steam_logon.smx \
        "${sm}/plugins/l4d2_block_no_steam_logon.smx"; \
    install -m 0644 /tmp/bnsl/build/source/l4d2_block_no_steam_logon/gamedata/l4d2_block_no_steam_logon.txt \
        "${sm}/gamedata/l4d2_block_no_steam_logon.txt"; \
    rm -rf /tmp/bnsl /tmp/bnsl.zip


COPY l4dmultislots.cfg /opt/l4d2-overlay/left4dead2/cfg/sourcemod/l4dmultislots.cfg

# ===========================================================================
# vanilla - base + l4d2d + config template (clean 4-player vanilla)
# ===========================================================================
FROM base AS vanilla

ARG SERVER_VERSION

LABEL description="Left 4 Dead 2 Dedicated Server, vanilla 4-player"
LABEL org.opencontainers.image.version="${SERVER_VERSION}"

COPY --from=daemon /l4d2d /usr/local/bin/l4d2d
COPY server.cfg.template /defaults/server.cfg.template

USER steam
WORKDIR /data

# l4d2d is PID 1: it reaps orphans and turns SIGTERM into a clean shutdown.
ENTRYPOINT ["/usr/local/bin/l4d2d"]

# ===========================================================================
# server - vanilla + 8-player mod overlay (published default image)
# ===========================================================================
FROM vanilla AS server

ARG SERVER_VERSION

LABEL description="Left 4 Dead 2 Dedicated Server with SourceMod/MetaMod, l4dtoolz and 8 player slots"
LABEL org.opencontainers.image.version="${SERVER_VERSION}"

USER root

COPY --from=mods --chown=steam:steam /opt/l4d2-overlay /opt/l4d2-overlay
COPY server_custom.cfg /defaults/server_custom.cfg

USER steam
WORKDIR /data

ENTRYPOINT ["/usr/local/bin/l4d2d"]
