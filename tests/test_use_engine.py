"""scripts/use-engine.sh, with a pretend systemd, home and checkout.

The pretend systemctl starts what the installed unit files say, so a wrong path in one fails
here. The programs in them are stand-ins that only answer `status` on a private socket.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parent.parent

SYSTEMCTL = f'''#!{sys.executable} -I
import json, os, signal, subprocess, sys, time
from pathlib import Path

HOME = Path(os.environ["HOME"])
UNITS = HOME / ".config/systemd/user"
STATE = HOME / "systemd"
args = sys.argv[1:]
assert args.pop(0) == "--user"
with open(HOME / "systemctl.log", "a") as log:
    log.write(" ".join(args) + "\\n")

def pid(unit):
    try:
        return int((STATE / f"{{unit}}.pid").read_text())
    except FileNotFoundError:
        return None

def alive(unit):
    n = pid(unit)
    try:
        return n is not None and Path(f"/proc/{{n}}/stat").read_text().split()[2] != "Z"
    except FileNotFoundError:
        return False

def code(unit):
    try:
        return int((STATE / f"{{unit}}.exit").read_text())
    except (FileNotFoundError, ValueError):
        return 0

def stop(unit):
    if alive(unit):
        os.killpg(pid(unit), signal.SIGTERM)
        while alive(unit):
            time.sleep(0.01)
    for kind in ("pid", "exit"):
        (STATE / f"{{unit}}.{{kind}}").unlink(missing_ok=True)

def defaults():
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(number, signal.SIG_DFL)

def start(unit):
    loaded = STATE / f"{{unit}}.service"  # as of the last daemon-reload
    if not loaded.exists():
        sys.exit(f"Unit {{unit}}.service not found.")
    lines = loaded.read_text().splitlines()
    conf = dict(line.split("=", 1) for line in lines if "=" in line and line[0] != "#")
    for other in ("gamehail", "gamehaild", "gamehail-ui"):
        theirs = STATE / f"{{other}}.service"
        if other != unit and (f"Conflicts={{other}}.service" in lines or theirs.exists() and
                              f"Conflicts={{unit}}.service" in theirs.read_text()):
            stop(other)
    stop(unit)
    command = conf["ExecStart"].replace("%h", str(HOME))
    child = subprocess.Popen(
        ["sh", "-c", f'{{command}}; echo $? > "{{STATE}}/{{unit}}.exit"'],
        cwd=conf["WorkingDirectory"].replace("%h", str(HOME)), start_new_session=True,
        preexec_fn=defaults,  # the caller may be ignoring signals; systemd's children do not
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    (STATE / f"{{unit}}.pid").write_text(str(child.pid))
    for wanted in conf.get("Wants", "").split():
        start(wanted.removesuffix(".service"))

verb, names = args[0], [a.removesuffix(".service") for a in args[1:] if a[0] != "-"]
if verb == "daemon-reload":
    for unit in ("gamehail", "gamehaild", "gamehail-ui"):
        (STATE / f"{{unit}}.service").unlink(missing_ok=True)
        if (UNITS / f"{{unit}}.service").exists():
            (STATE / f"{{unit}}.service").write_text((UNITS / f"{{unit}}.service").read_text())
elif verb == "start":
    for unit in names: start(unit)
elif verb == "stop":
    for unit in names: stop(unit)
elif verb in ("enable", "disable"):
    for unit in names:
        flag = STATE / f"{{unit}}.enabled"
        flag.touch() if verb == "enable" else flag.unlink(missing_ok=True)
elif verb == "is-enabled":
    on = (STATE / f"{{names[0]}}.enabled").exists()
    print("enabled" if on else "disabled")
    sys.exit(not on)
elif verb == "show":
    unit, wanted = names[0], args[args.index("-p") + 1]
    failed = not alive(unit) and code(unit) != 0
    print({{"ActiveState": "active" if alive(unit) else "activating" if failed else "inactive",
           "NRestarts": int(failed), "Result": "exit-code" if failed else "success",
           "LoadState": "loaded" if (STATE / f"{{unit}}.service").exists() else "not-found",
           }}[wanted])
elif verb not in ("reset-failed", "show-environment"):
    sys.exit(f"the script has no business with: {{verb}}")
'''

SERVE = '''
import json, os, signal, socket, sys
path = os.environ["GAMEHAIL_SOCKET"]
def end(*_):
    os.unlink(path)
    os._exit(0)
signal.signal(signal.SIGTERM, end)
server = socket.socket(socket.AF_UNIX)
server.bind(path)
server.listen(8)
while True:
    conn, _ = server.accept()
    with conn:
        conn.makefile().readline()
        conn.sendall((json.dumps({"ok": True, **EXTRA}) + "\\n").encode())
'''
SHEBANG = f"#!{sys.executable} -I\n"
GAMEHAILD = (SHEBANG + "import sys\nif sys.argv[1:] == ['--version']: sys.exit(0)\n"
             "assert sys.argv[1:] == ['run']\nEXTRA = {'engine': 'gamehaild'}" + SERVE)
GAMEHAIL = (SHEBANG + "import signal, sys\nif sys.argv[1] == 'ui': signal.pause()\n"
            "assert sys.argv[1:] == ['run']\nEXTRA = {}" + SERVE)
CRASHES = "#!/bin/sh\n[ \"$1\" = --version ] || exit 1\n"
SILENT = "#!/bin/sh\n[ \"$1\" = --version ] || exec sleep 60\n"


def warming(then: str, after: float = 0.5, tts: str = "ready") -> str:
    """A gamehaild that answers at once and is done loading `after` seconds later."""
    later = f"signal.signal(signal.SIGALRM, done); signal.setitimer(signal.ITIMER_REAL, {after})"
    return GAMEHAILD.replace("EXTRA = {'engine': 'gamehaild'}", f'''import os, signal
EXTRA = {{'engine': 'gamehaild', 'warmup': {{'stt': 'loading', 'tts': {tts!r}}}}}
def done(*_):
    {then}
{later}''')


READY = "EXTRA['warmup']['stt'] = 'ready'"
NO_MODEL = "EXTRA['warmup']['stt'] = 'failed: speech model x is not downloaded'"
CRASH = "os.unlink(path); os._exit(1)"  # the stand-in for Python cannot take over a socket file


def program(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fresh = path.with_suffix(".tmp")  # the old one may be running
    fresh.write_text(body)
    fresh.chmod(0o755)
    fresh.rename(path)


class Machine:
    def __init__(self, tmp: Path):
        self.home = tmp / "home"
        self.repo = tmp / "checkout"
        self.units = self.home / ".config/systemd/user"
        self.lib = self.home / ".local/lib/gamehail"
        self.built = self.repo / "rust/target/release/gamehaild"
        self.socket = tmp / "s"
        (self.home / "systemd").mkdir(parents=True)
        for name in ("scripts/use-engine.sh", "scripts/gamehail.service",
                     "scripts/gamehail-ui.service", "rust/gamehaild.service"):
            (self.repo / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(REPO / name, self.repo / name)
        (self.repo / "rust/crates").mkdir()
        program(self.built, GAMEHAILD)
        data = self.built.parent / "build/espeak-rs-sys-1/out/share/espeak-ng-data"
        data.mkdir(parents=True)
        (data / "phontab").write_text("phonemes")
        program(self.repo / ".venv/bin/gamehail", GAMEHAIL)
        program(self.repo / ".venv/bin/python", "#!/bin/sh\nexit 0\n")
        program(tmp / "bin/systemctl", SYSTEMCTL)
        self.env = {"HOME": str(self.home), "PATH": f"{tmp / 'bin'}:/usr/bin:/bin",
                    "GAMEHAIL_SOCKET": str(self.socket), "XDG_RUNTIME_DIR": str(tmp),
                    "GAMEHAIL_SWITCH_TIMEOUT": "3", "GAMEHAIL_UI_SETTLE": "1",
                    "TMPDIR": str(tmp)}

    def systemctl(self, *args: str) -> str:
        return subprocess.run(["systemctl", "--user", *args], env=self.env, text=True, check=False,
                              capture_output=True).stdout.strip()

    def python_runs(self, enabled: bool = True) -> None:
        """The state the user is in today: the Python daemon, installed by hand."""
        self.units.mkdir(parents=True)
        unit = (REPO / "scripts/gamehail.service").read_text()
        (self.units / "gamehail.service").write_text(
            "# mine\n" + unit.replace("%h/git/gamehail", str(self.repo)))
        self.systemctl("daemon-reload")
        if enabled:
            self.systemctl("enable", "gamehail")
        self.systemctl("start", "gamehail")
        self.answering("python")

    def ask(self) -> str:
        try:
            with socket.socket(socket.AF_UNIX) as s:
                s.settimeout(2)
                s.connect(str(self.socket))
                s.sendall(b'{"cmd": "status"}\n')
                reply = json.loads(s.makefile().readline())
        except OSError:
            return ""
        return "rust" if reply.get("engine") == "gamehaild" else "python"

    def answering(self, engine: str) -> None:
        end = time.monotonic() + 10
        while self.ask() != engine:
            assert time.monotonic() < end, f"{engine} never answered"
            time.sleep(0.02)

    def use(self, what: str, expect: int = 0, **env: str) -> str:
        done = subprocess.run([str(self.repo / "scripts/use-engine.sh"), what],
                              env={**self.env, **env}, text=True, capture_output=True, timeout=90,
                              check=False)
        assert done.returncode == expect, done.stdout + done.stderr
        return done.stdout + done.stderr

    def files(self) -> dict[str, str]:
        """Everything in the home but the pretend systemd's own."""
        return {str(p.relative_to(self.home)): p.read_text()
                for p in sorted(self.home.rglob("*"))
                if p.is_file() and p.parent.name != "systemd" and p.name != "systemctl.log"}

    def up(self) -> list[str]:
        return [u for u in ("gamehail", "gamehaild", "gamehail-ui")
                if self.systemctl("show", u, "-p", "ActiveState", "--value") == "active"]

    def at_login(self) -> list[str]:
        return [u for u in ("gamehail", "gamehaild", "gamehail-ui")
                if self.systemctl("is-enabled", u) == "enabled"]


