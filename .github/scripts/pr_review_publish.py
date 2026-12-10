"""Publish a brok review report on a pull request (brokspace/brok#175).

Run by .github/workflows/pr-review-publish.yml on `workflow_run`, from the
default branch. Everything in the artifact is untrusted data: it is read into
memory, validated with the rules of `brok_core::review::Report::from_json`,
checked against what the GitHub API says now, escaped and capped. Nothing in
it is executed, written to disk or used as a URL.

Standard library only. Run with `python3 -I`. Tests (run in CI):
`python3 -I .github/scripts/test_pr_review_publish.py`.

Environment: GITHUB_TOKEN, GITHUB_REPOSITORY, GITHUB_API_URL, RUN_ID (the
analysis run), RUN_HEAD_SHA (its head SHA), RUN_HEAD_REPOSITORY, GATE
(`true` to fail the Check Run on findings that reach --fail-on), and
DRY_RUN=1 with ARTIFACT_DIR=<dir> to print what would be published from
local files instead of calling the API (for tests).
"""

import io
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile

ARTIFACT = "brok-review"
MARKER = "<!-- brok-review-publish:v1 -->"
CHECK_NAME = "brok review"
BOT_LOGIN = "github-actions[bot]"
SCHEMA_VERSION = 1
METADATA_VERSION = 1

MAX_ARCHIVE = 5 * 1024 * 1024  # bytes of the zip
MAX_FILE = 4 * 1024 * 1024  # bytes of report.json or metadata.json, unpacked
MAX_FINDINGS = 5000
MAX_ANNOTATIONS = 50  # GitHub's limit per request; we send one request
MAX_SUMMARY = 60000  # GitHub caps a Check Run summary at 65535 characters
MAX_COMMENT = 20000  # GitHub caps a comment at 65536; keep it short
COMMENT_ROWS = 20
RETRIES = 3  # tries of a read that answers 5xx
SEVERITIES = ("error", "warning", "note")
CONFIDENCES = ("high", "medium", "low")
KINDS = ("observed", "hypothesis")
LEVEL = {"error": "failure", "warning": "warning", "note": "notice"}


class Invalid(Exception):
    """The artifact breaks the contract: publish nothing from it."""


class Skip(Exception):
    """Nothing to publish (stale head, closed PR, no artifact)."""


# --- escaping -----------------------------------------------------------

_MD_SPECIAL = re.compile(r"([\\`*_{}\[\]()#+\-.!|~>:])")

# GitHub links mentions and references after it has decoded entities and
# backslash escapes, so escaping cannot stop them. A word joiner (invisible,
# no line break) does: after `@` (mentions, addresses, owner/repo@commit),
# after `#` and `GH-` and before the number of an issue, pull request or
# discussion URL. Around `$` it keeps the text from being read as math.
JOINER = "\u2060"
_AUTOLINK = re.compile(r"[@#]|(?<=\$)|(?=\$)|GH-(?=\d)|(?:issues|pull|discussions)/(?=\d)", re.IGNORECASE)


def esc(value, limit=300):
    """One line of text, safe in Markdown and HTML: no links, images, code
    spans, tags, mentions, issue references, math, tables or headings can come
    out of it."""
    text = str(value)
    text = "".join(" " if (ord(c) < 32 or ord(c) == 127 or 0x2028 <= ord(c) <= 0x2029) else c for c in text)
    text = " ".join(text.split())
    if len(text) > limit:
        text = text[: limit - 1] + "…"
    # First, on the text as it is, so no entity written below is split.
    text = _AUTOLINK.sub(lambda m: m[0] + JOINER, text)
    text = text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    text = _MD_SPECIAL.sub(r"\\\1", text)
    # After the backslashes, which would break the `#` of `&#39;`.
    text = text.replace('"', "&quot;").replace("'", "&#39;")
    return text.replace("@", "&#64;")


def plain(value, limit):
    """Plain text for annotation fields (GitHub does not render them)."""
    text = "".join(c for c in str(value) if c == "\n" or (ord(c) >= 32 and ord(c) != 127))
    return text if len(text) <= limit else text[: limit - 1] + "…"


# --- validation ---------------------------------------------------------


