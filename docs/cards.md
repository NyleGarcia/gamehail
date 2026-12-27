---
title: Info cards and OBS pages
tags: [ui, obs, protocol]
updated: 2026-12-26
---

# Info cards and OBS pages

When an answer is about one thing (a rifle, a ship, an ore, a contract), the Rust engine
builds a small card with its numbers. The card and the answer box can also be shown on a
stream, as browser sources in OBS. The Python daemon (`gamehail run`) has neither.

## Showing it in OBS

1. Switch the pages on: settings, **Overlay** tab, **Stream with OBS**, then **Save**. The same
   place has the URLs with a **Copy** button each, and says so when the port is taken. (By hand:
   `enabled = true` under `[obs]` in `~/.config/gamehail/config.toml`, then
   `gamehaild ctl reload`.)
2. In OBS, under **Sources**, press **+** and choose **Browser**. Give it a name.
3. Put one of these in **URL**:

   | URL | shows | Width | Height |
   |---|---|---|---|
   | `http://127.0.0.1:47811/all` | the answer with the card under it | 720 | 900 |
   | `http://127.0.0.1:47811/answer` | the answer box | 720 | 300 |
   | `http://127.0.0.1:47811/card` | the card | 500 | 700 |

4. Tick **Refresh browser when scene becomes active** and press **OK**. Drag the source where
   you want it. It stays invisible until you ask something.

To use it in several scenes, add it with **Add Existing** instead of making a new one: OBS
allows only a few open connections to one address, about six.

If OBS was started before gamehail, the source shows nothing, because there was no page to
load. Press **Refresh** on the source, or switch scenes. Once loaded, the page finds gamehail
again by itself after a restart.

### Options

Add them to the URL, the first after `?`, the others after `&`:
`http://127.0.0.1:47811/all?side=right&scale=1.2`

| option | values | without it |
|---|---|---|
| `scale` | 0.3 to 6: size of everything. Make Width and Height larger to match | 1 (20 px text) |
| `side` | `left`, `center`, `right` | `left` |
| `edge` | `top`, `bottom` | `top` |
| `seconds` | how long a finished answer stays, up to 3600; `0` is until the next one | 20 |
| `theme` | `off`: only the text, outlined, without boxes | boxes |
| `question` | `off`: leave out what you asked | shown |
| `only` | `squad`: only answers that also went to the squad | all |

OBS's **Custom CSS** field works too.

### What your viewers can see

- The answers you hear, with the question as it was understood. `question=off` hides that.
- The question appears together with the first words of the answer, not before. If your own
  overlay shows that you were misheard, **Cancel** in those seconds and it never appears.
  Cancelling later clears the page at once, and the rest of that answer stays away.
