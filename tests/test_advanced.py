"""What the player adds for a game: read, laid on top, applied live, tried, and the notes kept
from everyone else. That Rust does the same is `rust/crates/gamehaild/tests/parity.rs`."""

from __future__ import annotations

import json
import subprocess
import sys
import threading
import time
import tomllib
from pathlib import Path
from types import SimpleNamespace

import pytest

from gamehail import advanced, config, drafts, engine_client, notes, outputs, pipeline
from gamehail.advanced import Advanced
from gamehail.backends import claude_cli
from gamehail.backends.claude_cli import NotesPrivate, PersistentBackend, build_argv
from gamehail.config import BackendConfig

# Answers "<n>: <question>", n counting the children; "slow" waits for a file `go`.
FAKE_CLAUDE = """#!{python}
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
with open(here + "/children", "a") as f:
    f.write(json.dumps([os.getcwd(), sys.argv[1:]]) + "\\n")
child = len(open(here + "/children").readlines())
for line in sys.stdin:
    q = json.loads(line)["message"]["content"][0]["text"]
    while "slow" in q and not os.path.exists(here + "/go"):
        time.sleep(0.01)
    if "note" in q:
        print(json.dumps({{"type": "assistant", "message": {{"content": [
            {{"type": "tool_use", "id": "a", "name": "mcp__gamehail-notes__read_note",
              "input": {{"file": "routes.md"}}}},
            {{"type": "tool_use", "id": "b", "name": "mcp__codex__item",
              "input": {{"name": "x"}}}}]}}}}))
        print(json.dumps({{"type": "user", "message": {{"content": [
            {{"type": "tool_result", "tool_use_id": "a", "content": "x"}},
            {{"type": "tool_result", "tool_use_id": "b", "content": "x"}}]}}}}))
    print(json.dumps({{"type": "result", "is_error": "dear" in q,
                      "result": "over limit" if "dear" in q else f"{{child}}: {{q}}"}}), flush=True)
"""


def wait_for(condition, seconds=10.0):
    deadline = time.monotonic() + seconds
    while not condition():
        assert time.monotonic() < deadline, "timed out"
        time.sleep(0.005)


class Claude:
    def __init__(self, folder: Path):
        self.dir = folder
        self.program = folder / "claude"
        self.program.write_text(FAKE_CLAUDE.format(python=sys.executable))
        self.program.chmod(0o755)

    @property
    def children(self) -> list:
        path = self.dir / "children"
        return [json.loads(line) for line in path.read_text().splitlines()] \
            if path.exists() else []

    def go(self) -> None:
        (self.dir / "go").touch()


@pytest.fixture
def claude(tmp_path, monkeypatch):
    (tmp_path / "bin").mkdir()
    fake = Claude(tmp_path / "bin")
    monkeypatch.setenv("GAMEHAIL_CLAUDE_BIN", str(fake.program))
    return fake


@pytest.fixture
def folder(tmp_path):
    where = tmp_path / "notes"
    where.mkdir()
    (where / "routes.md").write_text("Pad 7 at Checkmate.")
    return where


# -- the settings -----------------------------------------------------------------


