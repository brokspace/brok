#!/usr/bin/env python3
"""Memory of brok indexing on a large, many-partition workspace (brokspace/brok#72).

Runs on CI hardware only (.github/workflows/memory.yml): it writes tens of
thousands of files and, in semantic mode, downloads and runs the embedding
model. Linux only (GNU time and /proc).

    scripts/measure-index-memory.py text <brok> [--partitions 8] [--files 2500] [--kib 4] [--ignored 1000]
    scripts/measure-index-memory.py semantic <brok> [--partitions 4] [--files 30] [--kib 4] [--idle 15]

Text mode: peak resident memory and time of a full `brok index` per resource
profile, and of a second index with nothing changed.

Semantic mode, with the default embedding model:
- peak memory and time of a full index and of an index with nothing changed,
  with the model loaded at start (`balanced`) and loaded on demand
  (`embeddings.unload_after_secs`);
- a long-running `brok mcp` server: resident memory before the first search,
  after it, after `--idle` seconds without use, and the time of a search
  that has to load the model again. This is the real ONNX model being freed.

Prints Markdown tables, and with --json writes the numbers.
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

WORDS = "billing search cache queue index parse render config route store".split()


def make_files(directory: Path, prefix: str, files: int, kib: int) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for f in range(files):
        parts, size, n = [], 0, 0
        while size < kib * 1024:
            w = WORDS[(f + n) % 10]
            line = (
                f"/// Handles {w} case {n} of module {prefix}{f}.\n"
                f"pub fn handle_{w}_{prefix}{f}_{n}(input: u32) -> u32 {{\n    input + {n}\n}}\n\n"
            )
            parts.append(line)
            size += len(line)
            n += 1
        (directory / f"mod_{f:05d}.rs").write_text("".join(parts))


def git(cwd: Path, *args: str) -> None:
    subprocess.run(["git", *args], cwd=cwd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def make_workspace(ws: Path, partitions: int, files: int, kib: int, ignored: int) -> None:
    """A root repository holding `partitions` nested repositories (each its own
    partition), every one with `files` source files and `ignored` files in a
    git-ignored folder that must be skipped."""
    for p in range(partitions):
        repo = ws / f"repo{p:02d}"
        make_files(repo / "src", f"p{p}_", files, kib)
        if ignored:
            make_files(repo / "node_modules" / "dep", f"i{p}_", ignored, 1)
            (repo / ".gitignore").write_text("node_modules/\n")
        git(repo, "init", "-q")
        git(repo, "add", "-A")
        git(repo, "-c", "user.name=bench", "-c", "user.email=bench@example.invalid", "commit", "-qm", "fixture")
    (ws / ".gitignore").write_text("node_modules/\n")


def timed(cmd: list[str], cwd: Path, env: dict) -> dict:
    """Peak KiB, wall and CPU seconds of one command (GNU time)."""
    out = cwd / ".time"
    proc = subprocess.run(
        ["/usr/bin/time", "-v", "-o", str(out), *cmd], cwd=cwd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE
    )
    if proc.returncode != 0:
        sys.exit(f"{' '.join(cmd)} failed: {proc.stderr.decode(errors='replace')[-2000:]}")
    values = {}
    for line in out.read_text().splitlines():
        key, _, value = line.strip().rpartition(": ")
        values[key] = value
    out.unlink()
    wall = 0.0
    for part in values["Elapsed (wall clock) time (h:mm:ss or m:ss)"].split(":"):
        wall = wall * 60 + float(part)
    cpu = float(values["User time (seconds)"]) + float(values["System time (seconds)"])
    return {"peak_mb": round(int(values["Maximum resident set size (kbytes)"]) / 1024, 1), "wall_s": round(wall, 2), "cpu_s": round(cpu, 2)}


def brok(b: str, cwd: Path, env: dict, *args: str) -> None:
    proc = subprocess.run([b, *args], cwd=cwd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    if proc.returncode != 0:
        sys.exit(f"brok {' '.join(args)} failed: {proc.stderr.decode(errors='replace')[-2000:]}")


def fresh(b: str, work: Path, env: dict, name: str, args, settings: dict, semantic: bool) -> Path:
    ws = work / name
    # `brok init` indexes what is there, so it runs on an empty folder and the files come after.
    ws.mkdir()
    git(ws, "init", "-q")
    brok(b, ws, env, "init")
    if not semantic:
        brok(b, ws, env, "config", "set", "embeddings.enabled", "false")
    for key, value in settings.items():
        brok(b, ws, env, "config", "set", key, value)
    make_workspace(ws, args.partitions, args.files, args.kib, args.ignored)
    return ws


def rss_mb(pid: int) -> float:
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith("VmRSS:"):
            return round(int(line.split()[1]) / 1024, 1)
    return 0.0


class Mcp:
    def __init__(self, b: str, cwd: Path, env: dict):
        self.proc = subprocess.Popen(
            [b, "mcp"], cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True
        )
        self.next = 0
        self.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "bench", "version": "0"}})

    def request(self, method: str, params: dict) -> dict:
        self.next += 1
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            sys.exit("brok mcp ended")
        return json.loads(line)

    def search(self, query: str) -> float:
        started = time.monotonic()
        reply = self.request("tools/call", {"name": "brok_search", "arguments": {"query": query}})
        if "error" in reply or reply.get("result", {}).get("isError"):
            sys.exit(f"search failed: {reply}")
        return round(time.monotonic() - started, 2)

    def close(self) -> None:
        self.proc.stdin.close()
        self.proc.wait(timeout=60)


def table(header: list[str], rows: list[list]) -> str:
    lines = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
    lines += ["| " + " | ".join(str(c) for c in row) + " |" for row in rows]
    return "\n".join(lines)


def run_text(b: str, work: Path, env: dict, args) -> dict:
    results = {}
    for profile in ["balanced", "low"]:
        ws = fresh(b, work, env, f"text-{profile}", args, {"runtime.resource_profile": profile}, False)
        results[profile] = {"full": timed([b, "index"], ws, env), "unchanged": timed([b, "index"], ws, env)}
        shutil.rmtree(ws)
    total = args.partitions * args.files
    print(f"### Text mode: {args.partitions} partitions, {total} files of {args.kib} KiB, "
          f"{args.partitions * args.ignored} ignored files\n")
    rows = []
    for profile, r in results.items():
        for kind in ["full", "unchanged"]:
            rows.append([profile, kind, r[kind]["peak_mb"], r[kind]["wall_s"], r[kind]["cpu_s"]])
    print(table(["profile", "index", "peak MB", "wall s", "CPU s"], rows))
    return results


def run_semantic(b: str, work: Path, base_env: dict, args) -> dict:
    env = base_env
    # One download for every workspace.
    probe = work / "probe"
    probe.mkdir()
    git(probe, "init", "-q")
    brok(b, probe, env, "init")
    brok(b, probe, env, "model", "download")
    shutil.rmtree(probe)

    on_demand = {"embeddings.unload_after_secs": str(args.idle)}
    # glibc keeps one malloc arena per group of threads; the model loaded on an
    # indexing thread may land in another arena than the text pass used.
    arenas = {"MALLOC_ARENA_MAX": "2"}
    variants = {
        "at start (balanced)": ({}, {}),
        "on demand": (on_demand, {}),
        "at start, 2 malloc arenas": ({}, arenas),
        "on demand, 2 malloc arenas": (on_demand, arenas),
    }
    results = {}
    for n, (name, (settings, extra)) in enumerate(variants.items()):
        env = dict(base_env, **extra)
        ws = fresh(b, work, env, f"sem-{n}", args, settings, True)
        r = {"full": timed([b, "index"], ws, env), "unchanged": timed([b, "index"], ws, env)}
        r["search_cli"] = timed([b, "search", "retry policy for queued billing"], ws, env)
        mcp = Mcp(b, ws, env)
        time.sleep(1)
        r["mcp_started_mb"] = rss_mb(mcp.proc.pid)
        r["mcp_first_search_s"] = mcp.search("how is the cache invalidated")
        r["mcp_after_search_mb"] = rss_mb(mcp.proc.pid)
        r["mcp_warm_search_s"] = mcp.search("route config parsing")
        time.sleep(args.idle + 10)
        r["mcp_idle_mb"] = rss_mb(mcp.proc.pid)
        r["mcp_search_after_idle_s"] = mcp.search("render queue store")
        r["mcp_after_reload_mb"] = rss_mb(mcp.proc.pid)
        mcp.close()
        results[name] = r
        shutil.rmtree(ws)

    print(f"### Semantic mode (default model): {args.partitions} partitions, "
          f"{args.partitions * args.files} files of {args.kib} KiB\n")
    rows = [[name, k, r[k]["peak_mb"], r[k]["wall_s"]] for name, r in results.items() for k in ["full", "unchanged", "search_cli"]]
    print(table(["model loaded", "command", "peak MB", "wall s"], rows))
    print(f"\n#### `brok mcp`, idle {args.idle + 10} s after a search\n")
    rows = [[name, r["mcp_started_mb"], r["mcp_after_search_mb"], r["mcp_idle_mb"], r["mcp_after_reload_mb"],
             r["mcp_first_search_s"], r["mcp_warm_search_s"], r["mcp_search_after_idle_s"]] for name, r in results.items()]
    print(table(["model loaded", "RSS start MB", "after search MB", "idle MB", "after reload MB",
                 "first search s", "warm search s", "search after idle s"], rows))
    return results


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["text", "semantic"])
    parser.add_argument("brok")
    parser.add_argument("--partitions", type=int)
    parser.add_argument("--files", type=int)
    parser.add_argument("--kib", type=int, default=4)
    parser.add_argument("--ignored", type=int)
    parser.add_argument("--idle", type=int, default=15)
    parser.add_argument("--json")
    args = parser.parse_args()
    semantic = args.mode == "semantic"
    args.partitions = args.partitions or (4 if semantic else 8)
    args.files = args.files or (30 if semantic else 2500)
    args.ignored = args.ignored if args.ignored is not None else (100 if semantic else 1000)
    b = str(Path(args.brok).resolve())

    work = Path(tempfile.mkdtemp())
    env = dict(os.environ, BROK_CONFIG_DIR=str(work / "config"), BROKSPACE_HOME=str(work / "home"), NO_COLOR="1", RUST_LOG="warn")
    env.setdefault("BROK_MODELS_DIR", str(work / "models"))
    try:
        results = run_semantic(b, work, env, args) if semantic else run_text(b, work, env, args)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    if args.json:
        Path(args.json).write_text(json.dumps({"mode": args.mode, "args": vars(args), "results": results}, indent=2))


if __name__ == "__main__":
    main()
