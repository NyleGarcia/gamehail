---
title: Tray and settings UI
tags: [ui, qt]
updated: 2026-12-25
---

# Tray and settings UI

`gamehail run` puts an icon in the system tray. The icon is the state — a moon on its orbit
in blue when ready, a microphone in green while listening, sound bars or three dots in
amber while working — and its tooltip carries the current status, so a
glance says whether it heard you. The menu shows which channels a question is answered on,
and offers show/hide last answer, stop speaking, mute, a fresh context (restarts the warm
`claude` session), move overlay, settings, and quit. `gamehail settings` opens the same
window without the daemon.

`gamehail ui` is the same overlay, tray and settings as a process of its own, for the Rust
engine. See [Attached to an engine](#attached-to-an-engine).

## The look

Always dark, whatever the desktop's theme: a spacecraft instrument panel at night.
Near-black blue surfaces, thin edges, one cool accent, and a colour per state that never
appears without its glyph or word. The space part is quiet: the windows have a fixed star
field over the lit edge of a planet, drawn once per window size, and the overlay has a
satellite on its top edge with the arc it has just come round. It is an original look; it
borrows nothing from any game's interface. Fonts and text sizes are the desktop's own.

`ui/theme.py` holds every colour and measure, and the overlay, the windows and the tray use
nothing else. `theme.apply` sets the Fusion style, a palette and a stylesheet covering each
control in each state; sizes in it follow the application font. The few arrows and ticks
are SVGs in `ui/icons/`.

| Token | Value | For |
|---|---|---|
| `VOID` | `#060a14` | window background, text on the accent |
| `WELL` | `#070c17` | fields, lists |
| `PANEL` | `#080d18` | the overlay, tray icon, planet |
| `CARD` | `#0e1626` | groups of settings, menus |
| `RAISED`, `RAISED_HOVER` | `#18243a`, `#21314d` | buttons, popups, tooltips |
| `SELECTED` | `#1b3f63` | current tab, row or menu entry |
| `LINE` | `#24324a` | decorative edges |
| `EDGE` | `#5d7596` | outlines of controls |
| `TEXT` | `#eef3fb` | text |
| `QUIET` | `#b9c6da` | labels, notes, the question |
| `OFF` | `#7a8aa3` | disabled |
| `ACCENT` | `#7cc8ff` | answers, focus, the main button |
| `AMBER` | `#ffc45c` | working |
| `GREEN` | `#7fe3a1` | listening |
| `RED` | `#ff9a90` | faults |
| `XS S M L XL` | 4 8 12 16 24 px | spacing |
| `RADIUS_CONTROL`, `RADIUS_PANEL` | 4, 8 px | corners |
| `NOTE_SCALE` | 0.9 × the desktop font | notes, column headings |
| `OVERLAY_LABEL_STEP`, `_MIN` | `font_size` − 2, at least 11 px | the question, tags |
| `MIN_OPACITY` | 0.8 | least background opacity the settings offer |

`tests/test_ui_theme.py` computes the contrast. Overlay on its panel at the default
opacity, over a white scene (the worst case): text 14.6:1, question 9.4:1, state colours
8.0 to 10.4:1. At 80% opacity: 9.8, 6.3 and 5.3 to 6.9:1. The slider used to go down to
70%, where the labels fall to 3.6:1; a lower value set in the config is still kept. In the
windows, text is at least 9.7:1, labels 5.3:1, control outlines and disabled text 3:1.

Two things are drawn by the desktop and keep its colours: title bars, and on Plasma the
tray menu, which the panel renders itself from the entries it is sent.

## The overlay

Read top to bottom: a glyph for the state, the question *as it was heard*, the answer.
The question is there because a misheard question is the commonest reason for a wrong
answer. Each state has its own glyph and colour:

| State | Glyph | Colour | Text |
|---|---|---|---|
| listening | microphone | green | "Listening", with the live microphone level |
| no sound | struck-through microphone | red | "No sound from the mic", key still held |
| transcribing | sound bars | amber | "Transcribing" |
| thinking | three dots | amber | question, then "Thinking…", after 2 s with the seconds |
| answer | speech bubble | blue | question, then the answer as it streams |
| last answer | pin | blue | whole question, answer, "last answer" |
| problem | warning triangle | red | what went wrong, or the question and the backend's error |

A note on the right says "to squad" or "with screenshot" from the key press until the
answer is gone. A question longer than two lines is cut short, except in the last-answer
view. A preset question arrives without its text, so its answer has no heading.

Pressing the key does not stop an answer that is still streaming. "Listening" keeps the
box while the key is down and the old answer collects behind it. If that answer is still
running when the key goes up, the new question is dropped, and the old answer comes back
within a second.

The box is as tall as its text and resizes with every streamed chunk, up to two thirds of
the screen. `Panel.fit` in `overlay.py` measures and places the labels itself: a `QLayout`
sizes a wrapped label for its preferred width, not the real one, and only after the next
event-loop pass, so the window was always one text behind.

`opacity` fades only the background; the text stays solid.

### The info card

When an answer is about one thing, or compares a few, a card with its numbers opens under the
box: what it is, one or two headline numbers, the rest in lines, and where the data is from.
The engine makes it ([[cards]], [cards](cards.md)), so the Python daemon has none.
`ui/infocard.py` draws it, with the measures and colours of the page for OBS;
`tests/test_ui_infocard.py` compares the two.

- It is there while the answer is: while it streams, until it hides, and with Show Last
  Answer. "Listening" takes it away. When the engine finds out more, it is redrawn in place.
- The name has the colour of the rarity (`TIERS` in `theme.py`), which is also written out. A
  thing without one has a white name under a blue line.
- It is 23 times the text size wide (345 px at 15), 28 for three things side by side, and never
  wider than the box.
- With too little room it loses lines, each time the last of the longest group, then the notes,
  then the source, and says how many are missing. With no room for the name and the headline
  numbers it does not open.
- A right-click on the card hides the card alone, until the next answer. A right-click on the
  box hides both. The box is what you drag; the card goes along.
- *Show an info card…* on the Overlay tab (`[overlay] card`) turns it off. That applies on save, without a restart.

The card is a second window, a popup of the box, because a Wayland client cannot place its own
windows or learn where they are. The compositor places a popup relative to its parent: under
it, above it if the card fits only there, shortened if it fits in neither place. One window for
both could not tell when to open upwards. It would also change size with every card, and KWin
6.8 grows a window about its middle, so the answer would jump. This way the remembered position
is that of the box, with a card or without. The popup never takes the keyboard and lies over a
fullscreen game, with no KWin rule of its own.

Qt has no public API for such a placement. The card sets the `_q_waylandPopup…` window
properties of Qt's Wayland plugin; without them it still opens under the box, but does not
avoid the edge of the screen. On X11 the card places itself by the same rules.

To check the placement without a window on the desktop, run the overlay in a KWin of its own
(`dbus-run-session kwin_wayland --virtual`) and read the windows' places with a KWin script.

Two things move, each on a timer that runs only for as long as its state is up. An idle
overlay, or one showing an answer, has no timer but the one that hides it.

- *The level* (`LevelBars`, every 45 ms while listening). `Recorder.level` is the peak of
  the latest audio block, falling off with a 60 ms half-life; the audio callback computes it
  and the overlay reads it, with no lock between them. The bars show it in decibels, a
  second of it. They use what room the line has and are left out when it has none. Under
  0.0001 of full scale (-80 dB) for 2.5 s is a muted or wrong device, and is said in words;
  so is a microphone that has not opened after 2.5 s. A quiet room is well above that, but a
  noise gate that cuts to nothing is not, which is what the 2.5 s are for: time to think
  before speaking. Once a voice (0.01) has come through, that recording is never called
  silent. A gated microphone held longer without a word still is, until the first one.
- *The seconds* (once a second while thinking), counted from the question.

## Settings window

**Audio tab**

- *Microphone* — every capture device the engine can record from: PortAudio's names in the
  Python daemon, PipeWire's in `gamehaild`. One saved under the other engine shows as "not
  connected" and has to be picked again. **Test** records 3 seconds and shows the level and what Whisper actually heard, which separates "wrong device" from
  "model mis-heard me".
- *Where answers are spoken* — one row per channel: on/off, output (by its desktop name;
  the PipeWire node name is what is saved, and can be typed), volume, voice, and *Name in
  mixer*, the `application.name` the stream carries. **Test** speaks through that row's
  settings before you save them. The voice opens the voice list.
- *Which channels each way of asking uses* — the route grid: *Ask* is `ask_voice`, *Ask
  with a screenshot* is `ask_screen`, *Ask for the squad* is `ask_broadcast`. Tick `squad`
  and that key answers over voice comms. The bound keys are listed only while hotkeys are
  on.
- *Speech* — default voice, speed (saved as `length_scale`, its inverse) and loudness
  limit. The window says so when every channel has its own voice and the default is never
  heard. **Get voices…** downloads the Kokoro set (same as `gamehail get-kokoro`) or single
  piper voices.

**The voice list** (`ui/voicepicker.py`) opens from the default voice and from each
channel. It shows name, accent and gender for every Kokoro and piper voice, in two groups,
and searches all of them ("british male"). The play button, or Space, plays a sample;
another one stops the first, and so does closing the list. Enter chooses. piper's files do
not say who is speaking, so the gender comes from a short table in the module and stays
empty for a voice it does not know.

Samples and **Preview** play on the user's own channel, at its volume, even when choosing
for the squad. `own_output` picks the channel: not one that plays on the chat mix, is named
`squad` or is only used by *Ask for the squad*, and not one that shares an output with such
a channel. With none left it takes the desktop's default output, and if that is what voice
chat hears it plays nothing and says so. What it cannot see is routing done elsewhere, such
as a mixer that sends your own mix on to the voice app. A channel's **Test** button is the
exception on purpose in the Python daemon: it proves that channel works, so the squad hears
that one. In `gamehail ui` nothing in this window reaches voice chat: testing such a channel
speaks its voice at its volume on your own output, and the window says so and names the
command that tests it for real (`gamehail say --channel squad test`). While an engine runs,
samples use the Kokoro model it has loaded; an attached window has the engine make them.

**Assistant tab** — game, model, effort, session mode, screenshots and hotkeys. A game
module can set its own `model` and `effort`, and those win: the window names the values and
the file to change them in, and disables the two boxes when that game is picked by name.
They always show *your* values, never the module's, so saving does not copy a module's
effort into your config.

**Advanced tab** (`ui/advancedtab.py`) — what you add for one game, on top of its built-in
prompt. The game is the one chosen on the Assistant tab, and the tab names it.

- *Your instructions* — free text, up to 4000 characters.
- *Words it mishears* and *How to say things* — rows of heard → meant and written → spoken.
  Enter goes to the next field and starts a new row at the end, the arrow keys go up and down,
  Ctrl+Delete removes a row. A row with an empty side, or a word that is there already, is
  marked, left out when saving and named by the window; it stays on screen to be finished.
- *Knowledge folder* — a folder of your notes, how many files in it can be used, and why others
  are skipped. The window counts them itself, by the engine's rules, on a thread; it looks again
  when it gets the focus back. The tick decides whether an answer that others hear may use them.
- *Try it* — answers a typed question silently with everything on the tab, saved or not. It
  shows the question as understood, the answer, how the voice would say it if that differs, the
  lookups, the notes that were opened and the time. Cancel or Esc stops it, and so does closing
  the window or changing the game. With no engine on the socket, or one that is too old, it says
  so. `gamehail settings` by itself asks Claude from its own process.
- *Built-in prompt* — read-only, with your additions after it as they would be sent. Without an
  engine it shows the game's own file. *Clear my additions…* asks, empties the tab for this game,
  and counts once saved.

What these settings do is in [games](games.md#your-own-additions). Only settings that were
changed are written, for the games they were changed for. Changes for several games can wait side
by side: another game on the Assistant tab does not drop them, and the tab names what is unsaved.

**Overlay tab** — on/off, text size, width, background opacity and hide delay (0 is
never), with a preview of the real overlay over a bright and a dark scene. The corner is offered on X11 only,
see [Moving the overlay](#moving-the-overlay).

*Stream with OBS*, on the same tab, switches the pages on (`[obs]`), limits them to answers the
squad heard, and has their URLs to copy with the size each is made for. The URLs are the engine's
own (`Status.obs`), so another port in the file shows after saving. When the pages cannot be
served, the reason is there in red. See [cards](cards.md#showing-it-in-obs).

Audio and overlay changes apply on save, model and effort with the next context. Overlay
on/off, hotkeys on/off and the session mode are read at startup, and the window asks for a
restart when one of them changed. A configured microphone or voice that is missing right
now stays selected and marked, so saving does not replace it.

Closing the window with unsaved changes on any tab asks whether to save, discard or keep
editing. Quitting gamehail, or stopping its service, does not ask: a window that refuses to close
would hold up the exit until systemd kills it.

## Where settings are written

The window writes to `config.local.toml`, loaded *after* `config.toml` and after its
profile table. A TOML round-trip through a writer drops every comment in the file, so
the hand-written config is never rewritten — the UI's choices simply layer on top of it.
Delete `config.local.toml` to fall back to the file you wrote by hand.

After writing, the window has the engine read the files again (`reload`), and the engine's
answer says what needs a restart. With no engine running the files are still saved, and the
window says that they apply when it starts.

## Attached to an engine

`gamehail ui` runs on whatever engine owns the control socket (`--socket`, `GAMEHAIL_SOCKET`,
or the usual path). It loads no speech, audio or model code: 63 MB of memory at rest, 85 MB once
the settings were opened, and about 0.1% of a core when idle. Opening *Get voices…* adds numpy to that.

The windows are the same classes in both cases. They ask an `EngineClient`
(`engine_client.py`), which is the pipeline in the same process (`LocalEngine`), a socket
(`SocketEngine`), or nothing (`NoEngine`, for `gamehail settings` by itself).

| What happens | What you see |
|---|---|
| The engine is not running | Tray: "The engine is not running; waiting for it". It keeps trying, at most 5 s apart. Entries that need the engine are greyed out. |
| It stops or restarts mid-question | The overlay goes away instead of sitting on "Listening". A finished answer stays for its normal time. |
| It comes back mid-question | The question is shown again, and the answer when it comes. |
| It is there but does not answer | Tray: "The engine is not answering". While a question is up, a silent engine is asked for a sign of life every 5 s. |
| A menu entry did not work | A notification with the reason. |
| The Python daemon owns the socket | It has its own overlay and tray. A notification says so and `gamehail ui` ends, exit code 0. |

Every request runs on a thread beside the window (`ui/jobs.py`), so a slow engine never
freezes the overlay, the menu or the settings.

*Quit gamehail* in the tray ends the engine too; stopping the process (`systemctl --user stop
gamehail-ui`) ends only the UI. Keyboard and joystick hotkeys are read by the UI while it is
attached, and follow the settings without a restart. Turning the overlay itself on or off
needs a restart of `gamehail ui`.

`scripts/gamehail-ui.service` is the unit; it is started by `rust/gamehaild.service`.
`scripts/use-engine.sh` installs both and switches between the engines.

## Threading

Widgets only ever move on the Qt thread. Worker threads put `(kind, payload)` tuples on
a queue; a single `Dispatcher` polls it every 50ms and feeds both the overlay and the
tray. Attached, the thread that puts them there reads the engine's event stream. See
[[architecture]].

## Showing the last answer again

The overlay hides `[overlay] hide_after_s` seconds after an answer. The deck's **Show
Last Answer** key, or `gamehail ctl show-last`, brings the last finished answer back with
no hide timer, under the whole question. The same command hides
it. A new question, a cancel or **Move overlay…** also ends the pin. Before the first
answer it says there is none yet and hides itself after 4 seconds. See [the deck
notes](deck.md) for the reply format.

## Moving the overlay

Drag it with the left mouse button. To get it on screen without asking a question:
tray -> **Move overlay…**, the button in the Overlay tab, or `gamehail ctl move-overlay` (shows it for 45s).
It goes a few seconds after you drop it, or at once when you ask for it again. A
right-click hides the overlay at any time, an answer included.

A Wayland client cannot place its own window or read where it ended up, so the drag is
handed to the compositor and the KWin rule from `scripts/install-kwin-rule.sh`
(`positionrule=4`, remember) is what keeps the spot between shows and restarts. Without
that rule KWin re-places the overlay every time it appears. `[overlay] corner` and
`margin` only take effect on X11, and only until the overlay is dragged.

KWin 6.8 remembers a dragged place only until its rules are read again or you log out, so
after each drag gamehail writes the places into the rules itself (`ui/kwinplace.py`).

The info card moves with the box, unless Settings, Overlay, Info card says "In its own
place" (`[overlay] card_place = "own"`). It is then a window with a KWin rule of its own, and
**Show and drag into place** shows both, each to be dragged by itself; right-click either to
finish. That window has one fixed size, masked to the card, since KWin would shift it with
every change of height. Run `scripts/install-kwin-rule.sh` again after updating from a version
without this.
