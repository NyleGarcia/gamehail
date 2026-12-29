---
title: Info cards and OBS pages
tags: [ui, obs, protocol]
updated: 2026-12-28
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
| `kind` | `weapon`, `ship_weapon`, `armor`, `ship`, `component`, `ore`, `plant`, `commodity`, `mission`, `trade`, `trade_route`, `trade_run`, `cargo`, `cargo_ships`, `scan`, `comparison`, `recipe`, `loot`, `terminal`, `reputation`, `shop`, `blueprint`, `travel`, `crime`, `place`, `site`, `item` |
| `tier` | `common`, `uncommon`, `rare`, `epic`, `legendary` or `""`: the colour of the name. Also write it out: on the right of the subtitle, or below it when `aside` is there |
| `nearest_to` | the name asked for, when the data only had something close. Must be shown: "Nearest match for “…”" |
| `figures` | at most two headline numbers, side by side with the label after the number. One with a `detail` has a line to itself: label left, number right, detail under it |
| `rows` | at most 12. Draw a line where `group` (`stats`, `sources`, `prices`, or another word) changes. `to` is what crafting from the best materials makes of `value`: "560 → 627 rpm". `detail` is small print under the value |
| `columns` | not empty in a comparison: the names, at most three. Also for a `terminal`: "You get" and "You pay", a `travel` timed for several drives: the drives, and a `site`'s loot: "Per slot" and "At least one". Each row then has one of `values` per column, `""` for none. Rows before the first that has `values` are no part of the table: draw them as on a card without columns, above it. In the table a row with a label alone (no `value`, no `values`) is a heading over the rows after it, drawn as the column names are, at the left; the first one stands in their line. A table with a heading is as wide as one of three columns |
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
  rifles, two ships, two shields) that the answer each names. With both in one turn it is
  `compare`'s, in its order. A thing looked up and not named in the answer is not compared;
  a word two of the names share ("rifle" of two rifles and a pistol) names none of them. A
  name that has no word of its own ("P8-AR Rifle" beside "P8-AR Rifle Magazine") is named
  where it is said whole and the longer name is not.
- The numbers are `compare`'s. `item` on each adds what crafting from the best materials
  makes of them, and where `compare` was not asked, the numbers too; `where_to_buy` on each
  adds the cheapest price that is not old, as "Buy for, aUEC"; an old one, when there is no
  other, has a `*` and a note. An old price as low as another is no better than it. What the answer did not look
  up the card does, as below.
- The best of each line is bold. More is better, except for spool-up time, damage taken,
  the coldest temperature and the price; crew and mass have no best.

## What the card is about

One thing can have several cards. Which one is up depends on what was looked up and on what
the answer names, never on a number in it (but see reputation).

