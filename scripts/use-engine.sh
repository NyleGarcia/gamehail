#!/usr/bin/env bash
# Choose which engine answers: the Rust one (gamehaild, with `gamehail ui` beside it) or the
# Python daemon (one process that does everything). Both use the same config files and the
# same control socket, so the deck keys work either way.
#
#   scripts/use-engine.sh status    what is installed, running and answering; changes nothing
#   scripts/use-engine.sh rust      install or update gamehaild and switch to it
#   scripts/use-engine.sh python    switch back
#
# A switch is checked by asking the new engine for its status on the control socket. If it
# does not answer, cannot load its speech models, or its overlay and tray do not stay up,
# every file is put back and the engine that ran before is started again. Exit status: 0 switched, 1 not switched (and put
# back), 2 not switched and the engine before it did not come back either.
#
# It writes only these, and only when they differ, and says so each time:
#   ~/.local/lib/gamehail/gamehaild, ~/.local/lib/gamehail/espeak-ng-data/
#   ~/.config/systemd/user/{gamehaild,gamehail-ui}.service
#   ~/.config/systemd/user/gamehail.service   (only if there is none)
# Starting at login follows the switch: it stays on if it was on, off if it was off.
set -uo pipefail

REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
UNITS=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
LIB=${GAMEHAIL_LIB:-$HOME/.local/lib/gamehail}
TARGET=${CARGO_TARGET_DIR:-$REPO/rust/target}/release
SOCKET=${GAMEHAIL_SOCKET:-${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/gamehail.sock}
ANSWER_S=${GAMEHAIL_SWITCH_TIMEOUT:-90}  # until the speech models are loaded
UI_S=${GAMEHAIL_UI_SETTLE:-6}            # a UI that cannot start has restarted by then

say() { printf '%s\n' "$*"; }
die() { printf 'use-engine: %s\n' "$*" >&2; exit 1; }
sc() { systemctl --user "$@"; }

prop() { sc show "$1" -p "$2" --value 2>/dev/null; }
active() { case $(prop "$1" ActiveState) in active|activating|reloading) ;; *) false ;; esac; }
enabled() { [ "$(sc is-enabled "$1" 2>/dev/null)" = enabled ]; }

# Which engine is on the socket: "rust", "python", or nothing. $1 is the most to wait, in s.
# The Rust engine answers before it can hear or speak, and then says so: "rust, loading its
# speech models" or "rust, but speech-to-text failed: why". (Python loads before it answers.)
answering() {
  python3 -I - "$SOCKET" "${1:-5}" <<'PY' 2>/dev/null
import json, socket, sys
with socket.socket(socket.AF_UNIX) as s:
    s.settimeout(float(sys.argv[2]))
    s.connect(sys.argv[1])
    s.sendall(b'{"cmd": "status"}\n')
    reply = json.loads(s.makefile().readline())
if reply.get("ok"):
    said = "rust" if reply.get("engine") == "gamehaild" else "python"
    warmup = reply.get("warmup") or {}  # an older gamehaild has none
    parts = [(name, warmup.get(key)) for key, name in (("stt", "speech-to-text"), ("tts", "speech"))]
    failed = [f"{name} {state}" for name, state in parts if state and state.startswith("failed")]
    if failed:
        said += ", but " + " and ".join(failed)
    elif any(state == "loading" for _, state in parts):
        said += ", loading its speech models"
    print(" ".join(said.split()))
PY
}

# -- status -------------------------------------------------------------------------------

status() {
  local unit state login now
  for unit in gamehail gamehaild gamehail-ui; do
    if [ "$(prop $unit LoadState)" != loaded ]; then
      state="not installed"
    else
      state=$(prop $unit ActiveState)
      [ "$state" = failed ] && state="failed ($(prop $unit Result))"
      login=$(sc is-enabled $unit 2>/dev/null)
      [ $unit = gamehail-ui ] || state="$state, at login: ${login:-unknown}"
    fi
    printf '%-22s %s\n' "$unit.service" "$state"
  done
  now=$(answering)
  printf '%-22s %s\n' "answering" "${now:-nothing} ($SOCKET)"
  if [ -x "$LIB/gamehaild" ]; then state=$LIB/gamehaild; else state="not installed"; fi
  printf '%-22s %s\n' "gamehaild binary" "$state"
}

# -- files, each kept so that it can be put back --------------------------------------------

KEPT=""       # directory with what was replaced
TOUCHED=()    # destinations, in order

