"""Tests of pr_review_publish.py (brokspace/brok#175): what it refuses, what it
skips, and that a second run updates instead of adding. No network.

    python3 -I .github/scripts/test_pr_review_publish.py
"""

import contextlib
import importlib.util
import io
import json
import os
import re
import unittest
import urllib.error
import zipfile
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
FIXTURES = HERE.parents[1] / "crates" / "brok-core" / "tests" / "fixtures" / "review"

_spec = importlib.util.spec_from_file_location("publisher", HERE / "pr_review_publish.py")
pub = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(pub)

REPO = "octo/repo"
BASE, HEAD, NEWER = "a" * 40, "b" * 40, "c" * 40


def a_report(findings=1, head=HEAD):
    finding = {
        "fingerprint": "00" * 16,
        "rule_id": "secrets/secret-value",
        "category": "security",
        "severity": "error",
        "confidence": "low",
        "kind": "observed",
        "title": "An added value looks like a secret",
        "explanation": "Only a pattern matched.",
        "location": {"path": "src/app.py", "start_line": 3, "end_line": 3},
        "evidence": ["x"],
        "provenance": {"analyzer": "secrets", "kind": "rule"},
    }
    return {
        "schema_version": 1,
        "tool": {"name": "brok", "version": "0.0.0"},
        "target": {"kind": "range", "base": BASE, "head": head},
        "status": "complete",
        "summary": {
            "files": 1,
            "findings": {"error": findings, "warning": 0, "note": 0},
            "highest_severity": "error" if findings else None,
        },
        "findings": [finding] * findings,
    }


def a_metadata(head=HEAD, **changes):
    meta = {
        "metadata_version": 1,
        "repository": REPO,
        "pr_number": 7,
        "base_sha": BASE,
        "head_sha": head,
        "merge_base": BASE,
        "brok_version": "v0.0.0",
        "exit_code": 1,
        "run_id": "100",
        "run_attempt": "1",
    }
    meta.update(changes)
    return meta


class FakeGitHub(pub.GitHub):
    """The API calls the publisher makes, over lists in memory."""

    def __init__(self, report=None, meta=None, pull_head=HEAD, state="open"):
        super().__init__("https://api.invalid", "token", REPO)
        self.pull = {
            "state": state,
            "base": {"repo": {"full_name": REPO}},
            "head": {"sha": pull_head, "repo": {"full_name": REPO}},
        }
        self.upload(report or a_report(), meta or a_metadata())
        self.checks, self.comments = [], []

    def upload(self, report, meta):
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w") as zf:
            zf.writestr("report.json", json.dumps(report))
            zf.writestr("metadata.json", json.dumps(meta))
        self.zip = buffer.getvalue()

    def call(self, method, path, body=None, raw=False):
        if "/artifacts?" in path:
            return {"artifacts": [{"id": 1, "name": pub.ARTIFACT, "size_in_bytes": len(self.zip)}]}
        if path.endswith("/zip"):
            return self.zip
        if path.startswith("/pulls/"):
            return self.pull
        if "/check-runs?" in path:
            sha = path.split("/")[2]
            return {"check_runs": [c for c in self.checks if c["head_sha"] == sha]}
        if method == "GET":
            return list(self.comments)
        if path == "/check-runs":
            self.checks.append(dict(body, id=len(self.checks) + 1, app={"slug": "github-actions"}, writes=1))
            return self.checks[-1]
        if path.startswith("/check-runs/"):
            check = self.checks[int(path.rsplit("/", 1)[1]) - 1]
            check.update(body, writes=check["writes"] + 1)
            return check
        if path.startswith("/issues/comments/"):
            comment = self.comments[int(path.rsplit("/", 1)[1]) - 1]
            comment.update(body, writes=comment["writes"] + 1)
            return comment
        self.comments.append(dict(body, id=len(self.comments) + 1, user={"login": pub.BOT_LOGIN}, writes=1))
        return self.comments[-1]


