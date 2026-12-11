#!/usr/bin/env python3
"""Write the third-party notices of the release binaries.

    python3 -I scripts/third-party-notices.py --out THIRD-PARTY-NOTICES.txt

It lists what `cargo tree` says goes into `brok` on every release platform, at
the versions of `Cargo.lock`, with the license files of each crate, and the
native code Cargo does not see as a package of its own. It uses the standard
library and cargo only. The release workflow ships the file and CI runs it on
every change, so it fails, and so do they, when the notices cannot be written:
a license that is not accepted below, a crate with no license text to be found,
or an ONNX Runtime version that does not match the one pinned here.
"""

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# The targets and cargo features of .github/workflows/release.yml.
TARGETS = {
    "x86_64-unknown-linux-gnu": ["--features", "vendored-openssl"],
    "aarch64-unknown-linux-gnu": [],
    "aarch64-apple-darwin": [],
    "x86_64-apple-darwin": ["--no-default-features", "--features", "ast,wasm"],
    "x86_64-pc-windows-msvc": [],
}

# Licenses brok may ship. Adding one is a decision: read its obligations first.
ACCEPTED = {
    "0BSD",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "ISC",
    "MIT",
    "MIT-0",
    "MPL-2.0",  # weak copyleft, per file: its source must stay obtainable
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
}

LICENSE_FILE = re.compile(r"(?i)^(licen[sc]e|copying|copyright|notice|unlicense)")

# Native sources inside a crate, with a license of their own.
NESTED = {
    "openssl-src": ["openssl/LICENSE.txt"],
    "zstd-sys": ["zstd/LICENSE"],
}

# ONNX Runtime is downloaded and linked by the `ort-sys` crate. Its license and
# notices are read from this commit of microsoft/onnxruntime, checked by hash.
# When `ort` moves to another ONNX Runtime, update all four values.
ORT_VERSION = "1.31.0"
ORT_COMMIT = "402979ac1bef89dcd55add41eaa7277c407599eb"
ORT_FILES = {
    "LICENSE": "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c",
    "ThirdPartyNotices.txt": "143764b952fdb1a7c69ce653bfba74a7744d6a8a573bfb73e235fba356c83de3",
}

