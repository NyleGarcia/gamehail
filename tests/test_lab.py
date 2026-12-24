"""Open Lab Page: from a turn's MCP calls to a link, and the window that shows it.

fixtures/codex_results.json holds real `starorg-codex mcp` answers (build 5.0.205.51942);
fixtures/lab_site.json holds the matching rows of the JSON lab.starorg.tools serves. No
test touches the network or starts a browser.
"""

from __future__ import annotations

import json
import sys
import threading
import time
import urllib.error
from pathlib import Path
from queue import Queue
from types import SimpleNamespace
from urllib.parse import parse_qs, urlsplit

import pytest

from gamehail import lab as lab_mod
from gamehail import pipeline as pipeline_mod
from gamehail.backends.base import Chunk, ToolCall
from gamehail.backends.claude_cli import _events_to_chunks
from gamehail.config import Config, LabConfig, load
from gamehail.gamemodules import GameModule, discover
from gamehail.ipc import ControlServer
from gamehail.lab import Entity, Lab, LabError, SiteData, Window, allowed, build_url, find_entity
from gamehail.pipeline import Pipeline

FIXTURES = Path(__file__).parent / "fixtures"
RESULTS = json.loads((FIXTURES / "codex_results.json").read_text())
SITE = json.loads((FIXTURES / "lab_site.json").read_text())
BASE = "https://lab.starorg.tools"


def call(tool: str, asked) -> ToolCall:
    """The captured answer to one real tool call."""
    for r in RESULTS:
        if r["tool"].endswith(f"__{tool}") and next(iter(r["args"].values())) == asked:
            return ToolCall(r["tool"], r["args"], r["text"])
    raise KeyError((tool, asked))


@pytest.fixture
def site(monkeypatch):
    fetched = []

    def fetch(self, name):
        fetched.append(name)
        return SITE[name]

    monkeypatch.setattr(SiteData, "fetch", fetch)
    return fetched


@pytest.fixture
def opened(monkeypatch):
    urls = []
    monkeypatch.setattr(Window, "open", lambda self, url: urls.append(url))
    return urls


# -- entity ---------------------------------------------------------------------------


@pytest.mark.parametrize("tool, asked, question, key, name", [
    ("where_mined", "quantainium", "mined", "quantainium_raw", "Quantainium"),
    ("item", "behr_lmg_ballistic_01", "stats", "behr_lmg_ballistic_01", "FS-9 LMG"),
    ("item", "gladius", "ship", "AEGS_Gladius", "Aegis Gladius"),
    ("item", "FR-76", "stats", "SHLD_GODI_S02_FR76_SCItem", "FR-76"),
    ("item", "Harvestable_Decari", "stats", "Harvestable_Decari", "Decari Pod"),
    ("search", "F55 LMG", "stats", "gmni_lmg_ballistic_01", "F55 LMG"),
    ("how_to_obtain", "F55 LMG", "obtain", "gmni_lmg_ballistic_01", "F55 LMG"),
    ("where_to_buy", "FS-9 LMG", "buy", "behr_lmg_ballistic_01", "FS-9 LMG"),
    ("compare", ["AEGS_Gladius", "ANVL_Arrow"], "ship", "AEGS_Gladius", "Aegis Gladius"),
    ("mission", "salvage", "mission", "salvage", "salvage"),
])
def test_entity_from_a_real_result(tool, asked, question, key, name):
    entity = find_entity([call(tool, asked)])
    assert (entity.question, entity.key, entity.name) == (question, key, name)


@pytest.mark.parametrize("tool, asked", [
    ("where_mined", "quantanium"),  # no matches
    ("mission", "zzqx"),
    ("search", "gladius"),          # 108 loose matches, none called that
    ("how_to_obtain", "gladius"),   # 65, the first a cockpit seat
])
def test_a_miss_or_a_loose_list_is_no_entity(tool, asked):
    assert find_entity([call(tool, asked)]) is None


def test_the_last_lookup_that_found_something_wins():
    calls = [call("item", "gladius"), call("item", "FR-76"), call("where_mined", "quantanium")]
    assert find_entity(calls).name == "FR-76"


def test_a_name_codex_corrected_is_the_entity():
    data = json.loads(call("how_to_obtain", "gladius").result)
    data["results"].append({"item": {"className": "x_1", "name": "Gladius Model"}})
    for used in ("Gladius Model", {"key": "x_1", "name": "Gladius Model"}):
        data["inexact"] = {"asked": "gladus", "used": used, "others": []}
        got = find_entity([ToolCall("mcp__c__how_to_obtain", {"item": "gladus"}, json.dumps(data))])
        assert got.key == "x_1"