put() {  # SOURCE DESTINATION: a file or a directory, replaced in one rename
  local src=$1 dst=$2 n=${#TOUCHED[@]}
  diff -rq "$src" "$dst" >/dev/null 2>&1 && return 0
  mkdir -p "$(dirname "$dst")" && rm -rf "$dst.new" && cp -r "$src" "$dst.new" || return 1
  if [ -e "$dst" ]; then
    say "  update   $dst"
    cp -a "$dst" "$KEPT/$n" || return 1
  else
    say "  install  $dst"
  fi
  TOUCHED+=("$dst")
  if [ -d "$dst" ]; then rm -rf "$dst" || return 1; fi  # rename cannot replace a directory
  mv "$dst.new" "$dst"
}

put_back() {
  local n dst
  for ((n = ${#TOUCHED[@]} - 1; n >= 0; n--)); do
    dst=${TOUCHED[n]}
    if [ -e "$KEPT/$n" ]; then
      say "  restore  $dst"
      rm -rf "$dst.new" && cp -a "$KEPT/$n" "$dst.new" || continue
      if [ -d "$dst" ]; then rm -rf "$dst"; fi
      mv "$dst.new" "$dst"
    else
      say "  remove   $dst"
      rm -rf "$dst"
    fi
  done
}

unit() {  # SOURCE: a unit file for this checkout and this home
  sed -e "s#%h/git/gamehail#$REPO#g" -e "s#%h/.local/lib/gamehail#$LIB#g" \
    "$1" > "$KEPT/new.service" &&
    put "$KEPT/new.service" "$UNITS/$(basename "$1")"
}

install_rust() {
  unit "$REPO/rust/gamehaild.service" && unit "$REPO/scripts/gamehail-ui.service" &&
    put "$ESPEAK" "$LIB/espeak-ng-data" && put "$TARGET/gamehaild" "$LIB/gamehaild"
}

install_python() {
  [ -e "$UNITS/gamehail.service" ] || unit "$REPO/scripts/gamehail.service"
}

# -- starting and checking ------------------------------------------------------------------

run() { say "  systemctl --user $*"; sc "$@"; }

# Whether $1 (an engine) answers, with its speech models loaded, before the time is up. Stops
# waiting when it has given up.
comes_up() {
  local engine=$1 unit=gamehail end=$((SECONDS + ANSWER_S)) now=""
  [ "$engine" = rust ] && unit=gamehaild
  while [ $SECONDS -lt $end ]; do
    if ! active $unit || [ "$(prop $unit NRestarts)" -gt 0 ] 2>/dev/null; then
      say "  $unit.service is not staying up (see: journalctl --user -u $unit -n 30)"
      return 1
    fi
    now=$(answering)
    case $now in
      "$engine") return 0 ;;
      "$engine, but "*) say "  $now"; return 1 ;;
    esac
    sleep 0.3
  done
  say "  not ready on $SOCKET within $ANSWER_S s; answering: ${now:-nothing}"
  return 1
}

# The UI has to stay up for a moment, or have ended well: with the overlay and the tray both
# switched off in the config there is nothing for it to show.
ui_stays() {
  local end=$((SECONDS + UI_S)) state
  while :; do
    state=$(prop gamehail-ui ActiveState)
    if [ "$(prop gamehail-ui NRestarts)" -gt 0 ] 2>/dev/null || [ "$state" = failed ]; then
      say "  gamehail-ui.service is not staying up (see: journalctl --user -u gamehail-ui -n 30)"
      return 1
    fi
    if [ "$state" = inactive ]; then
      say "  note: gamehail-ui.service has ended by itself, so there is no overlay or tray icon"
      return 0
    fi
    [ $SECONDS -ge $end ] && return 0
    sleep 0.3
  done
}

stop_all() {
  local unit up=()
  for unit in gamehail gamehaild gamehail-ui; do active $unit && up+=("$unit"); done
  [ ${#up[@]} -eq 0 ] || run stop "${up[@]}"
}

start() {  # rust | python
  if [ "$1" = rust ]; then
    # A unit that failed before would be refused, or counted as restarting now.
    sc reset-failed gamehaild gamehail-ui 2>/dev/null
    # Asked again at the end: it may have crashed while the UI was being watched.
    run start gamehaild && comes_up rust && ui_stays && comes_up rust
  else
    sc reset-failed gamehail 2>/dev/null
    run start gamehail && comes_up python
  fi
}

BEFORE=""        # rust, python or nothing: what ran
LOGIN=""         # the unit that starts at login, if one does
SWITCHING=""
STOPPED=""       # set once anything has been stopped

go_back() {
  trap '' INT TERM HUP  # one Ctrl-C is enough to say so
  SWITCHING=""
  say "going back:"
  [ -z "$STOPPED" ] || stop_all
  put_back
  [ ${#TOUCHED[@]} -eq 0 ] || run daemon-reload
  if [ -z "$STOPPED" ]; then
    say "nothing had been stopped, and nothing has changed"
    exit 1
  fi
  if [ -z "$BEFORE" ]; then
    say "nothing was running before, so nothing is started"
    exit 1
  fi
  if start "$BEFORE"; then
    say "the $BEFORE engine is running again; nothing has changed"
    exit 1
  fi
  say "THE $BEFORE ENGINE DID NOT COME BACK. Try: scripts/use-engine.sh $BEFORE"
  exit 2
}

switch_to() {
  local to=$1 from unit new=gamehail old=gamehaild
  [ "$to" = rust ] && new=gamehaild old=gamehail

  # Everything that can be known to be wrong is found out before anything is touched.
  case "$REPO$LIB$UNITS" in *[[:space:]%\#\&\\]*)
    die "cannot write unit files for a path with spaces or % # & \\: $REPO" ;; esac
  if [ "$to" = rust ]; then
    [ -x "$TARGET/gamehaild" ] ||
      die "no $TARGET/gamehaild. Build it first (some minutes): cd $REPO/rust && cargo build --release -p gamehaild"
    ESPEAK=$(ls -dt "$TARGET"/build/espeak-rs-sys-*/out/share/espeak-ng-data 2>/dev/null | head -1)
    [ -f "$ESPEAK/phontab" ] || die "no espeak-ng-data under $TARGET/build; build gamehaild again"
    "$TARGET/gamehaild" --version >/dev/null || die "$TARGET/gamehaild does not run"
    "$REPO/.venv/bin/python" -c 'import gamehail.ui.app, gamehail.engine_client' 2>/dev/null ||
      die "$REPO/.venv has no working \`gamehail ui\`. Run: cd $REPO && uv sync"
    if [ -n "$(find "$REPO"/rust/crates -name '*.rs' -newer "$TARGET/gamehaild" -print -quit)" ]; then
      say "note: the Rust sources are newer than the binary being installed"
    fi
  elif [ ! -e "$UNITS/gamehail.service" ]; then
    [ -x "$REPO/.venv/bin/gamehail" ] || die "no $REPO/.venv/bin/gamehail. Run: cd $REPO && uv sync"
  fi
  sc show-environment >/dev/null 2>&1 || die "systemd's user manager is not answering"

  if active gamehaild; then BEFORE=rust; elif active gamehail; then BEFORE=python; fi
  from=$(answering)
  if [ -n "$from" ] && [ -z "$BEFORE" ]; then
    die "a gamehail that systemd did not start is on $SOCKET. Stop that one first"
  fi
  for unit in gamehail gamehaild; do enabled $unit && LOGIN=$unit; done

  KEPT=$(mktemp -d) || die "no temporary directory"
  trap 'rm -rf "$KEPT"' EXIT
  trap '[ -z "$SWITCHING" ] || { say "interrupted"; go_back; }; exit 1' INT TERM HUP
  SWITCHING=1

  say "switching from ${BEFORE:-nothing} to $to:"
  "install_$to" || { say "  could not install"; go_back; }
  [ ${#TOUCHED[@]} -eq 0 ] || run daemon-reload || go_back
  if [ "$to" = "$BEFORE" ] && [ ${#TOUCHED[@]} -eq 0 ] && [ "$from" = "$to" ] &&
     { [ "$to" = python ] || active gamehail-ui; }; then
    say "the $to engine is already running and up to date"
  else
    STOPPED=1
    stop_all
    start "$to" || go_back
  fi
  if [ "$LOGIN" = "$old" ]; then
    # Last, so that going back never has to undo it.
    run enable "$new" && run disable "$old" ||
      say "warning: could not change which engine starts at login; see \`systemctl --user status $new\`"
  fi
  SWITCHING=""
  say "the $to engine is answering on $SOCKET"
  [ -n "$LOGIN" ] || say "no engine starts at login (as before); to have it so: systemctl --user enable $new"
  if [ "$to" = rust ]; then say "to go back: $REPO/scripts/use-engine.sh python"; fi
}

case ${1-} in
  status) status ;;
  rust|python) switch_to "$1" ;;
  *) sed -n '2,/^set /{/^set /d;s/^# \{0,1\}//;p}' "${BASH_SOURCE[0]}"; exit 64 ;;
esac
