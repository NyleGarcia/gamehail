---
title: Stream Deck / OpenDeck plugin
tags: [deck, opendeck, ipc]
updated: 2026-12-23
---

# Stream Deck / OpenDeck plugin

A deck key is the better trigger for a game assistant: it needs no `input` group, and it
cannot collide with a keybind the game already owns. `dev.gamehail.sdPlugin` follows the
same shape as the OpenWave plugin — python, launched through a `run.sh` that scrubs
OpenDeck's AppImage environment, installed by copy into `~/.config/opendeck/plugins`.

```bash
make deck-install     # validates the manifest, then copies it in
make deck-validate    # manifest paths, icons, python, run.sh syntax
make icons            # regenerate the key art
```

## Actions

| Action | Behaviour |
|---|---|
| **Hold to Ask** | keyDown starts recording, keyUp sends the question. Settings pick the route: answer me, answer me with a screenshot, or answer me and the squad. |
| **Preset Question** | Sends text typed into the property inspector — no microphone. For the question you ask every session. |
| **Mute Speech** | Two-state key, reflects the daemon's actual mute state. |
| **Cancel** | Cuts the answer short and hides the overlay. |
| **Show Last Answer** | Puts the last answer back on the overlay, under the question as it was heard, and keeps it there. Press again to hide it; a new question replaces it. Two-state key: solid while pinned. Flashes an alert when nothing has been answered yet or the daemon is not running. |
| **Open Lab Page** | Opens the [lab.starorg.tools](https://lab.starorg.tools) page for what you just asked about — the ore finder on the map, a ship's loadout, an item's blueprint — in a small window. Flashes an alert when there is nothing to open; `plugin.log` says why. |
| **Status** | Shows what the daemon is doing, or `offline` when it is not running. |

Hold-to-talk works because a deck sends `keyDown` and `keyUp` as separate events, which
map straight onto the daemon's `press` / `release` — the same two calls the evdev
listener makes, so a deck key and a held hotkey take identical paths.

## The control socket

The daemon listens on a Unix socket (`$XDG_RUNTIME_DIR/gamehail.sock`), one JSON object
per line in each direction:

```json
{"cmd": "press",  "action": "ask_broadcast"}
{"cmd": "ask",    "text": "best price for laranite", "route": "ask_voice"}
{"cmd": "mute",   "on": true}
{"cmd": "show-last"}
{"cmd": "open-page"}
{"cmd": "status"}
```

`show-last` toggles, and replies with the state it left the overlay in:
`{"ok": true, "pinned": true, "has_answer": true, "state": "pinned"}`. The other states
are `hidden`, `no answer yet`, and `shown in the tray` (overlay disabled, so the answer
goes out as a notification and there is nothing to pin). `status` carries the same
`pinned` flag, which is what keeps the key's picture right.

`open-page` replies `{"ok": true, "url": "https://…", "name": "Aegis Gladius"}`, or
`{"ok": false, "error": "…"}` in words: nothing was looked up, the lab has no page for it,
the answer is still running, or the game has no lab. It is about the last question only: one
that looked nothing up has no page, rather than the page of the question before it. Which
page opens for what is in [Game modules](games.md#lab-pages). A lab site that does not answer
costs a press at most 5 s; the key waits for the reply in the background, so push-to-talk
keeps working meanwhile.

`gamehail ctl` is the same protocol from a shell, which makes any macro system a
trigger:

```bash
gamehail ctl press ask_voice
gamehail ctl release ask_voice
gamehail ctl ask --route ask_broadcast "eta to microtech"
gamehail ctl show-last
gamehail ctl open-page
gamehail ctl status --json
```

The plugin talks to the socket directly with the standard library (`ghdeck/client.py`)
rather than shelling out to the CLI: OpenDeck runs the plugin under its own interpreter
environment, which cannot see gamehail's venv.

## The lab window

By default the page opens as an app window (no tabs, no address bar) of the first installed
Chromium-family browser, in a browser profile of its own under `~/.cache/gamehail/lab-browser`.
Its own profile is what makes the size hold while your normal browser is open, and lets the
next press close the old window and open the new page: there is never more than one. The cost
is that lists you keep on the lab in your normal browser (owned blueprints, saved kits) are
not in it. The window belongs to the daemon and closes when the service restarts.

```toml
[lab]
width = 820
height = 900
command = ""     # e.g. "firefox --new-window" or "my-viewer --url={url}"
```

`command` replaces the browser. The link takes the place of `{url}`, or goes last, as one
argument; no shell is involved. gamehail does not close windows a custom command opened (it
may have handed the link to the browser you are using), so those add up. The same goes for
`xdg-open`, used when no Chromium-family browser is installed. Under systemd both start in a
scope of their own (`systemd-run --user --scope`), so a browser that a press started survives
a restart of the service.

## Failure behaviour

OpenDeck does not restart a plugin that dies — its keys just stop responding, with
nothing to say why — so every handler is wrapped and every failure logged to
`plugin.log`. When the daemon is not running the keys say `offline` instead of failing
silently, and the property inspectors show a warning.