@pytest.mark.parametrize("text", [
    "", "not json", "[]", "null", '{"item": null}', '{"item": "x"}', '{"item": {"name": "x"}}',
    '{"results": {"a": 1}}', '{"results": [null, 3]}',
])
def test_unknown_shapes_are_survived(text):
    tools = ("item", "search", "compare", "where_mined", "how_to_obtain", "mission", "brand_new")
    assert find_entity([ToolCall(f"mcp__c__{t}", {}, text) for t in tools]) is None


# -- pages ----------------------------------------------------------------------------


@pytest.mark.parametrize("tool, asked, url", [
    ("where_mined", "quantainium", "map.html?channel=live&sys=Stanton&tab=mining&ore=quantainium"),
    ("item", "gladius", "loadout.html?channel=live&ship=AEGS_Gladius"),
    ("item", "behr_lmg_ballistic_01", "kit.html?channel=live&add=behr_lmg_ballistic_01"),
    ("item", "FR-76", "blueprints.html?channel=live&bp=6748a7c7-5e6f-463e-87c2-05b20a7bd3ae"),
    ("item", "Harvestable_Decari", "resources.html?channel=live&tab=resources&r=DecariPod"),
    ("how_to_obtain", "F55 LMG",
     "blueprints.html?channel=live&bp=87db0bbb-ff12-4a7e-8044-72dddb8ddf36"),
    ("how_to_obtain", "Decari Pod", "resources.html?channel=live&tab=resources&r=DecariPod"),
    ("where_found", "Hadanite", "resources.html?channel=live&tab=resources&r=Hadanite"),
    # Sold in Pyro only: the map opens there, not on an empty Stanton.
    ("where_to_buy", "FS-9 LMG",
     "map.html?channel=live&sys=Pyro&tab=trade&item=FS-9%20LMG"),
    ("mission", "Adagio Holdings in Need of Salvagers",
     "missions.html?channel=live&q=Adagio%20Holdings%20in%20Need%20of%20Salvagers"),
])
def test_page_for_a_real_result(site, tool, asked, url):
    assert Lab(LabConfig()).page_for(BASE, find_entity([call(tool, asked)])) == f"{BASE}/{url}"


def test_an_ore_that_is_on_no_map_opens_its_record(site):
    entity = Entity("mined", "minableelement_fps_saldynium", "Saldynium")
    assert Lab(LabConfig()).page_for(BASE, entity).endswith("resources.html?channel=live&m=Ore_Saldynium")


def test_one_mission_opens_itself(site):
    data = json.loads(call("mission", "Adagio Holdings in Need of Salvagers").result)
    data["contracts"] = {"total": 1, "rows": [r for r in data["contracts"]["rows"]
                                              if r["contract"] == "Adagio_Salvage_Nyx_Intro"]}
    entity = find_entity([ToolCall("mcp__c__mission", {"query": "adagio"}, json.dumps(data))])
    assert Lab(LabConfig()).page_for(BASE, entity).endswith(
        "missions.html?channel=live&m=63550989-f035-4dc6-a8f6-c6f5c8482c33")


@pytest.mark.parametrize("question", list(lab_mod.PAGES))
def test_no_page_says_so_by_name(site, question):
    with pytest.raises(LabError, match="no page for Banu Thing"):
        Lab(LabConfig()).page_for(BASE, Entity(question, "banu_thing", "Banu Thing"))


def test_site_data_is_kept_and_survives_an_outage(site, monkeypatch):
    data = SiteData(BASE)
    data.index("loadout")
    data.index("loadout")
    assert site == ["loadout"]

    def down(self, name):
        raise OSError("no route")

    monkeypatch.setattr(SiteData, "fetch", down)
    monkeypatch.setattr(lab_mod, "INDEX_TTL_S", 0)
    assert data.index("loadout")["aegs_gladius"] == "AEGS_Gladius"
    with pytest.raises(LabError, match="could not check"):
        data.index("kit")


def hang(monkeypatch, budget=0.3):
    """A site that accepts the request and never answers. Returns the names asked for."""
    asked, release = [], threading.Event()

    def fetch(self, name):
        asked.append(name)
        release.wait(10)
        return SITE[name]

    monkeypatch.setattr(SiteData, "fetch", fetch)
    monkeypatch.setattr(lab_mod, "PRESS_BUDGET_S", budget)
    return asked, release


