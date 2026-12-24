---
title: Game modules
tags: [games, mcp, modules]
updated: 2026-12-23
---

# Game modules

gamehail is not built around one game. A **module** is a TOML file describing how to
help with a particular game — the MCP servers that know it, the words the speech
recogniser has never met, and how the assistant should answer. Adding a game is adding
a file; no code changes.

```
src/gamehail/games/*.toml        shipped with gamehail
~/.config/gamehail/games/*.toml  yours — wins on a matching id
```

## Installed today

| module | MCP server | status |
|---|---|---|
| `star-citizen` | starorg-codex — game data from the install (items, ships, shops, mining, missions) plus UEX prices, terminals and trade routes | wired up |
| `world-of-warcraft` | none yet | placeholder: detection + vocabulary only |
| `elite-dangerous` | none yet | placeholder: detection + vocabulary only |
| `minecraft` | none yet | placeholder: detection + vocabulary only |
| `elden-ring` | none yet | placeholder: detection + vocabulary only |
| `generic` | none | fallback when nothing is detected |

A placeholder still answers from the model alone and gets detection and vocabulary
right, which is most of the work of adding a game — wiring in an MCP server is the part
left undone. `elite-dangerous` in particular is a short step away: the game's own
Journal file is line-delimited JSON, sitting under the Proton prefix's `Saved Games`,
and reading it live for current system, dock state and cargo is enough for a first cut.

Star Citizen is the first fully-wired module, and the shape every other one follows:

```toml
[game]
id = "star-citizen"
name = "Star Citizen"
detect = ["StarCitizen.exe", "RSI Launcher"]   # matched against running processes
allowed_tools = ["Read", "mcp__starorg-codex"]
system_prompt = """Answer in at most 3 short sentences…"""
vocabulary = ["laranite", "quantanium", "microTech", …]

[mcp.starorg-codex]
type = "http"
url = "https://your-gateway.example/servers/starorg-codex/mcp/"
```

## Where a game's MCP server runs is your choice, not the module's

A shipped module says a game needs `mcp__starorg-codex` in `allowed_tools` - it does
not say where that server runs. Point it at your own setup in
`~/.config/gamehail/games/<id>.toml`:

```toml
# Gateway - a hosted server reachable over HTTP, nothing to run locally
[mcp.starorg-codex]
type = "http"
url = "https://your-gateway.example/servers/starorg-codex/mcp/"
```

```toml
# Local - any server spoken to over stdio; $HOME and other env vars are expanded
[mcp.starorg-codex]
command = "sh"
args = ["-c", "exec $HOME/path/to/server"]
```

A user file **merges** onto the bundled module of the same id rather than replacing it
- `[game]` and `[mcp]` merge key-by-key - so adding just the `[mcp.*]` block is enough;
the bundled `system_prompt`, `detect` and vocabulary are still inherited. Override any
other field (`model`, `effort`, ...) the same way, in the same file.

The server's name is what `allowed_tools` matches on (`starorg-codex` ->
`mcp__starorg-codex`), so a server under any other name is configured but never
callable.

### A gateway behind a bearer token

Inline `[mcp.*]` tables are written out to the work dir (`/tmp/gamehail/mcp-<id>.json`),
which is no place for a token. Put the server in an `mcp.json` only you can read and
point the module at it instead:

```bash
chmod 600 ~/.config/gamehail/mcp-starorg-codex.json
```

```json
{"mcpServers": {"starorg-codex": {"type": "http",
  "url": "https://your-gateway.example/servers/starorg-codex/mcp/",
  "headers": {"Authorization": "Bearer …"}}}}
```

```toml
[game]
mcp_config = "~/.config/gamehail/mcp-starorg-codex.json"
```

`mcp_config` is passed to the CLI as-is - nothing is copied out of it.

### A fallback for a hosted server

`mcp_fallback` names a second mcp.json, used while the hosted server in `mcp_config`
cannot be reached. Give the server the same name in both, so the prompt and
`allowed_tools` fit either:

```json
{"mcpServers": {"starorg-codex": {"command": "starorg-codex", "args": ["mcp"]}}}
```

gamehail decides, not the assistant: a failed connection is checked with an MCP
handshake, a mere hiccup keeps the hosted server, and once on the fallback the hosted one
is tried again at most once a minute. (Offering the assistant both servers was tried
first; after one hiccup it kept to the older local one for the rest of the session.)

### Previously: SCMCP

Star Citizen used SCMCP (a local stdio checkout) until 2026-12-23. The vocabulary
builder (`scripts/vocab/star-citizen.py`) still calls SCMCP's `sc_get_vocabulary`;
answering no longer depends on it.

## Slow game data

starorg-codex reads each dataset from the game's archive on first use, 10-30 s each, and
again after every game patch, even a small one under the same version number. A module's
`prewarm` list names one cheap call per dataset; gamehail makes them in the background at
startup and about 30-50 s after the game process appears. Only servers started by command
are warmed; a hosted one looks after its own cache and is only asked for its names. The log says how long it took.

## Names the server teaches

With `names_tool` set (`voice_guide` for Star Citizen, in starorg-codex versions after
1.13.0), gamehail asks the server for this build's names after each prewarm and keeps
them in `~/.cache/gamehail/names-<id>.json`. Only names the module does not mention are
added: ores to the recogniser and the prompt, plants and pickups to the prompt, spoken
forms under the module's own `pronounce`. An answer in progress is never cut off for it.
Without the tool the module file stands alone, so the hand-written names stay in place.