def publish(fake, run_head=HEAD, gate="", run_id="100"):
    env = {
        "GITHUB_REPOSITORY": REPO,
        "RUN_ID": run_id,
        "RUN_HEAD_SHA": run_head,
        "RUN_HEAD_REPOSITORY": REPO,
        "GATE": gate,
    }
    out = io.StringIO()
    with mock.patch.dict(os.environ, env, clear=True), mock.patch.object(pub, "GitHub", lambda *_: fake):
        with contextlib.redirect_stdout(out):
            code = pub.main()
    return code, out.getvalue()


class Publishing(unittest.TestCase):
    def test_a_rerun_updates_the_same_check_and_comment(self):
        fake = FakeGitHub()
        self.assertEqual(publish(fake)[0], 0)
        fake.upload(a_report(findings=0), a_metadata(exit_code=0))
        self.assertEqual(publish(fake)[0], 0)
        self.assertEqual([c["writes"] for c in fake.checks], [2])
        self.assertEqual([c["writes"] for c in fake.comments], [2])
        self.assertEqual(fake.checks[0]["conclusion"], "success")

    def test_a_force_push_gets_a_new_check_and_keeps_one_comment(self):
        fake = FakeGitHub()
        publish(fake)
        fake.pull["head"]["sha"] = NEWER
        fake.upload(a_report(head=NEWER), a_metadata(head=NEWER))
        self.assertEqual(publish(fake, run_head=NEWER)[0], 0)
        self.assertEqual([c["head_sha"] for c in fake.checks], [HEAD, NEWER])
        self.assertEqual(len(fake.comments), 1)

    def test_a_stale_report_or_a_closed_pr_publishes_nothing(self):
        for fake in (FakeGitHub(pull_head=NEWER), FakeGitHub(state="closed")):
            code, out = publish(fake)
            self.assertEqual(code, 0)
            self.assertIn("not published", out)
            self.assertEqual(fake.checks + fake.comments, [])

    def test_a_report_for_something_else_is_refused(self):
        cases = [
            FakeGitHub(meta=a_metadata(repository="octo/other")),
            FakeGitHub(meta=a_metadata(run_id="101")),
            FakeGitHub(report=a_report(head=NEWER)),
            FakeGitHub(meta=a_metadata(merge_base=NEWER)),
        ]
        for fake in cases:
            code, out = publish(fake)
            self.assertEqual(code, 1, out)
            self.assertIn("refused", out)
            self.assertEqual(fake.checks + fake.comments, [])

    def test_the_gate_decides_whether_findings_fail_the_check(self):
        for gate, conclusion in (("", "neutral"), ("true", "failure")):
            fake = FakeGitHub()
            publish(fake, gate=gate)
            self.assertEqual(fake.checks[0]["conclusion"], conclusion)


    def test_accepted_findings_are_noted_but_never_fail_the_check(self):
        report = a_report(findings=0)
        quiet = dict(a_report()["findings"][0], suppression={"source": "baseline", "reason": "made-up value"})
        report["findings"] = [quiet]
        fake = FakeGitHub(report=report, meta=a_metadata(exit_code=0))
        self.assertEqual(publish(fake, gate="true")[0], 0)
        self.assertEqual(fake.checks[0]["conclusion"], "success")
        self.assertEqual(fake.checks[0]["output"]["annotations"], [])
        for text in (fake.checks[0]["output"]["summary"], fake.comments[0]["body"]):
            self.assertIn("1 accepted finding (suppressed", text)
            self.assertIn("No findings.", text)
        # A new finding next to an accepted one still fails the gate.
        report = a_report(findings=1)
        report["findings"].append(quiet)
        fake = FakeGitHub(report=report)
        publish(fake, gate="true")
        self.assertEqual(fake.checks[0]["conclusion"], "failure")
        self.assertEqual(len(fake.checks[0]["output"]["annotations"]), 1)

    def test_two_pull_requests_with_one_head_keep_their_own_check(self):
        fake = FakeGitHub()
        publish(fake)
        fake.upload(a_report(findings=0), a_metadata(pr_number=8, exit_code=0))
        publish(fake)
        self.assertEqual([c["external_id"] for c in fake.checks], ["pr-7", "pr-8"])
        self.assertEqual([c["conclusion"] for c in fake.checks], ["neutral", "success"])
        fake.upload(a_report(), a_metadata())
        publish(fake)
        self.assertEqual([c["writes"] for c in fake.checks], [2, 1])