@pytest.fixture
def machine(tmp_path):
    box = Machine(tmp_path)
    yield box
    for unit in ("gamehail", "gamehaild", "gamehail-ui"):
        box.systemctl("stop", unit)


def test_there_and_back(machine):
    machine.python_runs()
    before = machine.files()
    said = machine.use("rust")
    assert machine.ask() == "rust"
    assert machine.up() == ["gamehaild", "gamehail-ui"]
    assert machine.at_login() == ["gamehaild"], "what starts at login follows"
    after = machine.files()
    new = {".local/lib/gamehail/gamehaild", ".local/lib/gamehail/espeak-ng-data/phontab",
           ".config/systemd/user/gamehaild.service", ".config/systemd/user/gamehail-ui.service"}
    assert set(after) - set(before) == new, "nothing else is written"
    assert {k: after[k] for k in before} == before, "what was there is left alone"
    for path in (machine.lib / "gamehaild", machine.lib / "espeak-ng-data",
                 machine.units / "gamehaild.service", machine.units / "gamehail-ui.service"):
        assert f"install  {path}" in said
    said = machine.use("python")
    assert machine.ask() == "python"
    assert machine.up() == ["gamehail"]
    assert machine.at_login() == ["gamehail"]
    assert machine.files() == after and "install" not in said


