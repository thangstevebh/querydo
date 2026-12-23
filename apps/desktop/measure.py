"""Startup, idle memory and idle CPU of the release app.

Usage, from the repository root, after `cargo build --release -p qd-desktop`:

    python3 -I apps/desktop/measure.py [runs] [--tabs N]

Each run starts target/release/querydo with a data folder of its own (QD_DATA_DIR; the saved
connections are the usual ones), with N draft tabs of about 100 lines in its workspace (none by
default), waits for the "first frame" line of its log, then reports:

- launch to first frame: from just before the process starts to its first frame, when the editor
  already takes keys;
- memory 3 s after the first frame: footprint (the Memory column of Activity Monitor) and RSS;
- idle CPU: CPU time used over the next 20 s, as a share of one core.

The screen must be on and unlocked: macOS draws no frame otherwise.
"""

import json
import os
import pathlib
import re
import statistics
import subprocess
import sys
import tempfile
import time
import uuid

BINARY = pathlib.Path("target/release/querydo")
IDLE_SECONDS = 20
QUERY = """select o.id, c.name as customer, c.email, o.amount, o.status, o.created_at
from orders o
join customers c on c.id = o.customer_id
where o.created_at > now() - interval '7 days'
  and o.status in ('paid', 'refunded')
order by o.created_at desc;

"""


def seed_tabs(data: pathlib.Path, tabs: int) -> None:
    """Draft tabs as the app keeps them."""
    if tabs == 0:
        return
    kept = data / "workspace" / "tabs"
    kept.mkdir(parents=True)
    records = []
    for number in range(1, tabs + 1):
        tab_id = str(uuid.uuid4())
        records.append({"id": tab_id, "kind": "draft", "title": f"Query {number}"})
        (kept / f"{tab_id}.sql").write_text(QUERY * 14)
    index = {"version": 1, "active": records[0]["id"], "tabs": records}
    (data / "workspace" / "workspace.json").write_text(json.dumps(index, indent=2))


def first_frame_ms(log_dir: pathlib.Path, timeout: float) -> int:
    deadline = time.time() + timeout
    while time.time() < deadline:
        for log in log_dir.glob("querydo*.log"):
            found = re.search(r"first frame .*epoch_ms=(\d+)", log.read_text())
            if found:
                return int(found.group(1))
        time.sleep(0.05)
    raise SystemExit("no first frame within 30 s: is the screen on and unlocked?")


def footprint_mb(pid: int) -> float:
    out = subprocess.run(["footprint", "-p", str(pid)], capture_output=True, text=True).stdout
    found = re.search(r"Footprint: ([\d.]+) (\w+)", out)
    if not found:
        raise SystemExit(f"no total in the output of footprint: {out[:200]!r}")
    value, unit = found.groups()
    return float(value) / 1024 if unit == "KB" else float(value)


def rss_mb(pid: int) -> float:
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True)
    return int(out.stdout) / 1024


def cpu_seconds(pid: int) -> float:
    out = subprocess.run(["ps", "-o", "time=", "-p", str(pid)], capture_output=True, text=True)
    minutes, seconds = out.stdout.strip().split(":")
    return int(minutes) * 60 + float(seconds)


def run_once(tabs: int) -> dict:
    with tempfile.TemporaryDirectory(prefix="qd-measure-") as data:
        seed_tabs(pathlib.Path(data), tabs)
        env = dict(os.environ, QD_DATA_DIR=data)
        launched = time.time()
        app = subprocess.Popen([BINARY], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            frame = first_frame_ms(pathlib.Path(data) / "logs", 30)
            time.sleep(3)
            result = {
                "launch to first frame (ms)": frame - launched * 1000,
                "footprint (MB)": footprint_mb(app.pid),
                "rss (MB)": rss_mb(app.pid),
            }
            before = cpu_seconds(app.pid)
            time.sleep(IDLE_SECONDS)
            used = cpu_seconds(app.pid) - before
            result["idle CPU (% of a core)"] = used / IDLE_SECONDS * 100
            return result
        finally:
            app.terminate()
            app.wait(timeout=10)


def main() -> None:
    args = sys.argv[1:]
    tabs = 0
    if "--tabs" in args:
        at = args.index("--tabs")
        tabs = int(args[at + 1])
        del args[at : at + 2]
    runs = int(args[0]) if args else 1
    if not BINARY.exists():
        raise SystemExit(f"{BINARY} is missing: cargo build --release -p qd-desktop")
    results = []
    for run in range(1, runs + 1):
        result = run_once(tabs)
        results.append(result)
        print(f"run {run}: " + ", ".join(f"{k} {v:.1f}" for k, v in result.items()), flush=True)
    if runs > 1:
        for key in results[0]:
            values = [r[key] for r in results]
            print(f"{key}: median {statistics.median(values):.1f}, min {min(values):.1f}, max {max(values):.1f}")


if __name__ == "__main__":
    main()