def test_a_hanging_site_costs_one_wait_then_none(site, monkeypatch):
    lab, entity = Lab(LabConfig()), Entity("buy", "vk00", "VK-00")
    with pytest.raises(LabError, match="no page"):
        lab.page_for(BASE, entity)
    assert len(site) > 2  # the chain reads several files

    monkeypatch.setattr(lab_mod, "INDEX_TTL_S", 0)
    asked, release = hang(monkeypatch)
    for limit in (2.0, 0.2):  # the second press does not wait at all
        began = time.monotonic()
        with pytest.raises(LabError, match="no page"):
            lab.page_for(BASE, entity)
        assert time.monotonic() - began < limit
    assert len(asked) == 1
    release.set()


def test_nothing_kept_and_a_hanging_site_ends_at_the_budget(monkeypatch):
    asked, release = hang(monkeypatch)
    lab, entity = Lab(LabConfig()), Entity("ship", "AEGS_Gladius", "Gladius")
    for _ in range(2):
        began = time.monotonic()
        with pytest.raises(LabError, match="took too long"):
            lab.page_for(BASE, entity)
        assert time.monotonic() - began < 2
    assert asked == ["loadout"]  # the second press joined the fetch of the first

    # What was fetched too late for those presses serves the next one.
    release.set()
    monkeypatch.setattr(lab_mod, "PRESS_BUDGET_S", 5)
    assert lab.page_for(BASE, entity).endswith("ship=AEGS_Gladius")
    assert asked == ["loadout"]


def test_one_missing_file_does_not_hold_back_the_others(site, monkeypatch):
    data = SiteData(BASE)
    data.index("kit"), data.index("loadout")
    monkeypatch.setattr(lab_mod, "INDEX_TTL_S", 0)
    asked = []

    def fetch(self, name):
        asked.append(name)
        if name == "kit":
            raise urllib.error.HTTPError(name, 404, "Not Found", None, None)
        return SITE[name]

    monkeypatch.setattr(SiteData, "fetch", fetch)
    data.index("kit"), data.index("kit"), data.index("loadout")
    assert asked == ["kit", "loadout"]
    monkeypatch.setattr(lab_mod.time, "monotonic", lambda t=time.monotonic() + 61: t)
    data.start_press()
    data.index("kit")
    assert asked == ["kit", "loadout", "kit"]


# -- links ----------------------------------------------------------------------------


@pytest.mark.parametrize("value", ["a b&ship=x#y", "../../etc", "'; rm -rf ~ $(id) `id`", "é%20"])
def test_values_are_percent_encoded(value):
    url = build_url(BASE, "map.html", {"item": value})
    raw = url.split("item=")[1]
    assert not set(raw) & set(" &#/'\"$`()<>")
    assert parse_qs(urlsplit(url).query)["item"] == [value]
    assert allowed(url, BASE)


@pytest.mark.parametrize("url", [
    "http://lab.starorg.tools/ttk.html", "https://evil.example/ttk.html",
    "https://lab.starorg.tools.evil.example/", "https://lab.starorg.tools@evil.example/",
    "https://a@lab.starorg.tools/", "https://lab.starorg.tools:8443/", "file:///etc/passwd",
    "javascript:alert(1)", "--app=https://lab.starorg.tools/", "//lab.starorg.tools/",
    "https://evil.example\\@lab.starorg.tools/", "https://lab.starorg.tools/a b",
    "https://lab.starorg.tools/\n", "",
])
def test_only_https_on_the_lab_host(url):
    assert not allowed(url, BASE)


def test_a_plain_http_lab_opens_nothing(site, opened):
    with pytest.raises(LabError, match="refusing"):
        Lab(LabConfig()).open("http://lab.starorg.tools", [call("item", "gladius")])
    assert opened == []


# -- the window -----------------------------------------------------------------------


def installed(monkeypatch, *names):
    monkeypatch.setattr(lab_mod.shutil, "which",
                        lambda n: f"/usr/bin/{n}" if n in names else None)


def test_default_is_a_small_app_window_in_its_own_profile(monkeypatch, tmp_path):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path))
    installed(monkeypatch, "chromium")
    argv, ours = Window(LabConfig()).argv(BASE)
    assert ours and argv[:3] == ["/usr/bin/chromium", f"--app={BASE}", "--window-size=820,900"]
    assert f"--user-data-dir={tmp_path}/gamehail/lab-browser" in argv