def test_login_start_is_not_switched_on(machine):
    machine.python_runs(enabled=False)
    assert "no engine starts at login" in machine.use("rust")
    assert machine.at_login() == []


def test_a_second_time_changes_nothing(machine):
    machine.python_runs()
    machine.use("rust")
    (machine.home / "systemctl.log").unlink()
    assert "already running and up to date" in machine.use("rust")
    verbs = {line.split()[0] for line in
             (machine.home / "systemctl.log").read_text().splitlines()}
    assert verbs <= {"show", "is-enabled", "show-environment"}


@pytest.mark.parametrize("program_does", [CRASHES, SILENT], ids=["crashes", "is silent"])
def test_an_engine_that_does_not_answer_is_undone(machine, program_does):
    machine.python_runs()
    before = machine.files()
    program(machine.built, program_does)
    said = machine.use("rust", expect=1)
    assert "the python engine is running again" in said
    assert machine.ask() == "python"
    assert machine.up() == ["gamehail"]
    assert machine.at_login() == ["gamehail"]
    assert machine.files() == before


def test_the_switch_waits_for_the_speech_models(machine):
    machine.python_runs()
    program(machine.built, warming(READY, after=1.5))
    started = time.monotonic()
    machine.use("rust")
    assert time.monotonic() - started > 1.5 + 0.5, "the UI is watched after that"
    assert machine.up() == ["gamehaild", "gamehail-ui"]
    assert "answering              rust (" in machine.use("status")


@pytest.mark.parametrize("engine, said", [
    (warming(NO_MODEL), "rust, but speech-to-text failed: speech model x is not downloaded"),
    (warming(READY, tts="failed: no voice"), "rust, but speech failed: no voice"),
    (warming(CRASH), "gamehaild.service is not staying up"),
    (warming("pass"), "answering: rust, loading its speech models"),
    (warming(CRASH, 1.2).replace("'loading'", "'ready'"),
     "gamehaild.service is not staying up"),
], ids=["no model", "no voice", "crashes loading", "loads forever", "crashes after loading"])
def test_an_engine_that_cannot_hear_or_speak_is_undone(machine, engine, said):
    machine.python_runs()
    before = machine.files()
    program(machine.built, engine)
    assert said in machine.use("rust", expect=1, GAMEHAIL_UI_SETTLE="3")
    assert machine.ask() == "python"
    assert machine.up() == ["gamehail"] and machine.at_login() == ["gamehail"]
    assert machine.files() == before


def test_a_ui_that_crashes_is_undone(machine):
    """An engine without its overlay is not what was asked for."""
    machine.python_runs()
    before = machine.files()
    program(machine.repo / ".venv/bin/gamehail",
            GAMEHAIL.replace("signal.pause()", "sys.exit(1)"))
    assert "gamehail-ui.service is not staying up" in machine.use("rust", expect=1)
    assert machine.ask() == "python"
    assert machine.files() == before


