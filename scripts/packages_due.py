#!/usr/bin/env python3
"""Which package channels are behind the latest releases.

Prints `brok_tag=`, `agent_tag=`, `apt=` and `homebrew=` lines (also appended
to $GITHUB_OUTPUT when set). A channel is due when it does not offer the latest
stable release of both brok and brok-agent. Anything that cannot be read is an
error: nothing is published on a guess.
"""

import json
import os
import re
import urllib.request

PROGRAMS = ("brok", "brok-agent")
APT = "https://apt.brokspace.org/dists/stable/main/binary-{arch}/Packages"
FORMULA = "https://raw.githubusercontent.com/brokspace/homebrew-brok/main/Formula/{name}.rb"


def read(url: str, token: str | None = None) -> str:
    headers = {"User-Agent": "brokspace-package-publisher"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=30) as response:
        return response.read().decode("utf-8")


def latest(program: str) -> str:
    url = f"https://api.github.com/repos/brokspace/{program}/releases/latest"
    tag = json.loads(read(url, os.environ.get("GH_TOKEN")))["tag_name"]
    if not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
        raise SystemExit(f"unexpected release tag of {program}: {tag}")
    return tag


def apt_versions(packages: str) -> set[tuple[str, str]]:
    """`(package, version)` of every entry of an APT `Packages` index."""
    found = set()
    for entry in packages.split("\n\n"):
        fields = dict(line.split(": ", 1) for line in entry.splitlines() if ": " in line and not line.startswith(" "))
        if "Package" in fields:
            found.add((fields["Package"], fields.get("Version", "")))
    return found


def formula_tags(formula: str) -> set[str]:
    """The release tags a formula downloads from."""
    return set(re.findall(r"/releases/download/(v[^/]+)/", formula))


def main() -> None:
    tags = {program: latest(program) for program in PROGRAMS}
    apt = any(
        (program, tag[1:]) not in apt_versions(read(APT.format(arch=arch)))
        for arch in ("amd64", "arm64")
        for program, tag in tags.items()
    )
    homebrew = any(formula_tags(read(FORMULA.format(name=program))) != {tag} for program, tag in tags.items())
    lines = [
        f"brok_tag={tags['brok']}",
        f"agent_tag={tags['brok-agent']}",
        f"apt={str(apt).lower()}",
        f"homebrew={str(homebrew).lower()}",
    ]
    print("\n".join(lines))
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
