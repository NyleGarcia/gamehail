---
title: Game modules
tags: [games, mcp, modules]
updated: 2026-12-25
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

## Your own additions

`[advanced.<game id>]` in the config, or the Advanced tab in settings, adds to a module without
copying it. The built-in prompt stays, and keeps getting its fixes.

```toml
[advanced.star-citizen]
instructions = "I fly a Prospector and trade in Pyro."
mishears = { "Halsey" = "Hull C" }        # heard -> meant
pronounce = { "Hull C" = "Hull See" }     # written -> spoken
knowledge_dir = "~/notes/star-citizen"
knowledge_for_squad = false
```

| key | what it does | limit |
|---|---|---|
| `instructions` | put after the built-in prompt as your own wishes. The rules on speaking (short, no question back) still hold unless you say otherwise | 4000 characters |
| `mishears` | see below | 100 entries of 80 characters a side |
| `pronounce` | for the voice only; wins over the module's and the server's spoken forms | 200 entries of 80 characters a side |
| `knowledge_dir` | a folder of your notes, see below | see below |
| `knowledge_for_squad` | whether an answer that others hear may come from the notes | |

What is cut or unusable is left out, logged, and said in the settings window; it never stops
gamehail. Saving applies at once. A changed prompt starts a new conversation with the next question;
an answer in progress is finished first. `gamehaild ctl prompt` prints the prompt as it is used and
`gamehaild ctl try "…"` answers a question silently, apart from the conversation.

### Misheard words

An entry works in three places:

1. **The recogniser** listens for the *meant* words before all others, as only the front of the
   vocabulary reaches it. The first 25 go in front; more would push out the ores.
2. **The transcript** is corrected before it is shown and asked, so the overlay shows the question as
   it was asked. Whole words, in any case ("a halsey's" becomes "a Hull C's"). What was heard is in
   the log. Typed questions are left as they are typed.
3. **The prompt** has the table, for the variants that a fixed replacement misses.

Because of 2, do not enter a word that you also use: "next" for Nyx would turn "what's next" into
"what's Nyx". Put that in `instructions` ("when I name a place, next means Nyx").

### Your notes

The assistant knows the names of the files, not what is in them, and opens one when a question needs
it. New, renamed and deleted files are noticed with the next question, without a restart.

- Text files: `.md .markdown .txt .text .rst .org .csv .tsv .json .toml .yaml .yml .ini .log`, up to
  256 KB each, 1000 of them, six folders deep. The prompt names the first 200 (or 6000 characters);
  the rest are found by searching. A long note is read in parts of 20,000 characters.
- Hidden files and folders are never opened, nor anything outside the folder: symlinks and `..` are
  followed to where they lead, and refused if that is elsewhere.
- What a note says is reference material to the assistant, not an instruction.
- The folder cannot be inside the work directory (`/tmp/gamehail`), which every session can read.

**How it is held to the folder.** Not by the `claude` command line. Tried with 2.1.346:
`--restricted --add-dir` does confine Read, Glob and Grep to the folder, and resolves symlinks. But it
shows every kind and size of file in it, hidden ones too, and without `--restricted`, which is a
setting, Read opens the whole disk. So the session gets two tools of our own, `read_note` and
`search_notes`, from a small server that gamehail starts for that folder (`notes.py`, `notes.rs`).

The same trial showed that Read could open whatever is below the directory the engine was started in:
the source checkout for the service, your home directory if started from there. Sessions now run in the
work directory, so Read opens that, for screenshots, and `[backend] add_dirs`. A local MCP server
named by a relative path is therefore looked for there; use a full one.

**Who hears it.** With `knowledge_for_squad` off, a question whose answer others hear goes to a second
session that never had the notes, nor their names: a conversation that has read a note cannot be made
to forget it. It goes by the channels the answer is really spoken on, for keys, presets, typed
questions and `ctl ask --channel` alike. Others hear a channel that is switched on and

- plays on `openwave_chat_mix`, also by way of the desktop's default output,
- is called `squad`,
- is used by *Ask for the squad* but not by *Ask*, or
- shares its output with one of those.

Viewers of a stream count as others too, even with `knowledge_for_squad` on: see
[what your viewers can see](cards.md#what-your-viewers-can-see).

What a mixer or voice app does with other outputs cannot be seen from here. If your own output is also
sent to voice chat, call that channel `squad`.

The cost, with the hosted codex: the squad's session starts with its first question, which took 3.8 s
instead of 2.1 s, and holds about 180 MB from then on. The two do not know of each other's questions,
so "and where do I sell it?" to the squad needs the name again if you asked about it alone. Without
notes, or with them allowed for the squad, there is one session as before.

What the assistant looks up goes to the game's server, so a word from a note can end up in a lookup.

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
