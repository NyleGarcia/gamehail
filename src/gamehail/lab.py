"""Open Lab Page: the lab.starorg.tools page for whatever the pilot just asked about.

Nothing asks the model. A turn's MCP calls and their results (`Chunk.calls`) already say
which record the answer came from; `find_entity` picks it out and `Lab.page_for` turns it
into a link. Both run when the key is pressed, so a turn pays nothing for this.

This module knows two things and both are Star Citizen's: what starorg-codex results look
like, and which pages the lab has. A game gets links only if its module sets
`lab = "https://..."`.

Which page opens - the first in the row that has the record wins, checked against the JSON
the site itself loads, so a link never lands on an empty page (see PAGES):

| asked about          | tool                    | page                                        |
|----------------------|-------------------------|---------------------------------------------|
| where an ore is      | where_mined             | map ore finder, else the mineral's record   |
| a ship               | item, search, compare   | loadout                                     |
| an item's numbers    | item, search, compare   | FPS kit, blueprint, resource, trade map     |
| how to get / craft   | how_to_obtain           | blueprint, resource, trade map, FPS kit     |
| where to loot        | where_found             | blueprint, resource, trade map, FPS kit     |
| where to buy         | where_to_buy            | trade map, resource, blueprint, FPS kit     |
| a commodity's price  | uex_commodity_prices    | resource, trade map                         |
| a mission            | mission                 | that mission, else the mission search       |
"""

from __future__ import annotations

import gzip
import json
import logging
import os
import re
import shlex
import shutil
import subprocess
import threading
import time
import unicodedata
import urllib.error
import urllib.request
from collections import Counter
from collections.abc import Iterable
from concurrent.futures import Future
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from urllib.parse import quote, urlencode, urlsplit

from .backends.base import ToolCall
from .config import LabConfig

log = logging.getLogger(__name__)

FETCH_TIMEOUT_S = 5.0  # silence on one connection
PRESS_BUDGET_S = 5.0   # all the site data one press may wait for, however many files
INDEX_TTL_S = 3600.0
RETRY_S = 60.0         # after a failed refresh, use the kept copies this long
# The first one installed opens the page as an app window (no tabs, no address bar).
BROWSERS = ("google-chrome-stable", "google-chrome", "chromium", "chromium-browser",
            "brave", "brave-browser", "microsoft-edge-stable", "vivaldi-stable")


class LabError(Exception):
    """No page to open; the message says why, in words."""


# -- what was asked about -------------------------------------------------------------


@dataclass(frozen=True)
class Entity:
    question: str  # a key of PAGES
    key: str       # class name, ship id, ore key; for a mission the words searched for
    name: str
    systems: tuple[str, ...] = ()    # ore, shop: star systems, in the answer's own order
    blueprint: str = ""  # item: its blueprint's record name, when the tool gave it
    contracts: tuple[str, ...] = ()  # mission: contract record names
    ids: tuple[str, ...] = ()        # mission: mission broker ids


def _fold(text: Any) -> str:
    """Lower case, accents and punctuation off: how the site's own search compares."""
    plain = unicodedata.normalize("NFKD", str(text or "")).encode("ascii", "ignore").decode()
    return re.sub(r"[^a-z0-9]+", " ", plain.lower()).strip()


def _dict(value: Any) -> dict:
    return value if isinstance(value, dict) else {}


def _dicts(value: Any) -> list[dict]:
    return [v for v in value if isinstance(v, dict)] if isinstance(value, list) else []


def _key(record: dict) -> str:
    return str(record.get("key") or record.get("className") or record.get("ore") or "")


def _pick(records: list[dict], asked: Any, data: dict, total: Any) -> dict | None:
    """The record the question meant: the only match, or the one called exactly that.

    A list of loose matches ("gladius" -> 65 items, seats and posters first) resolves to
    nothing: its first row is not what was asked.
    """
    records = [r for r in records if _key(r)]
    if len(records) == 1 and total in (None, 1):
        return records[0]
    used = _dict(data.get("inexact")).get("used")  # the name codex answered for instead
    wanted = {_fold(asked), _fold(used if isinstance(used, str) else _key(_dict(used)))} - {""}
    return next((r for r in records if {_fold(_key(r)), _fold(r.get("name"))} & wanted), None)


