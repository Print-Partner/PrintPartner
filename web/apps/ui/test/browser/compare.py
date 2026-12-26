"""Measure the two browser sequences against the production runner in one disposable CI job."""
import collections
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import subprocess
import sys
import tempfile
import time

group = sys.argv[1]
assert group in ("webkit", "chromium")
folder = Path(__file__).resolve().parent
display = {"font-requests", "frame", "builds", "csp", "plate-preview"}
other = {"mobile-sheet", "beds-expand", "schedule", "queue-move"}
chrome = {"send-now", "reflow", "fleet-spools", "signed-out", "phone-tables"}
expected = (display | other) if group == "webkit" else chrome
assert {p.name.split(".")[0] for p in folder.glob("*.browser.mjs")} == display | other | chrome


def build():
    files = sorted(p for p in Path("dist").rglob("*") if p.is_file())
    assert Path("dist/index.html") in files
    h = hashlib.sha256()
    for path in files:
        h.update(str(path).encode() + b"\x00" + hashlib.sha256(path.read_bytes()).digest())
    return h.hexdigest()


def cpu():
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    return used.ru_utime + used.ru_stime


def trace(rows):
    points = [(r["start"], 1) for r in rows] + [(r["finish"], -1) for r in rows]
    peak = running = 0
    for _, change in sorted(points):
        running += change
        peak = max(peak, running)
    return peak


print("PROFILE", os.cpu_count(), os.getloadavg(), os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE"), flush=True)
fingerprint = build()
reference = None
for trial in range(6):
    order = ["serial", "all"] if trial % 2 == 0 else ["all", "serial"]
    for launcher in order:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "results"
            preload = "--import=" + (folder / "record.mjs").as_uri()
            env = dict(os.environ, NODE_OPTIONS=preload, RESULT_FILE=str(path))
            a = cpu()
            start = time.monotonic()
            proc = subprocess.run(["node", str(folder / (launcher + ".mjs")), group], env=env,
                                  text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            seconds = time.monotonic() - start
            used = cpu() - a
            print(proc.stdout, flush=True)
            print("BROWSER_EXIT", group, trial, launcher, proc.returncode, flush=True)
            proc.check_returncode()
            rows = [json.loads(line) for line in path.read_text().splitlines()]
        assert len(rows) == len(expected)
        assert {r["script"].split(".")[0] for r in rows} == expected
        assert all(r["code"] == 0 and r["finish"] > r["start"] for r in rows)
        assert trace(rows) == (1 if launcher == "serial" else 2)
        if group == "webkit":
            assert trace([r for r in rows if r["script"].split(".")[0] in display]) == 1
        lines = [line for line in proc.stdout.splitlines() if re.search(r"^PASS |: ok ", line)]
        counts = collections.Counter(line.split()[0] for line in lines)
        if reference is None:
            reference = counts
        assert counts and counts == reference, (counts, reference)
        assert build() == fingerprint
        print("BROWSER_RESULT", json.dumps(dict(group=group, launcher=launcher, trial=trial,
              seconds=seconds, cpu=used, build=fingerprint, counts=counts, rows=rows)), flush=True)