def _is_commit(value):
    return isinstance(value, str) and len(value) in (40, 64) and re.fullmatch(r"[0-9a-f]+", value) is not None


def _is_int(value, minimum=0):
    return isinstance(value, int) and not isinstance(value, bool) and value >= minimum


def _check_path(path, what):
    bad = (
        not isinstance(path, str)
        or not path
        or path.startswith("/")
        or "\\" in path
        or any(ord(c) < 32 or 0x7F <= ord(c) <= 0x9F for c in path)
        or path[1:2] == ":"
        or any(part in ("", ".", "..") for part in path.split("/"))
        or len(path) > 4096
    )
    if bad:
        raise Invalid(f"{what}: not a relative path inside the repository")


def _check_location(loc, what):
    if not isinstance(loc, dict):
        raise Invalid(f"{what}: location is not an object")
    _check_path(loc.get("path"), what)
    start, end = loc.get("start_line"), loc.get("end_line")
    if start is not None and not _is_int(start, 1):
        raise Invalid(f"{what}: lines are counted from 1")
    if end is not None and not _is_int(end, 1):
        raise Invalid(f"{what}: lines are counted from 1")
    if start is None and end is not None:
        raise Invalid(f"{what}: end_line without start_line")
    if start is not None and end is not None and end < start:
        raise Invalid(f"{what}: end_line is before start_line")


def _strict_json(data, what):
    def no_constants(name):
        raise Invalid(f"{what}: {name} is not JSON")

    def unique(pairs):
        keys = [k for k, _ in pairs]
        if len(keys) != len(set(keys)):
            raise Invalid(f"{what}: duplicate keys")
        return dict(pairs)

    try:
        text = data.decode("utf-8")
        value = json.loads(text, parse_constant=no_constants, object_pairs_hook=unique)
    except (UnicodeDecodeError, ValueError, RecursionError) as error:
        raise Invalid(f"{what}: not valid JSON ({type(error).__name__})") from None
    if not isinstance(value, dict):
        raise Invalid(f"{what}: not an object")
    return value


def validate_metadata(meta):
    if meta.get("metadata_version") != METADATA_VERSION:
        raise Invalid("metadata.json: unknown metadata_version")
    if not isinstance(meta.get("repository"), str) or not re.fullmatch(r"[A-Za-z0-9._-]+/[A-Za-z0-9._-]+", meta["repository"]):
        raise Invalid("metadata.json: bad repository")
    if not _is_int(meta.get("pr_number"), 1):
        raise Invalid("metadata.json: bad pr_number")
    for key in ("base_sha", "head_sha", "merge_base"):
        if not _is_commit(meta.get(key)):
            raise Invalid(f"metadata.json: {key} is not a full commit id")
    if not _is_int(meta.get("exit_code")):
        raise Invalid("metadata.json: bad exit_code")
    for key in ("run_id", "run_attempt"):
        if not isinstance(meta.get(key), str) or not meta[key].isdigit():
            raise Invalid(f"metadata.json: bad {key}")
    return meta


