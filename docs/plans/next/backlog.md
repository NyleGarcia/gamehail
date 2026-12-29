---
title: Next
tags: [plans]
updated: 2026-12-28
---

# Next

- Wake word instead of push-to-talk (openWakeWord)
- **VoiceAttack integration.** VoiceAttack is the Windows voice-command tool a lot of
  sim/HOTAS players already have bound into their game (often via Proton). Two shapes
  worth comparing: (a) a VoiceAttack plugin (C#, VoiceAttack's plugin API) that calls
  gamehail's control socket the same way the OpenDeck plugin does — VoiceAttack owns
  the wake phrase and hold-to-talk, gamehail owns the answer; or (b) gamehail listens
  for VoiceAttack's own recognized-command events instead of running its own hotkey/STT
  path, so a phrase already spoken to VoiceAttack can also reach gamehail. (a) is
  probably simpler and keeps the two tools decoupled — VoiceAttack triggers, gamehail
  answers — rather than needing gamehail to speak VoiceAttack's format. Needs a Windows
  box (or Proton/Wine) to prototype against; nothing here yet.
- Finish an MCP server for one of the placeholder games (elite-dangerous's Journal
  files are the shortest path — line-delimited JSON under the Proton prefix)
- Detect games by focused window class as well as process name
- Answer history pane in the overlay

## Mining and data cards (agreed 2026-12-25)

Builds on the info cards ([cards](../../cards.md)): in the game and as OBS sources.

- Done 2026-12-26: comparisons with crafted values, best of each line and prices; recipe,
  loot, terminal and reputation cards
- Still open from the same round: shop stock at a place (`where_to_buy` with `place`),
  which missions drop a blueprint (`reward_pools`), travel time (`travel`), crimes (`law`),
  top N of a kind by a stat (needs a filter on the server)
- Done 2026-12-28: a rock's signature asked for by ore is a card of its own, with what 2 to
  6 rocks read; several rocks or the whole table are a line each with 2 to 4
- Signature sheet: still open is pinning it
- Ore card: add break difficulty (resistance, instability, optimal window) from the
  `mining` dataset's `mineableElements`
- Refining methods, ranked by yield, cost and speed (`refine`)
- What to mine here: a body's ores ranked by price (`planet`, `uex_commodity_prices`)
- Done 2026-12-28: a ship's hold (`cargo`), the ships that hold so much, a trade run sized to
  a ship's hold
- Done 2026-12-28: a run's profit at the mean and the worst prices beside the last one
  reported, and a commodity's mean price with its range ("Sells for, mean", "330 to 430")
- starorg-codex: release the `uex_commodity_prices` change that passes `_min`, `_avg` and
  `_max` on; until then both cards have the last price only
- A window for trading was built and dropped (2026-12-28): cards are the place for this
- Trade run: its trip looked up by the card itself (`travel` between the route's two
  terminals), and what it makes an hour; shopping list for a craft
- Hauling contracts: the game data has neither the cargo nor the pay (`payout` is
  "calculated"), so their card says no more than any contract's
- Rock value from a screenshot: needs real scan screenshots first
- Scan questions sometimes call `scan_signature` without the number, which returns the
  whole table instead of the match; make the prompt pass it