def test_what_the_window_saves_comes_back_and_a_deleted_entry_stays_deleted(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text(f'work_dir = "{tmp_path}"\n[advanced.sc]\nknowledge_for_squad = true\n'
                    'mishears = { "by hand" = "x" }\n')
    odd = 'He said "hi"\n\'\'\' \\ é\t= # [x]'
    config.save_patch({"advanced": {"sc": {"instructions": odd,
                                           "mishears": {"a.b": "C \"D\"", "two": "2"}}}}, path)
    raw = config.load(path).advanced["sc"]
    assert raw == {"knowledge_for_squad": True, "instructions": odd,
                   "mishears": {"a.b": "C \"D\"", "two": "2"}}
    config.save_patch({"advanced": {"sc": {"mishears": {"two": "2"}}}}, path)
    raw = config.load(path).advanced["sc"]
    assert raw["mishears"] == {"two": "2"} and raw["instructions"] == odd
    # Reset: empty values, which also hide what the hand-written file has.
    config.save_patch({"advanced": {"sc": {
        "instructions": "", "mishears": {}, "pronounce": {}, "knowledge_dir": "",
        "knowledge_for_squad": False}}, "tts": {"peak": 0.4}}, path)
    assert Advanced.parse(config.load(path).advanced["sc"]) == Advanced()


def test_a_broken_file_section_can_be_saved_over(tmp_path):
    path = tmp_path / "config.toml"
    config.local_path_for(path).write_text("advanced = 3\n")
    config.save_patch({"advanced": {"sc": {"instructions": "x"}}}, path)
    saved = tomllib.loads(config.local_path_for(path).read_text())
    assert saved == {"advanced": {"sc": {"instructions": "x"}}}


def test_meant_words_are_heard_first_but_leave_room_for_the_ores():
    from gamehail.gamemodules import discover

    module = discover()["star-citizen"]
    words = {f"heard {n}": f"Meant{n}" for n in range(40)}
    setup = advanced.set_up(BackendConfig(), module, {}, Advanced.parse(
        {"mishears": {"halsey": "Hull C", **words}}), None, None)
    assert setup.vocabulary[:2] == ["Hull C", "Meant0"]
    assert setup.vocabulary[advanced.MAX_HEARD_FIRST] == "Quantainium"
    assert setup.vocabulary.count("Hull C") == 1 and setup.vocabulary[-1] == "Meant39"


# -- the notes --------------------------------------------------------------------


def test_the_entry_for_claude_starts_a_server_that_opens_the_folder(folder, tmp_path):
    entry = notes.server(folder)
    lines = [{"id": 1, "method": "tools/call", "params": {
        "name": "read_note", "arguments": {"file": name}}} for name in ("routes.md", "../x.md")]
    (tmp_path / "x.md").write_text("no")
    done = subprocess.run([entry["command"], *entry["args"]], text=True, capture_output=True,
                          input="\n".join(map(json.dumps, lines)), cwd=tmp_path, timeout=30)
    good, bad = (json.loads(line)["result"] for line in done.stdout.splitlines())
    assert good["content"][0]["text"] == "Pad 7 at Checkmate." and bad["isError"]


def test_a_folder_that_does_not_answer_costs_two_seconds_and_no_question(monkeypatch):
    never = threading.Event()
    monkeypatch.setattr(notes, "scan", lambda _f: never.wait(5))
    assert notes.listing("/x", timeout=0.05).problems == ("the folder does not answer",)
    never.set()


def test_a_child_with_the_notes_gets_no_question_that_others_hear(claude, folder, tmp_path):
    private = BackendConfig(notes=folder, cwd=tmp_path / "work")
    public = BackendConfig(cwd=tmp_path / "work")
    backend = PersistentBackend(private)

    def ask(question, **how):
        return "".join(c.text for c in backend.ask(question, **how))
    try:
        assert ask("one") == "1: one"
        with pytest.raises(NotesPrivate):
            ask("two", others_hear=True)
        backend.configure(public)  # but the child has had them
        assert ask("three", others_hear=True) == "2: three"
        backend.renew()
        assert ask("four") == "3: four"
        backend.rest()
        assert ask("five") == "4: five"
    finally:
        backend.close()
    assert {cwd for cwd, _argv in claude.children} == {str(tmp_path / "work")}
    at = claude.children[0][1].index("--mcp-config") + 1
    assert json.loads(claude.children[0][1][at])["mcpServers"][notes.SERVER]["args"][-1] \
        == str(folder)
    assert "--mcp-config" not in claude.children[1][1]
    with pytest.raises(NotesPrivate):
        next(claude_cli.OneshotBackend(private).ask("q", others_hear=True))


def test_paths_on_the_command_line_do_not_depend_on_where_the_child_runs(claude, monkeypatch,
                                                                         tmp_path):
    monkeypatch.chdir(tmp_path)
    argv = build_argv(BackendConfig(mcp_config=Path("mcp.json"), add_dirs=[Path("w")]),
                      streaming_stdin=True)
    assert str(tmp_path / "mcp.json") in argv and argv[-1] == str(tmp_path / "w")


def test_who_hears_a_channel(monkeypatch):
    tts = config.TtsConfig()
    tts.channels = [config.TtsChannel("me", "default"),
                    config.TtsChannel("squad", "openwave_chat_mix")]
    monkeypatch.setattr(outputs, "sink_names", dict)
    monkeypatch.setattr(outputs, "default_sink", lambda: "speakers")
    assert outputs.shared_channels(tts) == ["squad"]
    assert outputs.others_hear(tts, ["me", "squad"]) and not outputs.others_hear(tts, ["me"])
    monkeypatch.setattr(outputs, "default_sink", lambda: "openwave_chat_mix")
    assert outputs.others_hear(tts, ["me"])
    tts.channels[0].target, tts.channels[1].enabled = "mine", False
    assert not outputs.others_hear(tts, ["me", "squad", "nobody"])


# -- in the pipeline --------------------------------------------------------------


class Rig:
    def __init__(self, tmp_path, monkeypatch, table):
        monkeypatch.setattr(pipeline.gamemodules, "running_processes", lambda: [])
        monkeypatch.setattr(outputs, "sink_names", dict)
        monkeypatch.setattr(outputs, "default_sink", lambda: "speakers")
        self.path = tmp_path / "config.toml"
        self.path.write_text(f'work_dir = "{tmp_path}/work"\n')
        self.said: list = []
        self.save(table, squad=True)
        self.pipe = pipeline.Pipeline(config.load(self.path))
        self.pipe.speaker = SimpleNamespace(
            cfg=self.pipe.cfg.tts, begin=lambda route: self.said.append(list(route)),
            feed=lambda _t: None, flush=lambda: None, close=lambda: None,
            cancel=lambda: self.said.append("cancel"))
        self.engine = engine_client.LocalEngine(self.pipe)

    def save(self, table, *, squad: bool, me: str = "mine"):
        config.save_patch({"advanced": {"generic": table}, "tts": {"channels": [
            {"name": "me", "target": me},
            {"name": "squad", "target": "openwave_chat_mix", "enabled": squad}]}}, self.path)

    def events(self):
        got = []
        while not self.pipe.events.empty():
            got.append(self.pipe.events.get_nowait())
        return got


@pytest.fixture
def rig(tmp_path, monkeypatch, claude, folder):
    rig = Rig(tmp_path, monkeypatch, {"knowledge_dir": str(folder),
                                      "mishears": {"Halsey": "Hull C"}})
    monkeypatch.setattr(rig.pipe, "warmup_backend", lambda: None)
    yield rig
    claude.go()
    rig.pipe.close()


def test_others_never_hear_from_the_conversation_with_the_notes(rig, claude, folder):
    ask = rig.pipe.ask
    assert ask("mine") == "1: mine"
    assert ask("ours", channels=["me", "squad"]) == "2: ours"
    assert ask("ours again", channels=["squad"]) == "2: ours again"
    assert ask("mine again") == "1: mine again"
    private, public = (" ".join(argv) for _cwd, argv in claude.children)
    assert "routes.md" in private and notes.SERVER in private
    assert "routes.md" not in public and notes.SERVER not in public
    assert "Halsey -> Hull C" in private and "Halsey -> Hull C" in public
    # Allowed: one conversation again, and the other child is let go.
    rig.save({"knowledge_for_squad": True}, squad=True)
    rig.engine.reload()
    assert ask("ours", channels=["squad"]) == "1: ours"
    wait_for(lambda: rig.pipe.public_backend._proc is None)


def test_a_folder_that_every_child_can_read_is_refused(rig, tmp_path):
    (tmp_path / "work/notes").mkdir()
    rig.save({"knowledge_dir": str(tmp_path / "work/notes")}, squad=True)
    assert rig.engine.reload().warnings == (
        "knowledge_dir: inside the work directory, ignored; choose another folder",)
    assert rig.pipe.cfg.backend.notes is None


def test_the_notes_are_not_spoken_on_when_the_channels_are_moved(rig):
    rig.pipe.ask("mine")
    rig.said.clear()
    rig.engine.reload()
    assert rig.said == []
    rig.save({}, squad=True, me="openwave_chat_mix")
    rig.engine.reload()
    assert rig.said == [[], "cancel"]


def test_the_transcript_is_corrected_before_it_is_shown(rig):
    import numpy as np

    rig.pipe.transcriber = SimpleNamespace(transcribe=lambda _a: "What does a halsey carry?")
    rig.pipe._handle(np.ones(16000), None)
    assert ("status", "» What does a Hull C carry?") in rig.events()
    assert rig.pipe.last_answer == "1: What does a Hull C carry?"


def test_a_reload_never_cuts_off_an_answer(rig, claude, folder):
    answers: list[str] = []
    asking = threading.Thread(target=lambda: answers.append(rig.pipe.ask("slow")))
    asking.start()
    wait_for(lambda: claude.children)
    rig.save({"instructions": "x" * 5000}, squad=True)
    warnings = rig.engine.reload().warnings
    assert warnings == ("instructions: only the first 4000 of 5000 characters are used",)
    claude.go()
    asking.join(10)
    assert answers == ["1: slow"]
    assert rig.pipe.ask("next") == "2: next"
    # The voice alone, and files that come and go, need no new conversation.
    rig.save({"pronounce": {"SCU": "ess see you"}}, squad=True)
    (folder / "fuel.md").write_text("x")
    rig.engine.reload()
    assert rig.pipe.cfg.tts.pronounce["SCU"] == "ess see you"
    assert rig.pipe.ask("more") == ("2: [Not from the player: their notes have changed. Files:\n"
                                    "- fuel.md\n- routes.md]\n\nmore")
    assert rig.pipe.ask("again") == "2: again"
    assert rig.pipe.cfg.backend.system_prompt.endswith("- fuel.md\n- routes.md")


# -- drafts -----------------------------------------------------------------------


def test_a_draft_is_shown_and_tried_without_a_trace(rig, claude, folder):
    rig.pipe.ask("before")
    rig.events()
    draft = {"instructions": "Be brief."}
    view = rig.engine.prompt(advanced=draft)
    assert [p.source for p in view.parts] == ["built-in", "player", "notes"]
    assert view.notes == 1 and view.heard_by_others == ("squad",)
    tried = rig.engine.try_question("note a Halsey", advanced=draft)
    assert (tried.question, tried.answer) == ("note a Hull C", "2: note a Hull C")
    assert tried.files == ("routes.md",)
    assert tried.lookups == (engine_client.Lookup("item", {"name": "x"}),)
    argv = claude.children[1][1]
    assert argv[argv.index("--system-prompt") + 1] == "".join(p.text for p in view.parts)
    assert rig.events() == [] and rig.pipe.last_exchange == ("before", "1: before")
    assert rig.pipe.ask("after") == "1: after"

    for question, why in (("dear", "claude: over limit"), ("  ", "empty text")):
        with pytest.raises(engine_client.EngineError, match=why):
            rig.engine.try_question(question)
    with pytest.raises(engine_client.EngineError, match="unknown game 'pong'"):
        rig.engine.prompt("pong")
    assert rig.engine.prompt("minecraft").name == "Minecraft"


def test_trying_is_one_at_a_time_cancellable_and_bounded(rig, claude):
    got: list[str] = []

    def ask():
        try:
            rig.engine.try_question("slow")
        except engine_client.EngineError as exc:
            got.append(str(exc))
    asking = threading.Thread(target=ask)
    asking.start()
    wait_for(lambda: claude.children)
    with pytest.raises(engine_client.EngineError, match="already being tried"):
        rig.engine.try_question("second")
    rig.engine.stop_trying()
    asking.join(10)
    rig.pipe.trials.time_limit = 0.3
    ask()
    assert got == ["cancelled", "no answer within 0.3 seconds"]


def test_the_settings_window_alone_can_draft_as_well(rig, claude):
    engine = engine_client.NoEngine(config.load(rig.path))
    engine.cfg.games.override = "generic"
    assert engine.prompt().parts == rig.engine.prompt().parts
    assert engine.try_question("hello").answer == "1: hello"
    engine.stop_trying()
    with pytest.raises(engine_client.EngineError, match="unknown game"):
        engine.prompt("pong")


def test_a_draft_is_the_saved_table_with_whole_keys_replaced():
    cfg = config.Config(advanced={"generic": {"instructions": "saved", "mishears": {"a": "b"}}})
    from gamehail.gamemodules import discover

    cfg.work_dir = Path("/nonexistent")
    drafted = drafts.draft(cfg, cfg.backend, discover()["generic"], "",
                           {"mishears": {"c": "d"}})
    assert drafted.advanced.instructions == "saved"
    assert drafted.advanced.mishears == (("c", "d"),)
