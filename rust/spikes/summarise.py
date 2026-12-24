"""Summarise spike JSONL: median wall / cpu over pass-1 rows, peak RSS, VRAM, transcripts."""
import json, statistics, sys
for path in sys.argv[1:]:
    rows = [json.loads(l) for l in open(path) if l.startswith("{")]
    load = next((r for r in rows if r["event"] == "load"), {})
    tr = [r for r in rows if r["event"] != "load" and r.get("pass", 1) == 1]
    first = [r for r in rows if r["event"] != "load" and r.get("pass", 1) == 0]
    if not tr:
        print(path, "NO ROWS", load); continue
    med = lambda k: statistics.median(r[k] for r in tr)
    print(f"{path.split('/')[-1]:44} load {load.get('load_s', 0):5.2f}s  first {first[0]['wall_s'] if first else 0:5.2f}s  "
          f"wall {med('wall_s'):5.2f}s  cpu {med('cpu_s'):5.2f}s  rss {max(r['hwm_mib'] for r in tr):5.0f}MiB  "
          f"vram {max(r.get('vram_mib', 0) for r in tr):4}MiB")
    if "-v" in sys.argv[0:1] or True:
        for t in sorted({r.get("text", "") for r in tr}):
            if t: print("      ", t)
