#!/usr/bin/env python3
"""A first run with installed programs, as someone new would do it.

    python3 scripts/first_run_check.py <directory with brok and brok-agent>

In a new project and a new home directory, without a terminal: set up, search
and ask without a model. It checks that nothing is written into the project
outside `.brokspace/`, that search works with no model server, and that a
question fails quickly with a reason.
"""

import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time

# The Windows runner console is not UTF-8; brok's output is.
sys.stdout.reconfigure(encoding="utf-8", errors="replace")

EXE = ".exe" if os.name == "nt" else ""
programs = pathlib.Path(sys.argv[1]).resolve()
brok = programs / f"brok{EXE}"

root = pathlib.Path(tempfile.mkdtemp(prefix="brok-first-run-"))
home, project = root / "home", root / "project"
for directory in (home, project / "src"):
    directory.mkdir(parents=True)
(project / "src" / "billing.rs").write_text(
    "/// Adds tax to the amount of an invoice.\npub fn compute_invoice_total(amount: f64) -> f64 {\n    amount * 1.1\n}\n",
    encoding="utf-8",
)
subprocess.run(["git", "init", "-q"], cwd=project, check=True)

env = dict(os.environ, HOME=str(home), USERPROFILE=str(home), APPDATA=str(home / "roaming"),
           LOCALAPPDATA=str(home / "local"), XDG_CONFIG_HOME=str(home / ".config"), XDG_CACHE_HOME=str(home / ".cache"),
           PATH=str(programs) + os.pathsep + os.environ["PATH"])
env.pop("BROK_PATH", None)


def run(*args, timeout=900):
    print(f"$ brok {' '.join(args)}", flush=True)
    started = time.monotonic()
    result = subprocess.run([str(brok), *args], cwd=project, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                            encoding="utf-8", errors="replace", timeout=timeout)
    print(result.stdout[-4000:], result.stderr[-4000:], f"[exit {result.returncode} in {time.monotonic() - started:.1f}s]",
          sep="\n", flush=True)
    return result, time.monotonic() - started


def check(condition, what):
    print(("ok: " if condition else "FAILED: ") + what, flush=True)
    if not condition:
        sys.exit(1)


try:
    check(run("--version")[0].returncode == 0, "brok runs")
    check(run("init")[0].returncode == 0, "setup finishes without a terminal")
    outside = sorted(p.name for p in project.iterdir() if p.name not in (".git", ".brokspace", "src"))
    check(not outside, f"nothing written into the project outside .brokspace/ (found: {outside})")
    # From brok 0.19 the project keeps only its configuration; an older release (the installer check
    # installs the latest published one) still keeps its state there.
    version = tuple(int(n) for n in re.search(r"(\d+)\.(\d+)\.(\d+)", run("--version")[0].stdout).groups())
    if version >= (0, 19, 0):
        kept = sorted(p.name for p in (project / ".brokspace").iterdir())
        check(not {"databases", "memory", "logs", "run"} & set(kept), f".brokspace/ holds only configuration (found: {kept})")

    found, _ = run("search", "--json", "compute invoice total")
    hits = json.loads(found.stdout)["hits"] if found.returncode == 0 else []
    check(any(hit["path"] == "src/billing.rs" for hit in hits), "search finds the function with no model server")

    status, _ = run("status", "--json")
    readiness = json.loads(status.stdout)["readiness"]
    print(json.dumps(readiness, indent=2))
    check(readiness["text_search"]["state"] == "ready", "keyword search is ready")
    check(readiness["agent"]["state"] in ("stopped", "starting", "ready"), "the agent is installed and usable")

    answer, seconds = run("ask", "how is the invoice total computed?", timeout=120)
    check(answer.returncode != 0 and answer.stderr.strip() != "", "a question without a model fails and says why")
    check(seconds < 60, "and fails within a minute")
finally:
    run("stop", timeout=60)
print("first run: all checks passed")