def test_a_ui_with_nothing_to_show_is_fine(machine):
    machine.python_runs()
    program(machine.repo / ".venv/bin/gamehail",
            GAMEHAIL.replace("signal.pause()", "sys.exit(0)"))
    assert "has ended by itself" in machine.use("rust")
    assert machine.ask() == "rust"


def test_a_bad_update_brings_back_the_old_binary(machine):
    machine.python_runs()
    machine.use("rust")
    before = machine.files()
    program(machine.built, CRASHES)
    said = machine.use("rust", expect=1)
    assert f"restore  {machine.lib / 'gamehaild'}" in said
    assert machine.ask() == "rust"
    assert machine.files() == before
    program(machine.built, GAMEHAILD + "# newer\n")
    assert f"update   {machine.lib / 'gamehaild'}" in machine.use("rust")
    assert (machine.lib / "gamehaild").read_text().endswith("# newer\n")


def test_python_failing_goes_back_to_rust(machine):
    machine.python_runs()
    machine.use("rust")
    program(machine.repo / ".venv/bin/gamehail",
            GAMEHAIL.replace("assert sys.argv[1:] == ['run']", "sys.exit(1)"))
    assert "the rust engine is running again" in machine.use("python", expect=1)
    assert machine.up() == ["gamehaild", "gamehail-ui"]
    assert machine.at_login() == ["gamehaild"]


def test_neither_works(machine):
    machine.python_runs()
    program(machine.repo / ".venv/bin/gamehail", CRASHES)
    program(machine.built, CRASHES)
    assert "DID NOT COME BACK" in machine.use("rust", expect=2)


def test_nothing_ran_before(machine):
    program(machine.built, CRASHES)
    assert "nothing is started" in machine.use("rust", expect=1)
    assert machine.files() == {} and machine.up() == []
    program(machine.built, GAMEHAILD)
    machine.use("rust")
    assert machine.ask() == "rust"
    machine.use("python")  # installs the unit, as there is none
    assert machine.ask() == "python"
    assert (machine.units / "gamehail.service").exists()


def test_what_is_missing_is_said_before_anything_is_touched(machine):
    machine.python_runs()
    before = machine.files()
    (machine.home / "systemctl.log").unlink()
    program(machine.repo / ".venv/bin/python", "#!/bin/sh\nexit 1\n")
    assert "uv sync" in machine.use("rust", expect=1)
    machine.built.unlink()
    assert "cargo build --release" in machine.use("rust", expect=1)
    assert not (machine.home / "systemctl.log").exists()
    assert machine.files() == before and machine.ask() == "python"


def test_a_daemon_started_by_hand_is_not_fought_over(machine):
    machine.units.mkdir(parents=True)
    child = subprocess.Popen([str(machine.repo / ".venv/bin/gamehail"), "run"], env=machine.env)
    try:
        machine.answering("python")
        assert "systemd did not start" in machine.use("rust", expect=1)
        assert machine.files() == {} and machine.ask() == "python"
    finally:
        child.terminate()
        child.wait()


def test_ctrl_c_in_the_middle_goes_back(machine):
    machine.python_runs()
    before = machine.files()
    program(machine.built, SILENT)
    script = subprocess.Popen([str(machine.repo / "scripts/use-engine.sh"), "rust"],
                              env={**machine.env, "GAMEHAIL_SWITCH_TIMEOUT": "60"},
                              stdout=subprocess.PIPE, text=True, start_new_session=True)
    end = time.monotonic() + 20
    while "gamehaild" not in machine.up():
        assert time.monotonic() < end
        time.sleep(0.05)
    os.killpg(script.pid, signal.SIGINT)
    said = script.communicate(timeout=60)[0]
    assert script.returncode == 1 and "interrupted" in said
    assert machine.ask() == "python" and machine.files() == before


def test_status_changes_nothing(machine):
    machine.python_runs()
    before = machine.files()
    (machine.home / "systemctl.log").unlink()
    said = machine.use("status")
    assert "answering              python" in said
    assert "gamehaild.service      not installed" in said
    log = (machine.home / "systemctl.log").read_text().splitlines()
    assert {line.split()[0] for line in log} <= {"show", "is-enabled"}
    assert machine.files() == before


def test_the_docs_offer_the_python_daemon_the_allocator_settings_of_the_rust_unit():
    """Without them on both sides, their saving passes for the engine's."""
    def settings(text: str) -> list[str]:
        return [line for line in text.splitlines() if line.startswith("Environment=MALLOC_")]

    rust = settings((REPO / "rust/gamehaild.service").read_text())
    assert len(rust) == 1
    assert settings((REPO / "docs/plans/specs/rust-port.md").read_text()) == rust