def validate_report(report):
    """The rules of Report::from_json and Report::validate (report.md)."""
    version = report.get("schema_version")
    if not _is_int(version, 1):
        raise Invalid("report: schema_version must be 1 or more")
    if version > SCHEMA_VERSION:
        raise Invalid(f"report: version {version} is newer than this publisher understands")
    tool = report.get("tool")
    if not isinstance(tool, dict) or not isinstance(tool.get("name"), str) or not isinstance(tool.get("version"), str):
        raise Invalid("report: tool must be {name, version}")
    target = report.get("target")
    if not isinstance(target, dict) or not isinstance(target.get("kind"), str):
        raise Invalid("report: target is missing")
    for key in ("base", "head"):
        if target.get(key) is not None and not _is_commit(target[key]):
            raise Invalid(f"report: target.{key} is not a full commit id")
    if not isinstance(report.get("status"), str):
        raise Invalid("report: status is missing")
    files = report.get("files", [])
    if not isinstance(files, list):
        raise Invalid("report: files is not a list")
    for i, entry in enumerate(files):
        if not isinstance(entry, dict):
            raise Invalid(f"report: file {i} is not an object")
        _check_path(entry.get("path"), f"file {i}")
        if entry.get("old_path") is not None:
            _check_path(entry["old_path"], f"file {i} old_path")
    findings = report.get("findings", [])
    if not isinstance(findings, list) or len(findings) > MAX_FINDINGS:
        raise Invalid("report: findings is not a list, or too long")
    counts = {s: 0 for s in SEVERITIES}
    highest = None
    for i, f in enumerate(findings):
        if not isinstance(f, dict):
            raise Invalid(f"finding {i}: not an object")
        rule = f.get("rule_id")
        if not isinstance(rule, str) or not re.fullmatch(r"[a-z0-9-]+/[a-z0-9-]+", rule):
            raise Invalid(f"finding {i}: rule_id must be `<analyzer>/<rule>`")
        for key in ("fingerprint", "category", "title", "explanation"):
            if not isinstance(f.get(key), str):
                raise Invalid(f"finding {i}: {key} must be a string")
        if f.get("remediation") is not None and not isinstance(f["remediation"], str):
            raise Invalid(f"finding {i}: remediation must be a string")
        if not f["title"].strip():
            raise Invalid(f"finding {i}: title is empty")
        if f.get("severity") not in SEVERITIES:
            raise Invalid(f"finding {i}: unknown severity")
        if f.get("confidence") not in CONFIDENCES:
            raise Invalid(f"finding {i}: unknown confidence")
        if f.get("kind") not in KINDS:
            raise Invalid(f"finding {i}: unknown kind")
        evidence = f.get("evidence")
        if not isinstance(evidence, list) or not all(isinstance(e, str) for e in evidence) or all(not e.strip() for e in evidence):
            raise Invalid(f"finding {i}: a finding needs evidence")
        _check_location(f.get("location"), f"finding {i}")
        prov = f.get("provenance")
        if not isinstance(prov, dict) or not isinstance(prov.get("analyzer"), str) or not isinstance(prov.get("kind"), str):
            raise Invalid(f"finding {i}: provenance is missing")
        if prov["kind"] in ("local_model", "hosted_model") and f["kind"] != "hypothesis":
            raise Invalid(f"finding {i}: a model's finding is a hypothesis")
        if f.get("suppression") is not None and not isinstance(f["suppression"], dict):
            raise Invalid(f"finding {i}: suppression is not an object")
        if f.get("suppression") is None:
            counts[f["severity"]] += 1
            if highest is None or SEVERITIES.index(f["severity"]) < SEVERITIES.index(highest):
                highest = f["severity"]
    context = report.get("context")
    if context is not None:
        if not isinstance(context, dict) or not isinstance(context.get("items", []), list):
            raise Invalid("report: context is malformed")
        for i, item in enumerate(context.get("items", [])):
            if not isinstance(item, dict):
                raise Invalid(f"context item {i}: not an object")
            _check_location(item.get("location"), f"context item {i}")
    summary = report.get("summary")
    if not isinstance(summary, dict) or not _is_int(summary.get("files")) or not isinstance(summary.get("findings"), dict):
        raise Invalid("report: summary is missing")
    reported = {s: summary["findings"].get(s) for s in SEVERITIES}
    if reported != counts or summary.get("highest_severity") != highest:
        raise Invalid("report: summary does not match the findings")
    return report


def read_artifact(archive):
    """The report and metadata from the artifact zip, in memory only."""
    try:
        zf = zipfile.ZipFile(io.BytesIO(archive))
    except zipfile.BadZipFile:
        raise Invalid("the artifact is not a zip") from None
    wanted = {"report.json": None, "metadata.json": None}
    for info in zf.infolist():
        if info.filename in wanted:
            if info.file_size > MAX_FILE or info.flag_bits & 0x1:
                raise Invalid(f"{info.filename}: too large or encrypted")
            with zf.open(info) as fh:
                data = fh.read(MAX_FILE + 1)
            if len(data) > MAX_FILE:
                raise Invalid(f"{info.filename}: too large")
            wanted[info.filename] = data
    missing = [k for k, v in wanted.items() if v is None]
    if missing:
        raise Invalid(f"the artifact has no {', '.join(missing)}")
    return wanted["report.json"], wanted["metadata.json"]