def _item(record: dict | None, question: str, blueprint: str = "",
          systems: tuple[str, ...] = ()) -> Entity | None:
    if not record or not _key(record):
        return None
    if record.get("kind") == "ship":
        question = "ship"
    return Entity(question, _key(record), str(record.get("name") or _key(record)),
                  systems, blueprint)


def _mission(data: dict, query: str) -> Entity | None:
    contracts = _dicts(_dict(data.get("contracts")).get("rows"))
    brokers = _dicts(_dict(data.get("missions")).get("rows"))
    if not (contracts or brokers):
        return None
    found = sum(_dict(data.get(k)).get("total") or 0 for k in ("contracts", "missions"))
    titles = {str(t) for c in contracts for t in c.get("missions") or []}
    # Many hits open the search the tool ran; one title (or one mission) opens as itself.
    name = titles.pop() if len(titles) == 1 and found == len(contracts) else query
    only = found == 1
    return Entity("mission", name, name,
                  contracts=tuple(str(c.get("contract")) for c in contracts) if only else (),
                  ids=tuple(str(m.get("id")) for m in brokers) if only else ())


def _entity(call: ToolCall) -> Entity | None:
    tool = call.name.rsplit("__", 1)[-1]
    args = call.args
    data = json.loads(call.result)
    if not isinstance(data, dict):
        return None
    results = _dicts(data.get("results"))

    if tool == "item":
        return _item(_dict(data.get("item")), "stats")
    if tool == "compare":
        return _item(next(iter(_dicts(data.get("items"))), None), "stats")
    if tool == "search":
        return _item(_pick(_dicts(data.get("rows")), args.get("query"), data,
                           data.get("total")), "stats")
    if tool == "where_mined":
        hit = _pick(results, args.get("ore"), data, data.get("matches"))
        if not hit:
            return None
        belts = _dicts(_dict(hit.get("belts")).get("rows"))
        systems = dict.fromkeys(str(b["system"]) for b in belts if b.get("system"))
        return Entity("mined", _key(hit), str(hit.get("name") or _key(hit)), tuple(systems))
    if tool in ("how_to_obtain", "where_found", "where_to_buy"):
        hit = _pick([_dict(r.get("item")) for r in results], args.get("item"), data,
                    data.get("matches"))
        source = next((r for r in results if r.get("item") is hit), {})
        blueprint = next((str(b.get("record") or "") for b in _dicts(source.get("blueprints"))), "")
        question = {"how_to_obtain": "obtain", "where_found": "loot", "where_to_buy": "buy"}[tool]
        # "Checkmate Station, Monox Lagrange Point 4, Pyro"
        shops = _dicts(_dict(source.get("shops")).get("rows"))
        systems = dict.fromkeys(str(s.get("location") or "").rsplit(", ", 1)[-1] for s in shops)
        return _item(hit, question, blueprint.rsplit(".", 1)[-1], tuple(systems))
    if tool == "uex_commodity_prices" and args.get("commodity"):
        return Entity("price", str(args["commodity"]), str(args["commodity"]))
    if tool == "mission":
        return _mission(data, str(args.get("query") or ""))
    return None


def find_entity(calls: Iterable[ToolCall]) -> Entity | None:
    """The last thing a turn looked up and found, or None."""
    for call in reversed(list(calls)):
        try:
            entity = _entity(call)
        except (ValueError, TypeError, KeyError, AttributeError) as exc:
            # A newer codex may answer in another shape; that costs a link, nothing else.
            log.debug("no entity in %s: %s", call.name, exc)
            continue
        if entity:
            return entity
    return None


# -- the lab's own data ---------------------------------------------------------------


def _index_resources(d: dict) -> dict:
    return {
        "ores": {str(o).lower(): (m["id"], tuple(m.get("map") or ()))
                 for m in d["minerals"] for o in m.get("ores") or []},
        "names": {_fold(r["name"]): r["id"] for r in d["resources"]},
    }