def test_without_a_browser_xdg_open(monkeypatch):
    installed(monkeypatch)
    assert Window(LabConfig()).argv(BASE) == (["xdg-open", BASE], False)


def test_command_gets_the_link_as_one_argument():
    assert Window(LabConfig(command="my-view --small")).argv("u r l")[0] == \
        ["my-view", "--small", "u r l"]
    assert Window(LabConfig(command="v --url={url} -x")).argv("u r l")[0] == ["v", "--url=u r l", "-x"]


def fake_browser(tmp_path, body="import time; time.sleep(60)"):
    exe = tmp_path / "browser"
    exe.write_text(f"#!{sys.executable}\nimport sys\n"
                   f"open({str(tmp_path / 'argv')!r}, 'a').write(repr(sys.argv[1:]) + '\\n')\n{body}\n")
    exe.chmod(0o755)
    return str(exe)


def wait_lines(path, n):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        lines = path.read_text().splitlines() if path.exists() else []
        if len(lines) >= n:
            return lines
        time.sleep(0.02)
    raise AssertionError(f"{path} never got {n} lines")


def test_a_second_press_replaces_our_window(monkeypatch, tmp_path):
    window, exe = Window(LabConfig()), fake_browser(tmp_path)
    monkeypatch.setattr(window, "argv", lambda url: ([exe, url], True))
    window.open("one")
    wait_lines(tmp_path / "argv", 1)
    first = window._proc
    window.open("two")
    assert wait_lines(tmp_path / "argv", 2) == ["['one']", "['two']"]
    assert first.poll() is not None and window._proc.poll() is None
    window._close_previous()


def test_a_custom_command_is_never_killed_and_no_shell_sees_the_link(tmp_path):
    window = Window(LabConfig(command=fake_browser(tmp_path, "")))
    hostile = f"$(touch {tmp_path}/owned);`id`"
    window.open(hostile)
    assert wait_lines(tmp_path / "argv", 1) == [repr([hostile])]
    assert window._proc is None and not (tmp_path / "owned").exists()


def test_a_missing_command_is_an_error_in_words():
    with pytest.raises(LabError, match="could not start no-such-browser"):
        Window(LabConfig(command="no-such-browser")).open(BASE)
    with pytest.raises(LabError, match="not a valid command line"):
        Window(LabConfig(command="oops 'open")).open(BASE)


@pytest.mark.parametrize("cgroup, inside", [
    ("0::/user.slice/user-1000.slice/user@1000.service/app.slice/gamehail.service\n", True),
    ("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-konsole-1.scope\n", False),
    ("0::/system.slice/gamehail.service\n", False),  # no user manager to ask
])
def test_a_user_service_is_recognised(monkeypatch, cgroup, inside):
    monkeypatch.setattr(lab_mod.Path, "read_text", lambda self: cgroup)
    assert lab_mod._in_user_service() is inside


def started(monkeypatch, window, url=BASE):
    """The command lines open() starts when gamehail runs as a systemd user service."""
    argvs = []
    monkeypatch.setattr(lab_mod, "_in_user_service", lambda: True)
    monkeypatch.setattr(lab_mod.subprocess, "Popen",
                        lambda argv, **kw: argvs.append(argv) or SimpleNamespace(poll=lambda: 0))
    window.open(url)
    return argvs[0]


def test_a_browser_that_is_not_ours_leaves_the_service(monkeypatch):
    installed(monkeypatch, "firefox", "xdg-open", "systemd-run")
    argv = started(monkeypatch, Window(LabConfig(command="firefox --new-window")))
    assert argv[:3] == ["/usr/bin/systemd-run", "--user", "--scope"]
    assert argv[argv.index("--"):] == ["--", "firefox", "--new-window", BASE]
    assert "--expand-environment=no" not in argv
    argv = started(monkeypatch, Window(LabConfig()))
    assert argv[argv.index("--"):] == ["--", "xdg-open", BASE]
    # A "$" in the command is the pilot's, not systemd-run's to expand.
    assert "--expand-environment=no" in started(
        monkeypatch, Window(LabConfig(command="firefox '$x'")))


def test_the_window_we_own_stays_in_the_service(monkeypatch):
    installed(monkeypatch, "chromium", "systemd-run")
    assert started(monkeypatch, Window(LabConfig()))[0] == "/usr/bin/chromium"