MIT_TEXT = """MIT License

Copyright (c) {holders}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


class Failure(Exception):
    pass


def accepted(expression: str) -> bool:
    """Whether an SPDX expression can be met with accepted licenses only."""
    # Old manifests write `MIT/Apache-2.0` for `MIT OR Apache-2.0`.
    tokens = re.findall(r"\(|\)|[^\s()]+", expression.replace("/", " OR "))
    position = 0

    def peek() -> str:
        return tokens[position] if position < len(tokens) else ""

    def take() -> str:
        nonlocal position
        token = peek()
        position += 1
        return token

    def either() -> bool:
        result = both()
        while peek() == "OR":
            take()
            result = both() or result
        return result

    def both() -> bool:
        result = one()
        while peek() == "AND":
            take()
            result = one() and result
        return result

    def one() -> bool:
        token = take()
        if token == "(":
            result = either()
            if take() != ")":
                raise Failure(f"cannot read the license expression: {expression}")
            return result
        if token in ("", ")", "AND", "OR", "WITH"):
            raise Failure(f"cannot read the license expression: {expression}")
        if peek() == "WITH":
            take()
            token = f"{token} WITH {take()}"
        return token in ACCEPTED

    result = either()
    if position != len(tokens):
        raise Failure(f"cannot read the license expression: {expression}")
    return result


def cargo(*args: str) -> str:
    # Run outside the repository: a polyrepo `.cargo/config.toml` above it would
    # replace the published brok-sdk, which is what releases are built with.
    with tempfile.TemporaryDirectory() as elsewhere:
        command = ["cargo", *args, "--locked", "--manifest-path", str(ROOT / "Cargo.toml")]
        done = subprocess.run(command, cwd=elsewhere, stdout=subprocess.PIPE, encoding="utf-8")
    if done.returncode:
        raise Failure(f"cargo {args[0]} failed")
    return done.stdout


def shipped_crates() -> set:
    """`(name, version)` of every crate linked into `brok` on some platform."""
    found = set()
    for target, features in TARGETS.items():
        tree = cargo(
            "tree", "-p", "brok-cli", "--target", target, "--edges", "normal",
            "--prefix", "none", "--format", "{p}", *features,
        )
        for line in tree.splitlines():
            parts = line.split()
            if len(parts) >= 2:
                found.add((parts[0], parts[1].lstrip("v")))
    return found


def read_text(path: Path) -> str:
    text = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
    return text.strip("\n") + "\n"


def own_files(package: dict) -> list:
    """`(file name, text)` of the license files a crate ships."""
    root = Path(package["manifest_path"]).parent
    paths = {p for p in root.iterdir() if p.is_file() and LICENSE_FILE.match(p.name)}
    if package.get("license_file"):
        paths.add(root / package["license_file"])
    for nested in NESTED.get(package["name"], []):
        if not (root / nested).is_file():
            raise Failure(f"{package['name']}: {nested} is missing")
        paths.add(root / nested)
    return [(p.relative_to(root).as_posix(), read_text(p)) for p in sorted(paths)]


def license_texts(package: dict, packages: list) -> list:
    """The license texts of a crate, borrowed or standard when it ships none."""
    files = own_files(package)
    if files:
        return files
    # A crate of a larger project often leaves the license at the project root:
    # take it from a sibling under the same license.
    for other in packages:
        if (
            package["repository"]
            and other["repository"] == package["repository"]
            and other["license"] == package["license"]
        ):
            files = own_files(other)
            if files:
                return [(f"{name} (from {other['name']} {other['version']}, same project)", text) for name, text in files]
    # The Apache license with the LLVM exception is one standard text, which
    # names no copyright holder: any crate under it carries the same one.
    if package["license"] == "Apache-2.0 WITH LLVM-exception":
        for other in packages:
            if other["license"] == package["license"]:
                files = [f for f in own_files(other) if f[0].upper().startswith("LICENSE")]
                if files:
                    return [(f"{name} (from {other['name']} {other['version']})", text) for name, text in files]
    options = re.split(r"\s+OR\s+|/", package["license"] or "")
    if "Apache-2.0" in [o.strip() for o in options]:
        return [("Apache-2.0 (standard text)", read_text(ROOT / "scripts" / "third-party" / "Apache-2.0.txt"))]
    if package["license"] == "MIT":
        holders = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in package["authors"])
        return [("MIT (standard text)", MIT_TEXT.format(holders=holders or f"the {package['name']} authors"))]
    raise Failure(f"{package['name']} {package['version']}: no license text for {package['license']}")


def onnx_runtime(packages: dict, shipped: set) -> list:
    sys_crates = [packages[key] for key in shipped if key[0] == "ort-sys"]
    if not sys_crates:
        raise Failure("ort-sys is no longer shipped: remove ONNX Runtime from the notices")
    for package in sys_crates:
        table = Path(package["manifest_path"]).parent / "build" / "download" / "dist.tsv"
        versions = set(re.findall(r"ms@([0-9]+\.[0-9]+\.[0-9]+)", table.read_text(encoding="utf-8")))
        if versions != {ORT_VERSION}:
            raise Failure(f"ort-sys downloads ONNX Runtime {sorted(versions)}, the notices pin {ORT_VERSION}")
    texts = []
    for name, expected in ORT_FILES.items():
        url = f"https://raw.githubusercontent.com/microsoft/onnxruntime/{ORT_COMMIT}/{name}"
        for attempt in range(5):
            try:
                request = urllib.request.Request(url, headers={"User-Agent": "brokspace-notices"})
                with urllib.request.urlopen(request, timeout=60) as response:
                    data = response.read()
                break
            except OSError as error:
                if attempt == 4:
                    raise Failure(f"cannot download {url}: {error}")
                time.sleep(5 * (attempt + 1))
        found = hashlib.sha256(data).hexdigest()
        if found != expected:
            raise Failure(f"{url}: sha256 {found}, expected {expected}")
        text = data.decode("utf-8", errors="replace").lstrip("﻿").replace("\r\n", "\n")
        texts.append((name, text.strip("\n") + "\n"))
    return texts


def heading(title: str) -> str:
    return f"\n{'=' * 78}\n{title}\n{'=' * 78}\n\n"


def notices() -> str:
    metadata = json.loads(cargo("metadata", "--format-version", "1", "--features", "brok-cli/vendored-openssl"))
    packages = {(p["name"], p["version"]): p for p in metadata["packages"]}
    by_name = sorted(metadata["packages"], key=lambda p: (p["name"], p["version"]))
    shipped = shipped_crates()
    # openssl-src is a build dependency, but the OpenSSL it holds is linked in.
    if any(name == "openssl-sys" for name, _ in shipped):
        sources = [key for key in packages if key[0] == "openssl-src"]
        if not sources:
            raise Failure("openssl-sys is shipped but openssl-src was not found")
        shipped.update(sources)

    third_party = []
    for key in sorted(shipped):
        package = packages.get(key)
        if package is None:
            raise Failure(f"{key[0]} {key[1]} is not in cargo metadata")
        if package["source"] is not None:
            third_party.append(package)

    rejected = [
        f"{p['name']} {p['version']}: {p['license'] or 'no SPDX license'}"
        for p in third_party
        if not (p["license"] and accepted(p["license"]))
    ]
    if rejected:
        raise Failure("licenses that are not accepted:\n  " + "\n  ".join(rejected))

    texts = {}  # text -> the components it belongs to
    for package in third_party:
        for file_name, text in license_texts(package, by_name):
            texts.setdefault(text, []).append(f"{package['name']} {package['version']}: {file_name}")

    out = [
        "THIRD-PARTY NOTICES\n\n",
        "brok is licensed under MIT. Its release binaries and packages\n",
        "also contain the third-party software listed here, under its own licenses.\n",
        "The list covers all release platforms together: a component may be absent\n",
        "from the binary of one of them. Written by scripts/third-party-notices.py\n",
        "from the Cargo.lock of the release.\n",
    ]
    copyleft = [p for p in third_party if "MPL-2.0" in p["license"]]
    if copyleft:
        out.append(heading("Mozilla Public License 2.0: where to get the source code"))
        for p in copyleft:
            out.append(
                f"{p['name']} {p['version']} is used unmodified. Its source code:\n"
                f"  https://crates.io/api/v1/crates/{p['name']}/{p['version']}/download\n"
            )
    out.append(heading("Rust crates"))
    for p in third_party:
        out.append(
            f"{p['name']} {p['version']} ({p['license']})\n"
            f"  https://crates.io/crates/{p['name']}/{p['version']}\n"
        )
    out.append(heading("Rust standard library"))
    out.append(
        "Linked into every binary. Copyright (c) The Rust Project Developers,\n"
        "MIT OR Apache-2.0: https://github.com/rust-lang/rust\n\n"
    )
    out.append(read_text(ROOT / "scripts" / "third-party" / "Apache-2.0.txt"))
    out.append(heading(f"ONNX Runtime {ORT_VERSION} (not in the macOS x86_64 binary)"))
    out.append("https://github.com/microsoft/onnxruntime\n")
    for name, text in onnx_runtime(packages, shipped):
        out.append(f"\n---- {name} ----\n\n{text}")
    out.append(heading("Built-in skills"))
    out.append(read_text(ROOT / "skills" / "CREDITS.md"))
    out.append(heading("License texts of the Rust crates and the native code in them"))
    for text, users in sorted(texts.items(), key=lambda item: item[1]):
        out.append("-" * 78 + "\n" + "".join(f"{user}\n" for user in users) + "-" * 78 + "\n\n" + text + "\n")
    return "".join(out)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    try:
        text = notices()
    except Failure as failure:
        print(f"third-party notices: {failure}", file=sys.stderr)
        sys.exit(1)
    args.out.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {args.out} ({len(text.encode('utf-8'))} bytes)")


if __name__ == "__main__":
    main()