def _index_map(d: dict) -> dict:
    """Ore key -> how many places each star system has it in; terminal id -> its system."""
    systems: dict[str, Counter] = {}
    for provider in d["mining"]["providers"]:
        if not provider.get("s"):
            continue  # "Lagrange points (A)" and the like: in no one system
        for ore in {o[0] for row in provider.get("rows") or [] for o in row.get("ores") or []}:
            systems.setdefault(ore, Counter())[provider["s"]] += 1
    return {"ores": {k: v for k, v in systems.items() if k in d["mining"]["ores"]},
            "terminals": {t["id"]: t["s"] for t in d["uex"]["terminals"] if t.get("s")}}


def _index_missions(d: dict) -> dict:
    listed = []  # what the mission list shows by default: released contracts
    for r in d["rows"]:
        if r.get("s") == "c" and not r.get("nr"):
            title = d["titles"][r["t"]] if r.get("t") is not None else ""
            listed.append(f"{_fold(title)} {_fold(r['k'])}")
    return {"ids": {r["id"] for r in d["rows"]}, "contracts": {r["k"]: r["id"] for r in d["rows"]},
            "listed": listed}


INDEXES = {
    "resources": _index_resources,
    "map": _index_map,
    "missions": _index_missions,
    "map-uex": lambda d: {name: [o[0] for o in offers] for name, offers in d["items"]},
    "loadout": lambda d: {s["id"].lower(): s["id"] for s in d["ships"]},
    "blueprints": lambda d: {r["k"].lower(): r["id"] for r in d["rows"]},
    "kit": lambda d: {a[0] for a in d["armor"]} | {w["id"] for w in d["weapons"]},
}


class SiteData:
    """The ids the lab has pages for, read from its JSON and kept for an hour."""

    def __init__(self, base: str):
        self.base = base.rstrip("/")
        self._kept: dict[str, tuple[float, Any]] = {}
        self._loading: dict[str, Future] = {}
        self._retry_at: dict[str, float] = {}  # by index; "" is the whole site
        self.start_press()

    def start_press(self) -> None:
        """Give the lookups that follow one shared time budget."""
        self._deadline = time.monotonic() + PRESS_BUDGET_S

    def fetch(self, name: str) -> dict:
        req = urllib.request.Request(f"{self.base}/{name}.json",
                                     headers={"Accept-Encoding": "gzip"})
        with urllib.request.urlopen(req, timeout=FETCH_TIMEOUT_S) as resp:
            body = resp.read()
            if resp.headers.get("Content-Encoding") == "gzip":
                body = gzip.decompress(body)
        return json.loads(body)

    def _load(self, name: str) -> Future:
        """Fetch an index on a thread of its own, joining a fetch already under way.

        A socket timeout bounds neither a name lookup nor a site that trickles, so the
        press waits on the Future instead. A fetch it gave up on still lands in `_kept`.
        """
        running = self._loading.get(name)
        if running and not running.done():
            return running
        result = self._loading[name] = Future()

        def work() -> None:
            try:
                fresh = INDEXES[name](self.fetch(name))
            except Exception as exc:  # noqa: BLE001 - handed to whoever waits
                result.set_exception(exc)
            else:
                self._kept[name] = (time.monotonic(), fresh)
                result.set_result(fresh)

        threading.Thread(target=work, name=f"lab-{name}", daemon=True).start()
        return result

    def index(self, name: str) -> Any:
        now = time.monotonic()
        at, kept = self._kept.get(name, (0.0, None))
        retry_at = max(self._retry_at.get(name, 0.0), self._retry_at.get("", 0.0))
        if kept is not None and (now - at < INDEX_TTL_S or now < retry_at):
            return kept
        try:
            return self._load(name).result(max(0.0, self._deadline - now))
        except Exception as exc:  # noqa: BLE001 - no network, no such file, another shape
            # A site that does not answer is down for every index, not just this one.
            unreachable = (isinstance(exc, OSError)
                           and not isinstance(exc, urllib.error.HTTPError))
            self._retry_at["" if unreachable else name] = time.monotonic() + RETRY_S
            why = str(exc) or "the site took too long"
            log.warning("lab data %s.json: %s", name, why)
            if kept is not None:
                return kept
            raise LabError(f"could not check the lab's {name} data: {why}") from exc