- Never: answers marked private, "heard nothing" and other notices, error messages.
- With a [knowledge folder](games.md#your-notes), every answer from the conversation that has it
  is private, whether or not a note was opened: nobody can tell what an earlier one left behind.
  What others hear is answered by a conversation without the notes, and is shown. With *Use my
  notes when the squad hears the answer* on there is only the one conversation, so nothing is
  shown at all: leave to read notes to the squad is not leave to publish them.
- With `squad_only = true` under `[obs]`, only answers that were also spoken to the squad, on
  every page and whatever its URL says. A muted answer was not spoken to the squad.
- Show Last Answer shows the last answer again, under the same rules.

## `[obs]`

| key | default | |
|---|---|---|
| `enabled` | `false` | |
| `port` | `47811` | on 127.0.0.1 only; change it if another program has it |
| `squad_only` | `false` | see above |

All three apply on `reload`. `status` has `obs`: the address (`http://127.0.0.1:47811`),
`failed: <why>` when the pages should be on and cannot be, and no such key when they are off.

The Python UI reads and writes the section as `Config.obs`, and has the address in use as
`Status.obs`.

## In the game

The attached UI (`gamehail ui`) shows the card under the answer box, unless `[overlay] card` is
`false`. See [the info card](ui.md#the-info-card).

## The `card` event

One more kind for `subscribe.events` (the [contract](plans/specs/rust-port.md#phase-2-contract)
has the rest):

```text
{"cmd": "subscribe", "ui": "overlay", "events": ["key", "level", "changed", "card"]}
{"kind": "card", "payload": "{\"version\": 1, \"id\": \"model k2 rifle\", ...}"}
{"kind": "card", "payload": ""}
```

- The payload is a card as a JSON string, or `""`: this answer has no card.
- Every question that gets an answer brings at least one, before its closing `answer`. Until
  then the card before it stands. A follow-up about the same thing brings the same card.
- The same card (same `id`) can come again with more in it, also after the closing `answer`.
  `partial` is true while more may come. Replace it in place.
- A card event opens nothing by itself. It belongs to the answer that is up; when that has
  been dismissed or has timed out, only keep it.
- A subscriber that asks for `card` gets the current one, if any, right after the greeting.
- `show_last` has the card of the last answer beside `question` and `answer`, as an object
  under `card`; no such key when it had none.

Any event may carry two marks, left out when false:

| mark | meaning |
|---|---|
| `"private": true` | for the user's own eyes. Whatever others can see shows nothing of it and takes down what it has. |
| `"squad": true` | also spoken to the squad |

An answer can turn out to be private halfway. The engine then sends `changed` with the payload
`private` and the mark, and every later event of that answer is marked. In the engine this is
`Pipeline::keep_private()`, to be called at any time during a turn. An answer from the
conversation with the player's notes is private from its first word (`Chunk::notes`), and an
answer that others may see does not go on with a private one's card. *Try it* publishes nothing.

## The card

Every text is finished: names tidied, numbers grouped, units on. All keys are always there; a
text that is not known is `""`, a list is empty. Ignore keys, kinds and tones you do not know.
The types are in `rust/crates/gamehail-control/src/card.rs`.

```json
{
  "version": 1, "id": "model k2 rifle", "kind": "weapon", "name": "Model-K2 Rifle",
  "tier": "common", "subtitle": "Rifle, medium", "aside": "Size 2", "nearest_to": "",
  "figures": [
    {"value": "154", "label": "DPS", "detail": "", "tone": "plain", "estimated": false},
    {"value": "185", "label": "max craft", "detail": "", "tone": "better", "estimated": false}],
  "columns": [],
  "rows": [
    {"group": "stats", "label": "Fire rate", "value": "560", "to": "627 rpm",
     "estimated": false, "detail": "", "tone": "plain", "values": [], "to_values": [],
     "best": null, "best_to": null},
    {"group": "prices", "label": "Buy for", "value": "5,409 aUEC", "to": "",
     "estimated": false, "detail": "Cubby Area 18, Stanton", "tone": "price", "values": [],
     "to_values": [], "best": null, "best_to": null}],
  "notes": [], "build": "5.0.205",
  "prices": {"source": "UEX players", "updated": "2026-12-19", "stale": false},
  "footer": "Game data 5.0.205, prices from UEX players, 19 Dec", "partial": false
}
```

| key | |
|---|---|
| `kind` | `weapon`, `ship_weapon`, `armor`, `ship`, `component`, `ore`, `plant`, `commodity`, `mission`, `trade_route`, `scan`, `comparison`, `recipe`, `loot`, `terminal`, `reputation`, `item` |
| `tier` | `common`, `uncommon`, `rare`, `epic`, `legendary` or `""`: the colour of the name. Also write it out: on the right of the subtitle, or below it when `aside` is there |
| `nearest_to` | the name asked for, when the data only had something close. Must be shown: "Nearest match for “…”" |
| `figures` | at most two headline numbers, side by side with the label after the number. One with a `detail` has a line to itself: label left, number right, detail under it |
| `rows` | at most 12. Draw a line where `group` (`stats`, `sources`, `prices`) changes. `to` is what crafting from the best materials makes of `value`: "560 → 627 rpm". `detail` is small print under the value |
| `columns` | not empty in a comparison: the names, at most three. Also for a `terminal`: "You get" and "You pay". Each row then has one of `values` per column, `""` for none |
| `to_values` | in a comparison, what crafting makes of each of `values`, drawn as `to` is: "176 → 212". `""` for a column it does not change, empty when it changes none. The card is then as wide as one of three columns |
| `best`, `best_to` | in a comparison, the column whose value is the best, and the one whose crafted value is; `null` when two share it or neither way is better (crew, mass). Draw the best bold and the other values of that line quiet; `tone` still gives the colour |
| `tone` | `better` green, `price` amber, `old` red: a price too old to rely on. The words say it too |
| `estimated` | the number rests on a rule the game data does not confirm; `to` begins with `~`, a figure's label says "est.", and a note explains |
| `prices` | `null` without prices; `updated` is the day of the oldest one shown |
| `footer` | `build` and `prices` as a sentence |

## Comparisons

"Compare the Gladius and the Cutlass Black", "Skarnov or CQ7, stock and max crafted": a card
with a column for each, at most three.

- It comes from a `compare` lookup, or from two or more `item` lookups of one sort (two
  rifles, two ships, two shields) that the answer each names. A thing looked up and not
  named in the answer is not compared.
- The numbers are `compare`'s. `item` on each adds what crafting from the best materials
  makes of them, and where `compare` was not asked, the numbers too; `where_to_buy` on each
  adds the cheapest price that is not old, as "Buy for, aUEC"; an old one, when there is no
  other, has a `*` and a note. What the answer did not look
  up the card does, as below.
- The best of each line is bold. More is better, except for spool-up time, damage taken,
  the coldest temperature and the price; crew and mass have no best.

## What the card is about

One thing can have several cards. Which one is up depends on what was looked up and on what
the answer names, never on a number in it (but see reputation).

| card | when | has |
|---|---|---|
| the thing itself (`weapon`, `ship`, ...) | otherwise | its numbers, where it is had, what it costs |
| `recipe` | the answer names a material of its blueprint | each slot with its material, what that changes, the quality it comes in and where it is mined; what the best materials make of its numbers; who gives the blueprint |
| `loot` | `where_found` was looked up and `item` was not | the boxes and racks it is in, best odds first, with the places that have them. Places with the same box at the same odds are one line |
| `terminal` | `uex_commodity_prices` with a terminal | what it pays ("You get") and asks ("You pay") per SCU, highest first; a `*` and a note on an old price |
| `reputation` | `reputation` | the ranks with the reputation each starts at, the one the answer names in green as "Your rank", what a contract gives |

A recipe looks up where its materials are mined, and a terminal the rest of what it trades,
as below.

### The reputation estimate

The game data has the ranks, not the player's standing. Asked with the reputation screen in
view, the model reads the bar and says a number. When the answer names a rank and has exactly
one number between where that rank starts and where the next one does, the card shows it as
"your rep, est.", with what is missing to the next rank and how many contracts that is. It is
the one value on any card that is the model's: `estimated` is true, and a note says it was
read off the screen.

## Where it comes from

`rust/crates/gamehaild/src/card.rs` builds it from the results of the lookups the answer was
made from. The model writes none of it. Its words only decide which of several things looked
up is meant, and which of several shops was spoken of. What the data lacks is left out.

When something is missing (asked only where to buy a rifle, the card wants its numbers),
`cards.rs` looks it up itself over one session of its own: after the answer has begun, at most
8 seconds, never more than one session at a time, ended by the next question or a cancel. After
the next question nothing more is sent about the old card. It uses eight reading tools of
starorg-codex, and of those only what the module's `allowed_tools` has. Results are kept in
memory until the build changes, prices for ten minutes.

It knows starorg-codex's results; another game's server needs code there, as with [lab
pages](games.md#lab-pages).

## The page server

`rust/crates/gamehaild/src/obs.rs`, page in `assets/obs.html`. Its card is the one in
the game (`src/gamehail/ui/infocard.py`), measure for measure: change both. GET only, for `/answer`,
`/card`, `/all` and `/events`; the pages load nothing else. `/events` is a stream of
server-sent events, each the whole scene, so that a slow page skips ahead instead of falling
behind:

```text
data: {"page": "<version>", "scene": {"question", "answer", "done", "pinned", "card", "age"}}
data: {"page": "<version>", "scene": null}
```

Any web page in a browser on this machine can send requests to 127.0.0.1. They are refused
unless `Host` is this server, and when `Origin` or `Sec-Fetch-Site` name another site. There
are no CORS headers, the pages cannot be framed, and all text is inserted as text. Other
programs of any user on this machine can read the stream while it is on.

To look at the pages without asking anything:
`cargo run --example obs -- 47900 < events.jsonl`, with lines as `gamehaild events` prints them.

See [[ui]] ([ui](ui.md)) for the overlay.