| card | when | has |
|---|---|---|
| the thing itself (`weapon`, `ship`, ...) | otherwise | its numbers, where it is had, what it costs |
| `trade` | `contract` with one that takes things in return (Wikelo's); one that takes nothing is `mission` | "Wikelo trade" (the contractor's name), a line for each thing to bring with how many, then a line for each thing given; the reputation it gives and what is to be finished first. Over 12 lines, the things to bring give way and the last of them says how many more; the things given are always there. Names stay as the data has them, tidied: some are class names (`Argo Atls Geo Collector Grad03`). A given thing's `choice` is left out: the data does not say what it means |
| `mission` | `contract` with one that takes nothing, or `mission` with a contract or the broker's entry | the rank needed, how many earlier contracts are to be finished first (all of them), the buy-in, what it pays (the broker's reward, as the contract's is "calculated"), the reputation it gives, its chance of a blueprint, where it is offered. Of variants of one title by place, the one whose places the answer names; else what all of them need and give, all their places, and a note that they differ |
| `recipe` | the answer names two materials of its blueprint, or the one it has | each slot with its material, what that changes, the quality it comes in and where it is mined; what the best materials make of its numbers (also damage taken, temperature and a drive's top speed); who gives the blueprint: two of those with names players know, and how many more |
| `loot` | `where_found` was looked up and `item` and `where_to_buy` were not, and it does not grow | the boxes and racks it is in, best odds first, with the places that have them. Places with the same box at the same odds are one line; of a page of the places, "and more" instead of a count |
| `commodity` | `uex_commodity_prices` with a commodity | where it sells for most and is bought for least, per SCU, with the terminal; where the server says what a price has been there and it has moved, a line under it with its mean and "330 to 430" |
| `scan` | `scan_signature` with the number read; or without one and nothing else looked up (the rock IDs of an ore). With the ore looked up too it is the ore card's "Scanner" line, clusters beside it | with a number: the rock it is, how many, what it can hold, or the closest few. Without: one rock's signature with what 2 to 6 rocks read and what it can hold, or a line for each rock with 2 to 4 |
| `terminal` | `uex_commodity_prices` with a terminal | what it pays ("You get") and asks ("You pay") per SCU, highest first; a `*` and a note on an old price |
| `reputation` | `reputation` | the ranks with the reputation each starts at, the one the answer names in green as "Your rank", what a contract gives. Of a faction with several tracks, the one whose rank the answer names (a rank inside another named there is not named: "Contractor" in "Security Contractor"); of tracks that share that rank, the one whose faction it names; with no rank named, the one whose faction it names; none when that leaves none or several |
| `shop` | `where_to_buy` with a place and no item | what the answer names, cheapest first, with the shop when there are several, leaving room for four lines of what follows; then one shop's wares cheapest first, or the shops with how many things each sells. A place too wide to list (a planet) has the places in it with shops. What does not fit is counted in a note: "11 more shops here." |
| `blueprint` | `reward_pools` was the only lookup about the thing (with `item`, `how_to_obtain`, `where_to_buy` or `where_found` too it is that card); the blueprint asked for by name, else the one the answer names in full | the contracts that give it, in the words of the StarOrg Codex app: "Guaranteed" (always this one), "Pool, 1 of 7" (always one of a pool of 7), "Chance 30%" (and ", of a pool of 7" when it is one of several). Under it the odds for this one, the contract's chance times its share of the pool, where the data has both; best first. Contracts with the same title that give it alike are one line, with how many missions they are. None when no contract has a chance. Of a page of the pools a note says more pools may give it, and the card looks up the rest (50 pools). Whether the player owns it is not shown: only `reward_pools` and `how_to_obtain` can say, and the card does not look those up |
| `travel` | `travel` with a drive or a ship, in one system | the quantum time (an estimate) and the distance in Gm; the drive's top speed, spool up and cooldown. Timed for several drives (a lookup each, also over follow-ups), a column for each of the last three, the best bold. A distance alone has no card; the drive's fuel figure is left out, as it has no unit |
| `crime` | `law` with a crime that matches | felony or misdemeanour, the CrimeStat points and the late fine's multiplier; when several crimes match, a line each. Records of one crime are one line, their numbers a range. A controlled good alone has no card, nor have crimes without CrimeStat points or a late fine; how long a crime lasts is left out, as it has no unit |
| `place` | `planet` with a body or belt that is there | the body's type (with a `ground`, the layers or groups it was narrowed to: "Planet, granite 01 and granite 02 ground only"), its system; gravity as the data has it, with no unit as it gives none, and the temperature at ground level in °C; the day, the atmosphere (pressure in atm and the main gas, "None" at 0 atm); then a line each for ship, vehicle and hand mining, plants and pickups, and salvage, three names and how many more. Of spawn groups the highest share first; of a planet file's ground layers the thing on the most layers first, and a note says so. A ground that matches nothing has a note. The card looks up `uex_terminals` for a planet or moon (not a belt) and adds "Trading posts": three outposts, stations or cities with a terminal whose moon, else planet, is this body ("and more" of a page), not those that only have its name in theirs. A body not found has no card |
| `site` | `site` with one site, or with several and the answer naming one of them in full and no other (it then looks up that one by its map id) | its kind and size ("Large compound"), body and system; "Held by" the faction, red with the data's "hostile by default" only when `hostile` is true. Asked about loot (the answer says loot or components, or names one of its components): that and the position, then the ship component pools as a table, "Per slot" and "At least one" as whole percents, a heading for each pool ("S1 Uncommon, 6 slots"), the pool with the best odds first and its best first, as many as fit, and a note of how many more. Else the region with its biome, the cluster, the position and altitude as the data prints them, "Buildings" (the tiles of 20 m or more, no total), "Ship components" (the slots, and how many of each pool) and "Missions" (contracts that can send a player there, and their givers). Without loot data, the result's `lootNote` when it is one short sentence. A note says it is the StarOrg Lab map's, not this game's files, and when this game's build is another, both. No match has no card |
| `cargo` | `cargo` with a ship, and nothing else looked up about that ship (with `item` or `where_to_buy` too it is the ship's card, which has its cargo) | "Cargo hold", how many grids; the SCU as the figure ("0 SCU" and "Grids: None" for a ship without one), then a line for each kind of grid with how many of it. A grid is called by what its record's name adds to the ship's (`DRAK_Caterpillar_CargoGrid_Module_Walkway` is "Module Walkway"), and "Hold" when it adds nothing. Where the server says more (a newer starorg-codex): what one grid holds ("8 × 288 SCU", `scu`), the largest box it takes (`largestBoxScu`), and "Auto-load, est." for a full load (`fullLoad`: its time, how many boxes, the fee), with a note that it is the server's reading of the game's rules. The loading rules themselves are left out: the data gives their times no unit |
| `cargo_ships` | `cargo` without a ship | "Ships with 500 SCU or more" (`min_scu`), "Largest first"; how many there are as the figure, then a line each with its SCU, and a note of how many more |
| `trade_run` | `uex_trade_routes` with the hold of a ship known: `cargo` with a ship in the same turn, in whatever order; the ship of the cargo card or the run that was up; or `cargo` with a ship and nothing else while a route's card is up, which is then that route with this ship. A ship without a hold makes none | "Trade run" and the ship. One load is the smallest of the hold, what the origin has (`scu_origin`), what the destination takes (`scu_destination`) and what the `investment` asked for buys; a stock of 0 is taken as not reported. The route is the one the answer names both ends of, else the one whose load makes the most, which need not be the first. The profit of that load as the figure, "aUEC a run, 576 SCU"; what it is bought and sold for and the money the load costs; "Load" with what keeps it small ("1,050 of 4,608 SCU", "All HDMS-Lathan has") or "A full hold". The card looks up `uex_commodity_prices` for the commodity: a terminal's own row gives what it really has (`scu_buy`) and takes (`scu_sell`), which the route's two numbers do not, and the day of the older of the two prices, old or not. Where those rows have what the price has been (`price_buy_avg`, `price_buy_max`, `price_sell_avg`, `price_sell_min`: a newer starorg-codex), "Mean profit" and "Lowest profit" for the same load, each with its two prices, and a note that the figure is at the last prices reported and the mean is the one to expect: prices move with stock. With `travel` in that turn, "Quantum time, est." for the places it was asked for, which the card does not check against the route's |
| `place` | `uex_terminals` on its own, with rows | the place every row shares, as the data names it, else what was asked; "Terminals", or "Refinery terminals" with a `type`; the system when one. The count as the figure, then a line for each outpost, station or city with what its terminals are for ("commodity, fuel") and, when the name does not say it, the moon, planet or system it is at. At most 12 lines, and a note of how many more terminals. With a `planet` lookup of the same body in the turn it is that body's card |

A recipe looks up where its materials are mined (a few places, "and more" when the page
was not all of them), a terminal the next pages of what it trades, two at most, until
something it sells is among them, as below, and a blueprint the rest of its pools. Only the prices a card shows count for its old
price note and its day.

### The reputation estimate

The game data has the ranks, not the player's standing. Asked with the reputation screen in
view, the model reads the bar and says a number.

- The rank held is the one the answer names. A name inside another that is named at that
  place is not named ("Contractor" in "Sr. Contractor"); with two or more ranks named none is
  held, and there is no estimate.
- The estimate is the one number in the answer between where that rank starts and where the
  next one does ("1,650", "1 650", "1.6k", "1650.5", the same twice), and only when it is said
  as a standing: followed by "rep", "reputation" or "points", or by the end of a clause after
  "about", "around", "roughly", "at", "is" or "~". Nothing after it may make it something else
  (`%`, aUEC, "each", "per", "short", "more", "to go"), nor a word before it ("need",
  "another", "pays", "gives", "to"). "The first of 8 ranks", "pays 4,000 credits" and "today,
  2026" are no standing.

The card then shows it as "your rep, est.", with what is missing to the next rank and how
many contracts that is. It is the one value on any card that is the model's: `estimated` is
true, and a note says it was read off the screen.

## Where it comes from

`rust/crates/gamehaild/src/card.rs` builds it from the results of the lookups the answer was
made from. The model writes none of it. Its words only decide which of several things looked
up is meant, and which of several shops was spoken of. What the data lacks is left out.

When something is missing (asked only where to buy a rifle, the card wants its numbers),
`cards.rs` looks it up itself over one session of its own: after the answer has begun, at most
8 seconds, never more than one session at a time, ended by the next question or a cancel. After
the next question nothing more is sent about the old card. It uses ten reading tools of
starorg-codex, and of those only what the module's `allowed_tools` has. Results are kept in
memory until the build changes, prices and terminals (UEX's) for ten minutes.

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

To see the cards live results make, put each lookup in a folder as a file of its own,
`{"tool", "args", "result", "answer"?, "turn"?}` (`result` as the tool returned it, an object
or its JSON text), and run from `rust/`:
`GAMEHAIL_CARDS_IN=<dir> cargo test -p gamehaild --test cards cards_from_a_folder -- --ignored --nocapture`.
Files with the same `turn` are one turn's lookups, in the order of their names, and the last
one's `answer` is the answer; a file without `turn` is a turn of its own. It prints a line of
JSON for each turn: `{"turn", "subject", "wants", "card"}`, `subject` and `card` `null` when
there is none, or `{"turn", "error"}` when a result is not an object. Dates are left as they
are, so old prices show as old.

See [[ui]] ([ui](ui.md)) for the overlay.