## Switching

`[games] auto_switch` (on by default) picks the module whose `detect` list matches a
running process, so starting a game switches the assistant with no keypress. Nothing
running falls back to `[games] default`; `[games] override`, `--game`, or the Game
dropdown in settings pins one regardless.

Switching restarts the warm `claude` session, because that session was started with the
previous game's prompt and tool list. The cost is one cold answer (~3s) after a switch.

Detection reads `/proc` and is throttled to once every five seconds, so asking three
questions in a row does not rescan the process table three times.

## What a module reconfigures

| module field | what it sets |
|---|---|
| `system_prompt` | how the assistant answers, per game |
| `allowed_tools` | which MCP tools the CLI may call |
| `mcp` / `mcp_config` | the MCP servers themselves — inline tables are written out as a real `mcp.json` |
| `vocabulary` | Whisper's initial prompt, so game jargon transcribes correctly |
| `model`, `effort` | optional per-game overrides |
| `lab` | the site the Open Lab Page key opens (below); without it the key has no links |

`$HOME` and other environment variables are expanded in `command` and `args`, so a
module stays portable between machines.

## Lab pages

`lab = "https://lab.starorg.tools"` in the Star Citizen module gives the
[Open Lab Page](deck.md) key somewhere to go. The model is not asked for a link: the MCP
calls of the last answer already carry the record it came from, and `lab.py` turns the last
one that found something into a page.

| asked | page |
|---|---|
| where an ore is mined | map, ore finder, in a system that has it; the mineral's record if it is on no map |
| about a ship | loadout |
| about an item | FPS kit for a weapon or armour, else its blueprint, resource or trade map |
| how to get or craft it, where it drops | blueprint, else resource, trade map, FPS kit |
| where to buy it | trade map in a system that sells it, else resource, blueprint, FPS kit |
| a mission | that mission, or the mission search |

Every id is checked against the JSON the site itself loads (kept for an hour, and longer while
the site is down), so a record
the lab does not have is reported instead of opening an empty page. Links are always for LIVE
data, https, and on exactly the module's `lab` host.

The table is `PAGES` in `lab.py`. It knows starorg-codex's results and that site's pages, so
`lab` on another game's module does nothing useful without code for it.

## Vocabulary: two tiers, regenerated from the game's own MCP server

**Only the front of the list is heard.** Whisper's prompt window is ~220 tokens and
faster-whisper keeps the *last* 223 of whatever it is given, so a whole vocabulary
joined together reaches the recogniser as its tail and nothing else. `stt.fit_vocabulary`
now sends the leading terms that fit (about 60 for Star Citizen; `gamehail run` logs the
count). Order `vocabulary_static` by priority: misheard words that tools match exactly
first. Names past the window are corrected by the assistant from the garbled text - the
Star Citizen prompt lists the exact ore and harvestable names for that reason.

`vocabulary_static` is hand-picked and always present - ships, locations, jargon that
isn't a tradeable item and so nothing can generate it. `vocabulary_generated` is filled
by `scripts/vocab/<id>.py`, which calls the game's MCP server rather than duplicating
its data-fetching logic. For Star Citizen that's `sc_get_vocabulary` (SCMCP >= 1.4.0),
itself merging locally extracted names (`SCMCP_GAME_DATA_DIR` - ore signatures,
blueprints, Wikelo trades: exactly the invented words no public API exposes) with
tradeable commodity names, manufacturer names, weapons, weapon attachments and ship
components from UEX/SCW - 710 terms total (52 hand-picked + 658 generated). Armor and
clothes are deliberately left out of gamehail's own call: ~4,100 terms, almost entirely
colour-variant SKUs ("Rating Undersuit - Sand/Black/Red/...") that dilute the prompt
far more than they help - `sc_get_vocabulary` supports them (`include_armor`,
`include_clothes`) if you want them anyway.

The precedence is local-first at two levels:

1. **The builder script** reads a checked-in snapshot
   (`src/gamehail/games/data/<id>.vocab.json`) by default - instant, no network, no
   token, ships in the repo. `--refresh` calls the MCP server instead and rewrites the
   snapshot on success; if the server can't be reached, the existing snapshot is left
   alone rather than the module losing its vocabulary.
2. **The MCP server itself** prefers local gamedata over the public API for the same
   reason - it's the richer, more game-specific source, and the API is what's always
   available as a fallback.

```bash
uv run python scripts/vocab/star-citizen.py             # snapshot, instant, offline
uv run python scripts/vocab/star-citizen.py --refresh    # re-fetch via SCMCP
SCMCP_GAME_DATA_DIR=~/git/StarBreaker/out uv run python scripts/vocab/star-citizen.py --refresh
```

Never hand-edit `vocabulary_generated` - the next `--refresh` overwrites it. Add
permanent, hand-picked terms to `vocabulary_static` instead.

## Adding one

```bash
mkdir -p ~/.config/gamehail/games
cp path/to/example.toml ~/.config/gamehail/games/my-game.toml
gamehail games                       # lists modules, marks running and active
gamehail --game my-game ask "…"      # try it before relying on detection
```

See [[architecture]] for where the module sits in the pipeline.