def test_without_systemd_run_the_command_starts_plain(monkeypatch):
    installed(monkeypatch, "firefox")
    assert started(monkeypatch, Window(LabConfig(command="firefox"))) == ["firefox", BASE]


# -- through the backend and the pipeline ---------------------------------------------


def turn(*calls, error=False):
    """stream-json of one turn, tool results in the list-of-text form the CLI prints."""
    for i, c in enumerate(calls):
        yield {"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": f"t{i}", "name": c.name, "input": c.args}]}}
        yield {"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": f"t{i}", "is_error": error,
             "content": [{"type": "text", "text": c.result}]}]}}
    yield {"type": "stream_event", "event": {
        "type": "content_block_delta", "delta": {"type": "text_delta", "text": "Yes."}}}
    yield {"type": "result", "is_error": False, "result": "Yes."}


def chunks(events):
    return list(_events_to_chunks(json.dumps(e) for e in events))


def test_backend_hands_the_calls_over_on_the_final_chunk():
    asked = [call("item", "gladius"), call("item", "FR-76")]
    got = chunks(turn(*asked))
    assert [(c.text, c.final) for c in got] == [("Yes.", False), ("", True)]
    assert got[0].calls == () and list(got[1].calls) == asked


def test_backend_leaves_out_failed_and_non_mcp_calls():
    assert chunks(turn(call("item", "zzqx"), error=True))[-1].calls == ()
    assert chunks(turn(ToolCall("Read", {}, "x")))[-1].calls == ()


@pytest.fixture
def pipe(monkeypatch, site, opened):
    backend = SimpleNamespace(answers=[])
    backend.ask = lambda q, images=None: iter(backend.answers.pop(0))
    speaker = SimpleNamespace(begin=lambda r: None, feed=lambda t: None, flush=lambda: None,
                              cancel=lambda: None)
    monkeypatch.setattr(pipeline_mod, "make_backend", lambda cfg: backend)
    monkeypatch.setattr(pipeline_mod, "Speaker", lambda cfg: speaker)
    monkeypatch.setattr(Pipeline, "refresh_module", lambda self, force=False: None)
    p = Pipeline(Config(), Queue())
    p.module = GameModule(id="sc", name="Star Citizen", lab=BASE)
    p.opened = opened
    return p


def test_ctl_open_page_opens_what_was_just_asked(pipe):
    ctl = ControlServer(pipe)
    pipe.backend.answers = [chunks(turn(call("item", "gladius"))), chunks(turn())]
    pipe.ask("how fast is a gladius")
    url = f"{BASE}/loadout.html?channel=live&ship=AEGS_Gladius"
    assert ctl.handle({"cmd": "open-page"}) == {"ok": True, "url": url, "name": "Aegis Gladius"}
    assert pipe.opened == [url]

    # A question that looked nothing up must not open the one before it.
    pipe.ask("thanks")
    reply = ctl.handle({"cmd": "open-page"})
    assert reply["ok"] is False and "did not look up" in reply["error"]
    assert pipe.opened == [url]


def test_nothing_opens_while_an_answer_is_running(pipe):
    replies = []

    def answering():
        yield Chunk("Well")
        replies.append(ControlServer(pipe).handle({"cmd": "open-page"}))
        yield Chunk("", final=True)

    pipe.backend.answers = [answering()]
    pipe.ask("q")
    assert replies == [{"ok": False, "error": "still answering the last question"}]


def test_a_failed_turn_does_not_leave_the_key_waiting(pipe):
    def broken():
        yield Chunk("a")
        raise RuntimeError("boom")

    pipe.backend.answers = [broken()]
    with pytest.raises(RuntimeError):
        pipe.ask("q")
    assert pipe.last_calls == ()


def test_a_game_without_a_lab_gets_no_links(pipe):
    pipe.module = GameModule(id="mc", name="Minecraft")
    pipe.last_calls = (call("item", "gladius"),)
    reply = ControlServer(pipe).handle({"cmd": "open-page"})
    assert reply == {"ok": False, "error": "no lab pages for Minecraft"}


def test_only_star_citizen_ships_a_lab(monkeypatch, tmp_path):
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    assert {m.id: m.lab for m in discover().values() if m.lab} == {"star-citizen": BASE}


def test_lab_settings_load(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text(f'work_dir = "{tmp_path}"\n[lab]\ncommand = "firefox --new-window"\nwidth = 700\n')
    cfg = load(path)
    assert (cfg.lab.command, cfg.lab.width, cfg.lab.height) == ("firefox --new-window", 700, 900)