def check_binding(meta, report, env):
    """The report must be about this run, this repository and this head."""
    if meta["repository"] != env["repository"]:
        raise Invalid("metadata.json: another repository")
    if meta["run_id"] != env["run_id"]:
        raise Invalid("metadata.json: another workflow run")
    if meta["head_sha"] != env["run_head_sha"] or report["target"].get("head") != env["run_head_sha"]:
        raise Invalid("the report is not about the head of the workflow run")
    if report["target"].get("base") not in (None, meta["merge_base"]):
        raise Invalid("the report's base is not the merge base in metadata.json")
    for key, want in (("repository", meta["repository"]), ("pull_request", meta["pr_number"])):
        if report["target"].get(key) is not None and report["target"][key] != want:
            raise Invalid(f"report: target.{key} does not match metadata.json")


def check_pull(pull, meta, env):
    """What the API says now: an open PR of this repository at this head."""
    if pull.get("state") != "open":
        raise Skip(f"pull request #{meta['pr_number']} is not open")
    if pull["base"]["repo"]["full_name"] != env["repository"]:
        raise Invalid("the pull request is not in this repository")
    head = pull["head"]
    if head["sha"] != meta["head_sha"]:
        raise Skip(f"stale: the head of #{meta['pr_number']} moved to {head['sha']}")
    head_repo = (head.get("repo") or {}).get("full_name")
    if env.get("run_head_repository") and head_repo and head_repo != env["run_head_repository"]:
        raise Invalid("the pull request's head repository is not the one of the workflow run")


# --- rendering ----------------------------------------------------------


def gate_failed(meta, report):
    return meta["exit_code"] == 1 or report["summary"]["findings"]["error"] > 0


def conclusion(meta, report, gate):
    if gate and gate_failed(meta, report):
        return "failure"
    counted = sum(report["summary"]["findings"].values())
    if counted or report["status"] == "incomplete":
        return "neutral"
    return "success"


def headline(report):
    c = report["summary"]["findings"]
    parts = [f"{c[s]} {s}{'s' if c[s] != 1 else ''}" for s in SEVERITIES]
    return f"{', '.join(parts)} in {report['summary']['files']} files ({esc(report['status'], 40)})"


def accepted_note(report):
    """Findings dismissed by a baseline or a config: kept in the report, counted nowhere."""
    quiet = sum(1 for f in report["findings"] if f.get("suppression") is not None)
    if not quiet:
        return ""
    return f"\n_{quiet} accepted finding{'s' if quiet != 1 else ''} (suppressed, not counted, not annotated) in the artifact._\n"


def findings_table(report, rows):
    shown = [f for f in report["findings"] if f.get("suppression") is None][:rows]
    if not shown:
        return "No findings.\n" + accepted_note(report)
    lines = ["| Severity | Confidence | Rule | Location | Finding |", "|---|---|---|---|---|"]
    for f in shown:
        loc = f["location"]
        where = esc(loc["path"], 200) + (f" line {loc['start_line']}" if loc.get("start_line") else "")
        kind = " (hypothesis)" if f["kind"] == "hypothesis" else ""
        lines.append(f"| {f['severity']} | {f['confidence']} | {esc(f['rule_id'], 80)} | {where} | {esc(f['title'], 200)}{kind} |")
    rest = sum(1 for f in report["findings"] if f.get("suppression") is None) - len(shown)
    if rest > 0:
        lines.append(f"\n_{rest} more in the Check Run and the artifact._")
    return "\n".join(lines) + "\n" + accepted_note(report)