# -- pages: (path, parameters), or None when the lab has nothing on the entity ---------

Link = tuple[str, dict[str, str]]


def _system(e: Entity, found: Counter) -> str:
    """The system to open the map on: the answer's first that has it, else the most places."""
    return next((s for s in e.systems if s in found), None) or found.most_common(1)[0][0]


def _ore_finder(site: SiteData, e: Entity) -> Link | None:
    _, map_keys = site.index("resources")["ores"].get(e.key.lower(), ("", ()))
    for ore in map_keys:
        if found := site.index("map")["ores"].get(ore):
            return "map.html", {"sys": _system(e, found), "tab": "mining", "ore": ore}
    return None


def _mineral(site: SiteData, e: Entity) -> Link | None:
    mineral, _ = site.index("resources")["ores"].get(e.key.lower(), ("", ()))
    return ("resources.html", {"m": mineral}) if mineral else None


def _resource(site: SiteData, e: Entity) -> Link | None:
    record = site.index("resources")["names"].get(_fold(e.name))
    return ("resources.html", {"tab": "resources", "r": record}) if record else None


def _loadout(site: SiteData, e: Entity) -> Link | None:
    ship = site.index("loadout").get(e.key.lower())
    return ("loadout.html", {"ship": ship}) if ship else None


def _blueprint(site: SiteData, e: Entity) -> Link | None:
    rows = site.index("blueprints")
    uuid = rows.get(e.blueprint.lower()) or rows.get(f"bp_craft_{e.key}".lower())
    return ("blueprints.html", {"bp": uuid}) if uuid else None


def _kit(site: SiteData, e: Entity) -> Link | None:
    return ("kit.html", {"add": e.key.lower()}) if e.key.lower() in site.index("kit") else None


def _trade(site: SiteData, e: Entity) -> Link | None:
    offers = site.index("map-uex").get(e.name)
    if not offers:
        return None
    where = site.index("map")["terminals"]
    found = Counter(where[t] for t in offers if t in where)
    return ("map.html", {"sys": _system(e, found), "tab": "trade", "item": e.name}) \
        if found else None


def _mission_page(site: SiteData, e: Entity) -> Link | None:
    data = site.index("missions")
    ids = [data["contracts"].get(c) for c in e.contracts] + [i for i in e.ids if i in data["ids"]]
    if len(ids) == 1 and ids[0]:
        return "missions.html", {"m": ids[0]}
    words = _fold(e.key).split()
    if words and any(all(w in text for w in words) for text in data["listed"]):
        return "missions.html", {"q": e.key}
    return None


# The one place that decides which page a question opens (table in the module docstring).
PAGES = {
    "mined": (_ore_finder, _mineral),
    "ship": (_loadout,),
    "stats": (_kit, _blueprint, _resource, _trade),
    "obtain": (_blueprint, _resource, _trade, _kit, _loadout),
    "loot": (_blueprint, _resource, _trade, _kit),
    "buy": (_trade, _resource, _blueprint, _kit, _loadout),
    "price": (_resource, _trade),
    "mission": (_mission_page,),
}


def build_url(base: str, path: str, params: dict[str, str]) -> str:
    """A link on the lab, LIVE data, every value percent-encoded."""
    query = urlencode({"channel": "live", **params}, quote_via=quote, safe="")
    return f"{base.rstrip('/')}/{path}?{query}"


def allowed(url: str, base: str) -> bool:
    """https on exactly the module's lab host, and nothing a browser could read otherwise."""
    if not re.fullmatch(r"[!-\[\]-~]+", url):  # printable ASCII, no space or backslash
        return False
    try:
        want, got = urlsplit(base), urlsplit(url)
    except ValueError:
        return False
    return (want.scheme == got.scheme == "https" and bool(want.hostname)
            and got.netloc == want.netloc and "@" not in got.netloc)


# -- opening it -----------------------------------------------------------------------


def _profile_dir() -> Path:
    cache = os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache"
    return Path(cache) / "gamehail" / "lab-browser"