class Escaping(unittest.TestCase):
    """GitHub links what it decodes: no report string may leave anything it
    turns into a mention, a reference or math (checked with its Markdown API)."""

    JOINED = {
        "@octocat": "&#64;\u2060octocat",
        "@octo/team": "&#64;\u2060octo/team",
        "a@example.com": "a&#64;\u2060example\\.com",
        "#1": "\\#\u20601",
        "octo/repo#2": "octo/repo\\#\u20602",
        "GH-3": "GH\\-\u20603",
        "gh-3": "gh\\-\u20603",
        "https://github.com/o/r/issues/1": "https\\://github\\.com/o/r/issues/\u20601",
        "github.com/o/r/Pull/22": "github\\.com/o/r/Pull/\u206022",
        "//github.com/o/r/discussions/4": "//github\\.com/o/r/discussions/\u20604",
        "$x$": "\u2060$\u2060x\u2060$\u2060",
    }
    # Where a link could start: nothing but a joiner may stand between.
    LIVE = re.compile(r"(&#64;|@|\\#|(?i:GH\\-)|(?i:issues|pull|discussions)/)(?=[A-Za-z0-9])")

    def test_what_github_would_link_is_broken_up(self):
        for text, escaped in self.JOINED.items():
            with self.subTest(text):
                self.assertEqual(pub.esc(text), escaped)

    def test_entities_stay_whole(self):
        self.assertEqual(pub.esc("it's \"a\" <b> & c"), "it&#39;s &quot;a&quot; &lt;b&gt; &amp; c")

    def test_every_report_string_reaches_markdown_escaped(self):
        hostile = "@octocat #1 GH-2 o/r/issues/3 $x$"
        report = a_report()
        report["status"] = hostile
        report["analyzers"] = [{"id": hostile, "status": hostile}]
        report["findings"][0]["title"] = hostile
        report["findings"][0]["location"]["path"] = "@octocat/#1/GH-2/issues/3/credentials"
        meta = a_metadata(brok_version=hostile)
        summary = pub.check_output(meta, report, "https://run.invalid", False)["summary"]
        comment = pub.comment_body(meta, report, "https://run.invalid", "https://check.invalid", False)
        for markdown in (summary, comment):
            self.assertIn("octocat", markdown)
            self.assertIsNone(self.LIVE.search(markdown), markdown)
            self.assertNotRegex(markdown, r"(?<!\u2060)\$|\$(?!\u2060)")


class Contract(unittest.TestCase):
    """The publisher accepts and refuses what `Report::from_json` does."""

    def read(self, path):
        return pub.validate_report(pub._strict_json(path.read_bytes(), path.name))

    def test_valid_fixtures(self):
        found = sorted(FIXTURES.glob("valid/*.json"))
        self.assertTrue(found)
        for path in found:
            with self.subTest(path.name):
                self.read(path)

    def test_invalid_fixtures(self):
        found = sorted(FIXTURES.glob("invalid/*.json"))
        self.assertTrue(found)
        for path in found:
            with self.subTest(path.name), self.assertRaises(pub.Invalid):
                self.read(path)


class Retries(unittest.TestCase):
    def call(self, method, codes):
        """Calls the API; each of `codes` answers one try with that error."""
        left = list(codes)

        def urlopen(req, timeout):
            if left:
                raise urllib.error.HTTPError(req.full_url, left.pop(0), "no", {}, None)
            return io.BytesIO(b"{}")

        with mock.patch.object(pub.urllib.request, "urlopen", urlopen), mock.patch.object(pub.time, "sleep"):
            result = pub.GitHub("https://api.invalid", "t", REPO).call(method, "/x")
        return result, left

    def test_a_read_is_tried_again_on_a_server_error(self):
        self.assertEqual(self.call("GET", [503, 502]), ({}, []))

    def test_writes_client_errors_and_the_third_failure_are_not(self):
        for method, codes in (("POST", [503]), ("PATCH", [503]), ("GET", [404]), ("GET", [503, 503, 503])):
            with self.subTest(method=method, codes=codes), self.assertRaises(urllib.error.HTTPError):
                self.call(method, codes)


if __name__ == "__main__":
    unittest.main()