def check_output(meta, report, run_url, gate):
    analyzers = [a for a in report.get("analyzers", []) if isinstance(a, dict)]
    not_ran = [a for a in analyzers if a.get("status") not in ("ran", "skipped")]
    summary = [
        f"**{headline(report)}** on `{meta['head_sha']}` (brok {esc(meta.get('brok_version', '?'), 40)}).",
        "",
        "Advisory: findings do not fail this check." if not gate else "Gate on: a finding that reaches `--fail-on` fails this check.",
        "",
    ]
    if not_ran:
        summary.append("Analyzers that did not run: " + ", ".join(f"{esc(a.get('id', '?'), 40)} ({esc(a.get('status', '?'), 20)})" for a in not_ran) + ".")
        summary.append("")
    summary.append(findings_table(report, 200))
    summary.append(f"\n[Analysis run and full report]({run_url})")
    text = "\n".join(summary)
    if len(text) > MAX_SUMMARY:
        text = text[: MAX_SUMMARY - 60].rsplit("\n", 1)[0] + "\n\n_Cut: the full report is in the artifact._"
    annotations = []
    for f in report["findings"]:
        if f.get("suppression") is not None or len(annotations) >= MAX_ANNOTATIONS:
            continue
        loc = f["location"]
        start = loc.get("start_line") or 1
        message = f["explanation"] or f["title"]
        if f.get("remediation"):
            message += "\n\n" + f["remediation"]
        annotations.append({
            "path": loc["path"],
            "start_line": start,
            "end_line": loc.get("end_line") or start,
            "annotation_level": LEVEL[f["severity"]],
            "title": plain(f"{f['rule_id']}: {f['title']}", 255),
            "message": plain(message, 4000),
        })
    return {"title": plain(headline(report).replace("\\", ""), 255), "summary": text, "annotations": annotations}


def comment_body(meta, report, run_url, check_url, gate):
    verdict = {"success": "No findings", "neutral": "Findings to look at", "failure": "Findings reach the gate"}[conclusion(meta, report, gate)]
    body = "\n".join([
        MARKER,
        f"### brok review: {verdict}",
        "",
        f"{headline(report)} on `{meta['head_sha'][:12]}`.",
        "",
        findings_table(report, COMMENT_ROWS),
        f"[Check Run]({check_url}) · [analysis run]({run_url}). Deterministic rules only; a finding is a lead, not a verdict. This comment is updated on each push.",
    ])
    return body[:MAX_COMMENT]


# --- GitHub API ---------------------------------------------------------


class GitHub:
    def __init__(self, api, token, repo):
        self.api, self.token, self.repo = api.rstrip("/"), token, repo

    def call(self, method, path, body=None, raw=False):
        url = path if path.startswith("https://") else f"{self.api}/repos/{self.repo}{path}"
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(url, data=data, method=method)
        # Unredirected: the token is not sent on to the artifact's blob storage.
        req.add_unredirected_header("Authorization", f"Bearer {self.token}")
        req.add_header("Accept", "application/vnd.github+json")
        req.add_header("X-GitHub-Api-Version", "2022-11-28")
        if data is not None:
            req.add_header("Content-Type", "application/json")
        # Reads are tried again: the artifact's blob storage sometimes answers
        # 503. Writes are not, so a comment or a check is never made twice.
        tries = RETRIES if method == "GET" else 1
        for attempt in range(1, tries + 1):
            try:
                with urllib.request.urlopen(req, timeout=60) as resp:
                    payload = resp.read(MAX_ARCHIVE + 1)
                break
            except urllib.error.HTTPError as error:
                if attempt == tries or error.code not in (500, 502, 503, 504):
                    raise
                time.sleep(2**attempt)
        if raw:
            return payload
        return json.loads(payload) if payload else None

    def artifact(self, run_id):
        listing = self.call("GET", f"/actions/runs/{run_id}/artifacts?name={ARTIFACT}&per_page=10")
        found = [a for a in listing.get("artifacts", []) if a.get("name") == ARTIFACT and not a.get("expired")]
        if not found:
            raise Skip(f"run {run_id} uploaded no {ARTIFACT} artifact")
        art = found[0]
        if art.get("workflow_run", {}).get("id") not in (None, int(run_id)):
            raise Invalid("the artifact belongs to another run")
        if art.get("size_in_bytes", 0) > MAX_ARCHIVE:
            raise Invalid("the artifact is too large")
        data = self.call("GET", f"/actions/artifacts/{int(art['id'])}/zip", raw=True)
        if len(data) > MAX_ARCHIVE:
            raise Invalid("the artifact is too large")
        return data

    def paged(self, path, key=None):
        page = 1
        while page <= 20:
            sep = "&" if "?" in path else "?"
            items = self.call("GET", f"{path}{sep}per_page=100&page={page}")
            items = items.get(key, []) if key else items
            yield from items
            if len(items) < 100:
                return
            page += 1

    def upsert_check(self, sha, number, payload):
        # Check runs belong to commits, and two pull requests can have the same
        # head: only the run marked as this one's is updated. `filter=all`, as
        # `latest` would hide it behind a newer run of another pull request.
        payload = dict(payload, external_id=f"pr-{int(number)}")
        existing = [
            c for c in self.paged(f"/commits/{sha}/check-runs?check_name={urllib.parse.quote(CHECK_NAME)}&filter=all", "check_runs")
            if c.get("app", {}).get("slug") == "github-actions" and c.get("name") == CHECK_NAME
            and c.get("external_id") == payload["external_id"]
        ]
        if existing:
            return self.call("PATCH", f"/check-runs/{int(existing[0]['id'])}", payload)
        return self.call("POST", "/check-runs", dict(payload, head_sha=sha))

    def upsert_comment(self, number, body):
        for c in self.paged(f"/issues/{number}/comments"):
            if c.get("user", {}).get("login") == BOT_LOGIN and MARKER in (c.get("body") or ""):
                return self.call("PATCH", f"/issues/comments/{int(c['id'])}", {"body": body})
        return self.call("POST", f"/issues/{number}/comments", {"body": body})


