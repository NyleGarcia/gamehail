"""The Python half of lab.rs: the same inputs through the real gamehail.lab.

Reads one JSON object of inputs on stdin, writes one of results on stdout. Nothing is
fetched and nothing is opened.
"""

import json
import sys
from dataclasses import asdict

from evdev import ecodes

from gamehail import lab
from gamehail.backends.base import ToolCall
from gamehail.config import LabConfig

job = json.load(sys.stdin)
lab.SiteData.fetch = lambda self, name: job["site"][name]


def entity(call):
    found = lab.find_entity([ToolCall(call["name"], call["args"], call["result"])])
    return asdict(found) if found else None


def page(call):
    found = lab.find_entity([ToolCall(call["name"], call["args"], call["result"])])
    if found is None:
        return None
    try:
        return lab.Lab(LabConfig()).page_for(job["base"], found)
    except lab.LabError as exc:
        return f"error: {exc}"


def words(command):
    try:
        return lab.shlex.split(command)
    except ValueError as exc:
        return str(exc)


def argv(command, browsers):
    lab.shutil.which = lambda name: f"/bin/{name}" if name in browsers else None
    return lab.Window(LabConfig(command=command)).argv("https://x/ y")


json.dump({
    "entities": [entity(c) for c in job["calls"]],
    "pages": [page(c) for c in job["calls"]],
    "urls": [lab.build_url(job["base"], "map.html", {"item": v}) for v in job["values"]],
    "allowed": [lab.allowed(url, job["base"]) for url in job["links"]],
    "words": [words(c) for c in job["commands"]],
    "argv": [argv(c, b) for c, b in job["windows"]],
    "folded": [lab._fold(v) for v in job["values"]],
    "keys": [getattr(ecodes, name, None) for name in job["keys"]],
}, sys.stdout)
