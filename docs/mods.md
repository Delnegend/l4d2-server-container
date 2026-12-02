# Installing mods

Dropping files on the volume is the quick way and affects this server only.
Baking them into the image takes a rebuild but reaches every server built from
it. First decide where it goes, then what kind of mod it is (a SourceMod
plugin, a MetaMod extension, or map content).

| | On the volume | Baked into the image |
|---|---|---|
| Reaches | This server | Every server built from the image |
| Changed by | Dropping files in | A commit and a rebuild |
| Tracked in git | No | Yes |
| Right for | Plugins you are trying out, a map for one group | Anything everyone should have |

---

## How the volume folders behave

On every start `l4d2d` links the image's mod files into `addons/` (symlinks
into `/opt/l4d2-overlay`). Nothing else on the volume is touched.

| Folder | Behaviour |
|---|---|
| `data/left4dead2/addons/` | Image mod files appear as symlinks. Your files stay beside them. |
| `data/left4dead2/cfg/` | Yours. The one exception: `cfg/sourcemod/l4dmultislots.cfg` is copied from the image once (`8players` mode), then never overwritten. |
| `data/left4dead2/maps/` | Yours. The image never touches it. |
| `data/left4dead2/scripts/` | Yours. The image never touches it. |

Rules:

- Your files in all four folders survive restarts and game updates. A game update unpacks over the install and deletes nothing.
- They are lost only if you delete the volume.
- A file of yours with the **same name** as an image file is replaced by the link.
- In `vanilla` mode the image links are removed and no mod loads. Your own files stay in place.
- Anything baked into the image's plugins folder loads in both `8players` and `sourcemod` modes. The `8players`-only files (l4dtoolz, l4dmultislots, l4d_CreateSurvivorBot, l4d_unreservelobby) are left out in `sourcemod` mode.

---

## SourceMod plugins (`.smx`)

### On the volume

1. Copy the plugin, and anything it needs, into the container:

   ```bash
   podman compose cp ./myplugin.smx          l4d2:/data/left4dead2/addons/sourcemod/plugins/
   podman compose cp ./myplugin_gamedata.txt l4d2:/data/left4dead2/addons/sourcemod/gamedata/
   ```

2. Restart and read the log (see [Verifying a mod loaded](#verifying-a-mod-loaded)):

   ```bash
   podman compose restart l4d2
   podman compose logs l4d2 | grep -E '\[SM\]'      # empty = good
   ```

3. If every server should have it, move it into the image (below) and delete the volume copy.

If a plugin's archive contains `addons/sourcemod/...`, extract it with that
layout intact. If it contains a bare `sourcemod/...`, that tree belongs in
`addons/`.

### Baked into the image

Use this for anything every server should have, and for any plugin that needs a
build step. Add it to the `mods` stage of the `Dockerfile`, under
`/opt/l4d2-overlay/left4dead2`:

```dockerfile
ARG MYPLUGIN_REF=<commit-sha>
RUN set -eux; \
    plugins=/opt/l4d2-overlay/left4dead2/addons/sourcemod/plugins; \
    curl -fsSL -o /tmp/p.smx \
        "https://raw.githubusercontent.com/owner/repo/${MYPLUGIN_REF}/build/myplugin.smx"; \
    install -m 0644 /tmp/p.smx "${plugins}/myplugin.smx"; \
    rm -f /tmp/p.smx
```

- No `chown` needed: the `server` stage copies the overlay with `--chown=steam:steam`.
- Pin to a commit, not a branch, so a rebuild gets the same bytes.
- A `.smx` that only exists as a forum attachment cannot be pinned this way. That is why `assets/left4dhooks.zip` is kept in the repo and checked against `LEFT4DHOOKS_SHA256`.

### Dependencies

A plugin rarely ships alone, and failures are quiet unless you read the log.
These four are the ones seen in practice:

| Log line | What is missing |
|---|---|
| `Could not find required plugin "X"` | Another `.smx` that must load first |
| `Error parsing gameconfig file "…/X.txt"` or `Stream failed to open` | The plugin's `gamedata/` file |
| `Fatal error encountered parsing translation file "X.phrases.txt"` | The plugin's `translations/` file |
| `unsupported feature set; code is too new` | The plugin is built for a newer SourceMod than the image's (1.12) |

Some plugins also need a **library**: a `.inc` file in
`addons/sourcemod/scripting/include/`. SourceMod decides a library is present
by finding that file on disk at load time, so install the include even though
the plugin is already compiled. `l4dmultislots` needs Multi-Colors this way.

---

## MetaMod extensions (`.so` + `.vdf`)

An extension is a library the engine loads itself, ahead of SourceMod. l4dtoolz
is one. It needs two files in `addons/`, and the **`.vdf` is what makes the
engine load it**:

```vdf
"Plugin"
{
	"file"	"addons/mytoolz"
}
```

- The path in the `.vdf` is relative to the game directory, normally without extension: `addons/mytoolz` finds `mytoolz.so`.
- **Ship the 32-bit build.** The engine is 32-bit here, and the image removes MetaMod's `linux64/` module. That is the source of the harmless `Unable to load plugin "addons/metamod/bin/linux64/server"` log line.

To install on the volume:

```bash
podman compose cp ./mytoolz.so l4d2:/data/left4dead2/addons/
podman compose cp ./mytoolz.vdf l4d2:/data/left4dead2/addons/
podman compose restart l4d2
```

Bake it into the image instead when it should be on every server.

---

## Maps and campaigns

| Content | Goes in |
|---|---|
| Map or campaign (`.vpk`) | `data/left4dead2/addons/` |
| Loose map (`.bsp`) | `data/left4dead2/maps/` |

New VPKs are picked up on the next restart.

**Easiest way: the Discord bot** ([discord.md](discord.md)).

| Command | Does |
|---|---|
| `/download-map` | One form takes many Steam Workshop links, IDs, collections (with their required items) and direct links, one per line. Checks each file is a real VPK. Restarts the server when nobody is playing. |
| `/change-map` | Moves the running server to another map. |
| `/delete-map` | Removes an installed campaign. Needs a `/restart` to unload it. |

By hand, the same thing:

```bash
podman compose cp ./mycampaign.vpk l4d2:/data/left4dead2/addons/
podman compose restart l4d2
```

Two cvars matter for custom content:

- **`sv_consistency 0`** is fixed in every mode (not a setting). The check rejects custom model and VPK files, and the symptom is content silently not loading.
- **`precache_all_survivors 1`** is set in `8players` mode. It preloads every survivor model, which stops crashes when more than four different characters are in play.

Most Workshop items are client-side and do nothing for the server. Only maps
and campaigns need files on the server.

---

## Verifying a mod loaded

**Silence in the log is a pass.** A clean plugin load prints nothing. Any `[SM]`
line means something did not load.

```bash
podman compose logs l4d2 | grep -E '\[SM\]'      # empty = everything loaded
```

- `just smoke` does this check against a freshly built image, and also confirms the five expected plugins are present.
- From a game client, `sm plugins` lists what SourceMod loaded and `meta list` what MetaMod has. This repo's own tests use the log check, since it needs no client.
- A plugin that loads but does nothing is usually a cvar in its own config file that was never set. Use the plugin to be sure.
