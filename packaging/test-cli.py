#!/usr/bin/env python3
"""Verify that the packaged CLI can create, reopen, and query a real index."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile


binary = Path(sys.argv[1]).resolve(strict=True)
version = sys.argv[2]
actual_version = subprocess.check_output([binary, "--version"], text=True).strip()
assert actual_version == f"findwiz-cli {version}", actual_version

with tempfile.TemporaryDirectory(prefix="findwiz-package-") as directory:
    root = Path(directory)
    fixture = root / "files with spaces"
    fixture.mkdir()
    filename = "findwiz-package-check.txt"
    sample = fixture / filename
    sample.write_text("FindWiz", encoding="utf-8")
    cli = [binary, "--state-dir", root / "state", "--json"]

    indexed = json.loads(subprocess.check_output([*cli, "index", fixture], text=True))
    assert indexed["roots"] == 1 and indexed["skipped"] == 0, indexed

    found = json.loads(subprocess.check_output([*cli, "search", filename], text=True))
    files = [Path(hit["path"]).resolve() for hit in found["results"] if hit["kind"] == "file"]
    assert files == [sample.resolve()], found

print(f"{binary.name} {version} indexed and found {filename}.")