def _in_user_service() -> bool:
    """Whether systemd's user manager runs us as a service (cgroup v2)."""
    try:
        cgroup = Path("/proc/self/cgroup").read_text().strip()
    except OSError:
        return False
    return "/user@" in cgroup and cgroup.endswith(".service")


def _detached(argv: list[str]) -> list[str]:
    """The command, in a systemd scope of its own when we run as a service.

    Stopping a service kills its whole cgroup, and a new session does not leave that. The
    pilot's own browser, started by a press, would die with every daemon restart.
    """
    if not _in_user_service() or not shutil.which(argv[0]):  # missing: let Popen say so
        return argv
    systemd_run = shutil.which("systemd-run")
    if not systemd_run:
        return argv
    # systemd-run would expand "$x" itself. The switch is newer (v254) than --scope, so it
    # is only passed when it matters.
    verbatim = ["--expand-environment=no"] if any("$" in a for a in argv) else []
    return [systemd_run, "--user", "--scope", "--collect", "--quiet",
            "--description=gamehail lab page", *verbatim, "--", *argv]


class Window:
    """One small browser window, replaced on every press.

    A default window runs in a browser profile of its own. That makes it a process we own:
    it takes the size asked for even while the pilot's browser is open, and the next press
    closes it and opens the new page on top, so there is never more than one. A custom
    command (or xdg-open) may hand the link to a browser that is already running, which
    leaves nothing to close: those open a window or tab per press, and outlive the daemon.
    """

    def __init__(self, cfg: LabConfig):
        self.cfg = cfg
        self._proc: subprocess.Popen | None = None

    def argv(self, url: str) -> tuple[list[str], bool]:
        """The command, and whether the process it starts is ours to close."""
        if self.cfg.command:
            parts = shlex.split(self.cfg.command)
            if any("{url}" in p for p in parts):
                return [p.replace("{url}", url) for p in parts], False
            return [*parts, url], False
        browser = next(filter(None, map(shutil.which, BROWSERS)), None)
        if browser:
            return [browser, f"--app={url}", f"--window-size={self.cfg.width},{self.cfg.height}",
                    f"--user-data-dir={_profile_dir()}", "--no-first-run",
                    "--no-default-browser-check"], True
        return ["xdg-open", url], False

    def open(self, url: str) -> None:
        try:
            argv, ours = self.argv(url)
        except ValueError as exc:
            raise LabError(f"[lab] command is not a valid command line: {exc}") from exc
        if not ours:
            argv = _detached(argv)
        self._close_previous()
        try:
            proc = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL, start_new_session=True)
        except OSError as exc:
            raise LabError(f"could not start {argv[0]}: {exc}") from exc
        if ours:
            self._proc = proc

    def _close_previous(self) -> None:
        proc, self._proc = self._proc, None
        if proc is None or proc.poll() is not None:
            return
        proc.terminate()
        try:
            # Until it is gone the profile is locked and a new window would join it.
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=3)


class Lab:
    """What the pipeline holds: entity in, window out."""

    def __init__(self, cfg: LabConfig):
        self.window = Window(cfg)
        self._site: SiteData | None = None
        self._lock = threading.Lock()

    def page_for(self, base: str, entity: Entity) -> str:
        if self._site is None or self._site.base != base.rstrip("/"):
            self._site = SiteData(base)
        self._site.start_press()
        for page in PAGES[entity.question]:
            if link := page(self._site, entity):
                return build_url(base, *link)
        raise LabError(f"the lab has no page for {entity.name}")

    def open(self, base: str, calls: Iterable[ToolCall]) -> dict[str, str]:
        """Open the page for a turn's lookups. Returns {url, name}; raises LabError."""
        entity = find_entity(calls)
        if entity is None:
            raise LabError("the last answer did not look up anything the lab has a page for")
        with self._lock:
            url = self.page_for(base, entity)
            if not allowed(url, base):
                raise LabError(f"refusing to open {url}: not an https page of {base}")
            self.window.open(url)
        log.info("lab page for %s: %s", entity.name, url)
        return {"url": url, "name": entity.name}