# --- main ---------------------------------------------------------------


def load(archive_or_dir, env, gh):
    if env.get("dry_run"):
        with open(os.path.join(archive_or_dir, "report.json"), "rb") as fh:
            report_data = fh.read(MAX_FILE + 1)
        with open(os.path.join(archive_or_dir, "metadata.json"), "rb") as fh:
            meta_data = fh.read(MAX_FILE + 1)
        if max(len(report_data), len(meta_data)) > MAX_FILE:
            raise Invalid("too large")
    else:
        report_data, meta_data = read_artifact(gh.artifact(env["run_id"]))
    meta = validate_metadata(_strict_json(meta_data, "metadata.json"))
    report = validate_report(_strict_json(report_data, "report.json"))
    check_binding(meta, report, env)
    return meta, report


def main():
    e = os.environ
    env = {
        "repository": e["GITHUB_REPOSITORY"],
        "run_id": e["RUN_ID"],
        "run_head_sha": e["RUN_HEAD_SHA"],
        "run_head_repository": e.get("RUN_HEAD_REPOSITORY", ""),
        "dry_run": e.get("DRY_RUN") == "1",
    }
    if not env["run_id"].isdigit() or not _is_commit(env["run_head_sha"]):
        print("::error::bad workflow_run event")
        return 1
    gate = e.get("GATE") == "true"
    server = e.get("GITHUB_SERVER_URL", "https://github.com")
    run_url = f"{server}/{env['repository']}/actions/runs/{env['run_id']}"
    gh = GitHub(e.get("GITHUB_API_URL", "https://api.github.com"), e.get("GITHUB_TOKEN", ""), env["repository"])
    try:
        meta, report = load(e.get("ARTIFACT_DIR", ""), env, gh)
        if not env["dry_run"]:
            check_pull(gh.call("GET", f"/pulls/{meta['pr_number']}"), meta, env)
        out = check_output(meta, report, run_url, gate)
        check = {"name": CHECK_NAME, "status": "completed", "conclusion": conclusion(meta, report, gate), "output": out, "details_url": run_url}
        if env["dry_run"]:
            print(json.dumps(check, indent=1))
            print(comment_body(meta, report, run_url, run_url, gate))
            return 0
        made = gh.upsert_check(meta["head_sha"], meta["pr_number"], check)
        gh.upsert_comment(meta["pr_number"], comment_body(meta, report, run_url, made.get("html_url", run_url), gate))
        print(f"published on #{meta['pr_number']} at {meta['head_sha']}: {check['conclusion']}")
        return 0
    except Skip as why:
        print(f"::notice::not published: {why}")
        return 0
    except Invalid as why:
        # Refused: nothing from the artifact is published. The message names
        # the broken rule, never the artifact's text.
        print(f"::error::refused the report of run {env['run_id']}: {why}")
        return 1
    except urllib.error.HTTPError as error:
        print(f"::error::GitHub API error {error.code} on {error.url.split('?')[0]}")
        return 1


if __name__ == "__main__":
    sys.exit(main())
