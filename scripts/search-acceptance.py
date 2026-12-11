#!/usr/bin/env python3
"""Check FindWiz CLI results and measure repeated-process filename search."""

import argparse
import json
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
from time import perf_counter, sleep
import unicodedata


def run(command):
    result = subprocess.run(command, capture_output=True)
    if result.returncode:
        raise RuntimeError(f"{command[0]} exited {result.returncode}: "
                           f"{os.fsdecode(result.stderr).strip()}")
    return result.stdout


def findwiz(cli, state_dir, *arguments):
    return json.loads(run([cli, "--state-dir", state_dir, "--json", *arguments]))


def search(cli, state_dir, query, limit=1_000):
    return findwiz(cli, state_dir, "--limit", str(limit), "search", "--", query)["results"]


def path_key(path):
    path = os.path.normcase(os.path.normpath(path))
    if os.name == "nt" and path.startswith("\\\\?\\"):
        path = path[4:]
        if path.startswith("unc\\"):
            path = "\\\\" + path[4:]
    return unicodedata.normalize("NFC", path)


def caseless(text):
    return unicodedata.normalize("NFC", unicodedata.normalize("NFD", text).casefold())


def actual_hits(results):
    return [(path_key(hit["path"]), hit["kind"]) for hit in results]


def expected_hits(entries, query):
    needle = caseless(query)
    return {(path_key(path), kind) for path, kind in entries
            if needle in caseless(path.name)} if needle else set()


def check_hits(results, expected, description):
    actual = set(results)
    if actual != expected or len(actual) != len(results):
        missing = sorted(expected - actual)[:3]
        extra = sorted(actual - expected)[:3]
        raise AssertionError(f"{description}: got {len(results)}, expected {len(expected)}. "
                             f"Missing examples: {missing}. Extra examples: {extra}.")


def make_files(parent, names):
    for name in names:
        (parent / name).touch()


def check_fixture(cli, workspace):
    primary = workspace / "checks" / "p Files å"
    secondary = workspace / "checks" / "s Files"
    state_dir = workspace / "check-state"
    named_directory = primary / "directory-only-token"
    ignored_directory = primary / ".ignored"
    for directory in (primary, secondary, named_directory, ignored_directory):
        directory.mkdir(parents=True, exist_ok=True)
    make_files(primary, ["rank-me", "rank-me-earlier.txt", "try-rank-me-later.txt",
                         "Straße-Tabelle.txt", "CAFÉ-A.png", "Cafe\u0301-B.png",
                         "cafe-C.png", "[literal].txt", ".hidden-token.txt",
                         "m[at]ch.txt", "ФОТО.jpg", "データ.json", "--literal-flag.txt",
                         "L'été 2025.txt"])
    make_files(secondary, ["RANK-ME-secondary.csv", "FOTO.jpg", "other-root.txt"])
    make_files(named_directory, ["nested.txt"])
    make_files(ignored_directory, ["ignored-token.log"])
    (primary / ".gitignore").write_text(".ignored/\n", encoding="utf-8")
    unix_checks = []
    if os.name == "posix":
        external = workspace / "outside"
        external.mkdir()
        make_files(external, ["outside-boundary-marker.txt"])
        (primary / "directory-link").symlink_to(external, target_is_directory=True)
    if sys.platform.startswith("linux"):
        native_path = os.path.join(os.fsencode(primary), b"raw-\xff-filename.txt")
        with open(native_path, "xb"):
            pass

    random_source = random.Random(212)
    for batch in range(13):
        folder = primary / f"group-{batch:02}"
        folder.mkdir()
        for item in range(80):
            adjective = random_source.choice(("Hex", "text", "atlas", "Astro", "WIZ"))
            extension = random_source.choice((".txt", ".csv", ".PDF", ".log", ""))
            (folder / f"{adjective}_{item:03}{extension}").touch()

    entries = [(path, "symlink" if path.is_symlink() else "directory" if path.is_dir() else "file")
               for root in (primary, secondary) for path in root.rglob("*")]
    build = findwiz(cli, state_dir, "index", primary, secondary)
    if build["roots"] != 2 or build["skipped"] != 0:
        raise AssertionError(f"Expected two complete indexed roots, received {build}")

    queries = ("rank-me", "rank-me-secondary", "directory-only-token", "nested.txt",
               "STRASSE", "Café", "CAFE\u0301", "cafe", "[literal]", "[at]", ".png",
               "фото", "データ", "hidden-token", "ignored-token", ".gitignore",
               "other-root", "Wiz", "astro_0", ".pdf", "atex", "group-0", "z-nomatch",
               "é", "zz", ".p", "--literal-flag", "L'ÉTÉ 2025")
    for query in queries:
        check_hits(actual_hits(search(cli, state_dir, query)),
                   expected_hits(entries, query), repr(query))
    if os.name == "posix":
        check_hits(actual_hits(search(cli, state_dir, "directory-link")),
                   {(path_key(primary / "directory-link"), "symlink")}, "symlink entry")
        check_hits(actual_hits(search(cli, state_dir, "outside-boundary-marker")), set(),
                   "symlink traversal boundary")
        unix_checks.append("symlink boundary")
    if sys.platform.startswith("linux"):
        native = search(cli, state_dir, "raw-")
        if len(native) != 1 or bytes(native[0]["path_bytes"]) != native_path:
            raise AssertionError(f"Expected a lossless native filename in the CLI JSON: {native}")
        unix_checks.append("lossless native Unix filename")

    ranked = search(cli, state_dir, "rank-me", 3)
    if len(ranked) != 3 or Path(ranked[0]["path"]).name != "rank-me":
        raise AssertionError(f"Expected the exact result first in the limited query: {ranked}")
    if not all(caseless(Path(hit["path"]).name).startswith("rank-me") for hit in ranked[1:]):
        raise AssertionError(f"Expected prefix results before substring results: {ranked}")
    for _ in range(3):
        if ranked != search(cli, state_dir, "rank-me", 3):
            raise AssertionError("Identical process invocations changed the limited result order")

    (primary / "rank-me").rename(primary / "born-after-rebuild")
    (secondary / "FOTO.jpg").unlink()
    findwiz(cli, state_dir, "rebuild")
    check_hits(actual_hits(search(cli, state_dir, "born-after-rebuild")),
               {(path_key(primary / "born-after-rebuild"), "file")}, "rebuilt rename")
    if any(Path(hit["path"]).name == "rank-me" for hit in search(cli, state_dir, "rank-me")):
        raise AssertionError("Rebuild retained an obsolete path")
    check_hits(actual_hits(search(cli, state_dir, "FOTO.jpg")), set(), "rebuilt deletion")

    findwiz(cli, state_dir, "index", secondary)
    check_hits(actual_hits(search(cli, state_dir, "born-after-rebuild")), set(), "replaced root")
    check_hits(actual_hits(search(cli, state_dir, "other-root")),
               {(path_key(secondary / "other-root.txt"), "file")}, "retained root")

    primary_alias = primary.with_name(primary.name.upper())
    nested_alias = named_directory.with_name(named_directory.name.upper())
    if not primary_alias.exists() or not primary_alias.samefile(primary):
        primary_alias = primary
    if os.name != "nt" or not nested_alias.exists() or not nested_alias.samefile(named_directory):
        nested_alias = named_directory
    build = findwiz(cli, state_dir, "index", primary, primary_alias, nested_alias)
    if build["roots"] != 2 or build["skipped"] != 0:
        raise AssertionError(f"Expected two distinct overlapping roots, received {build}")
    check_hits(actual_hits(search(cli, state_dir, "nested.txt")),
               {(path_key(named_directory / "nested.txt"), "file")}, "overlapping roots")

    return {"differential_queries": len(queries), "entries_checked": len(entries),
            "checks": ["literal basename matching", "canonical Unicode caseless matching",
                       "files and directories", "multiple roots", "hidden and ignored entries",
                       "ranking and stable limits", "rebuild after rename and deletion",
                       "root replacement", "root alias deduplication and overlapping roots"] + unix_checks}


def wait_for(predicate, description, timeout=15):
    started = perf_counter()
    while perf_counter() - started < timeout:
        if predicate():
            return round((perf_counter() - started) * 1_000, 3)
        sleep(0.1)
    raise AssertionError(f"Timed out waiting for {description}")


def check_background(cli, workspace):
    root = workspace / "watched"
    state_dir = root / "private-state"
    root.mkdir()
    original = root / "marker-before-rename.txt"
    renamed = root / "marker-after-rename.txt"
    extra = root / "marker-created.txt"
    original.touch()
    build = findwiz(cli, state_dir, "index", root)
    if build["entries"] != 1 or build["skipped"] != 0:
        raise AssertionError(f"Index should contain just the marker file: {build}")
    check_hits(actual_hits(search(cli, state_dir, "index.sqlite3")), set(), "state exclusion")

    # A worker starting with a saved index must catch changes made while it was off.
    initial = root / "marker-before-worker.txt"
    initial.touch()
    arguments = [cli, "--state-dir", state_dir, "background"]
    with tempfile.TemporaryFile() as logs:
        with subprocess.Popen(arguments, stdout=subprocess.DEVNULL, stderr=logs) as worker:
            try:
                wait_for(lambda: findwiz(cli, state_dir, "status")["background_running"],
                         "the background lock")
                wait_for(lambda: bool(search(cli, state_dir, initial.name)), "startup catch-up")
                subprocess.run(arguments, check=True, timeout=4, capture_output=True)
                original.rename(renamed)
                extra.touch()
                initial.unlink()
                expected = {(path_key(path), "file") for path in (renamed, extra)}
                refreshed_ms = wait_for(
                    lambda: set(actual_hits(search(cli, state_dir, "marker-"))) == expected,
                    "watch-driven create, rename and deletion")
                check_hits(actual_hits(search(cli, state_dir, "marker-")), expected, "watched changes")
                recased = extra.with_name(extra.name.upper())
                extra.rename(recased)
                wait_for(lambda: [Path(hit["path"]).name for hit in
                                 search(cli, state_dir, extra.name)] == [recased.name],
                         "a case-only rename with one result")
                check_hits(actual_hits(search(cli, state_dir, "private-state")), set(),
                           "state exclusion after watched changes")
                database = state_dir / "index.sqlite3"
                sleep(1)
                written = database.stat().st_mtime_ns
                sleep(6)
                if database.stat().st_mtime_ns != written:
                    raise AssertionError("The background process refreshed its own unchanged state")
                if worker.poll() is not None:
                    raise AssertionError(f"Background process stopped with code {worker.returncode}")
            except Exception:
                logs.seek(0)
                recorded = os.fsdecode(logs.read()).strip()
                if recorded:
                    print(recorded, file=sys.stderr)
                raise
            finally:
                if worker.poll() is None:
                    worker.terminate()
                    worker.wait(timeout=10)
    if findwiz(cli, state_dir, "status")["background_running"]:
        raise AssertionError("CLI did not release its background lock when the process stopped")
    return {"watch_refresh_ms": refreshed_ms, "checks": ["isolated background process",
            "single instance", "startup catch-up", "create, rename and deletion", "state exclusion",
            "case-only rename", "idle stability"]}


def rg_search(rg, data_dir, query):
    # Benchmark queries contain only ASCII letters and hyphens, with no glob metacharacters.
    result = subprocess.run([rg, "--no-config", "--files", "--hidden", "--no-ignore", "--null",
                             "--iglob", f"*{query}*", data_dir], capture_output=True)
    if result.returncode not in (0, 1) or result.stderr:
        raise RuntimeError(f"ripgrep exited {result.returncode}: "
                           f"{os.fsdecode(result.stderr).strip()}")
    return result.stdout


def timed(action, *args):
    started = perf_counter()
    result = action(*args)
    return (perf_counter() - started) * 1_000, result


def benchmark(cli, rg, workspace, count, repeats):
    data_dir = workspace / "benchmark"
    state_dir = workspace / "bench-state"
    filenames_per_folder = 200
    queries = {"absent-token": set(), "unique-token": set(), "sparse-token": set(),
               "common-token": set(), "qu": set()}
    # Use empty files. Both products match names and the timed queries need no file contents.
    started = perf_counter()
    for first in range(0, count, filenames_per_folder):
        directory = data_dir / f"batch-{first // filenames_per_folder:05}"
        directory.mkdir(parents=True)
        for number in range(first, min(first + filenames_per_folder, count)):
            tokens = []
            if number == count // 2:
                tokens.append("unique-token")
            if number % 1_000 == 0:
                tokens.append("sparse-token")
            if number % 100 == 0:
                tokens.append("common-token")
            suffix = "-" + "-".join(tokens) if tokens else ""
            path = directory / f"record-{number:07}{suffix}.DATA"
            path.touch()
            for token in tokens:
                queries[token].add((path_key(path), "file"))
            if "unique-token" in tokens:
                queries["qu"].add((path_key(path), "file"))
    fixture_ms = (perf_counter() - started) * 1_000

    build_ms, build = timed(findwiz, cli, state_dir, "index", data_dir)
    if build["roots"] != 1 or build["skipped"] != 0:
        raise AssertionError(f"Benchmark fixture was incompletely indexed: {build}")

    all_samples = {query: {"findwiz": [], "ripgrep": []} for query in queries}
    for trial in range(1 + repeats):
        for query, expected in queries.items():
            def measure_findwiz():
                # Time through the end of stdout capture. Parse and compare outside the timer.
                invocation = [cli, "--state-dir", state_dir, "--json", "search", query,
                              "--limit", str(max(1, len(expected)))]
                elapsed, output = timed(run, invocation)
                check_hits(actual_hits(json.loads(output)["results"]), expected, f"FindWiz {query}")
                all_samples[query]["findwiz"].append(elapsed)

            def measure_ripgrep():
                elapsed, output = timed(rg_search, rg, data_dir, query)
                paths = [(path_key(os.fsdecode(path)), "file") for path in output.split(b"\0") if path]
                check_hits(paths, expected, f"ripgrep {query}")
                all_samples[query]["ripgrep"].append(elapsed)

            commands = (measure_findwiz, measure_ripgrep)
            for measure in (reversed(commands) if trial % 2 else commands):
                measure()

    records = {}
    for query, tools in all_samples.items():
        records[query] = {"matches": len(queries[query])}
        for tool, measurements in tools.items():
            records[query][tool] = {"first_pass_ms": round(measurements[0], 3),
                                    "warm_median_ms": round(statistics.median(measurements[1:]), 3),
                                    "warm_samples_ms": [round(ms, 3) for ms in measurements[1:]]}
    return {"files": count, "folders": (count + filenames_per_folder - 1) // filenames_per_folder,
            "ripgrep_version": run([rg, "--version"]).decode().splitlines()[0],
            "fixture_ms": round(fixture_ms, 3), "build_ms": round(build_ms, 3),
            "index_entries": build["entries"],
            "state_bytes": sum(file.stat().st_size for file in state_dir.rglob("*") if file.is_file()),
            "queries": records}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True, help="Path to release findwiz-cli executable")
    parser.add_argument("--fixture-parent", type=Path, default=Path(tempfile.gettempdir()),
                        help="Existing directory on the filesystem to test")
    parser.add_argument("--files", type=int, default=100_000, help="Number of benchmark files")
    parser.add_argument("--repeats", type=int, default=7, help="Warm samples per tool and query")
    parser.add_argument("--rg", default="rg", help="Ripgrep command or path")
    parser.add_argument("--check-background", action="store_true", help="Also exercise the file watcher")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--check-only", action="store_true")
    modes.add_argument("--benchmark-only", action="store_true")
    args = parser.parse_args()
    if args.files < 1 or args.repeats < 1:
        parser.error("--files and --repeats must be positive")
    rg = shutil.which(args.rg)
    if not args.check_only and rg is None:
        parser.error("Ripgrep is required for the benchmark. Pass --rg or use --check-only.")

    cli = args.cli.resolve(strict=True)
    parent = args.fixture_parent.resolve(strict=True)
    report = {"findwiz_version": run([cli, "--version"]).decode().strip()}
    with tempfile.TemporaryDirectory(prefix="findwiz-acceptance-", dir=parent) as workspace:
        workspace = Path(workspace)
        if workspace.resolve(strict=True).parent != parent:
            raise RuntimeError(f"Temporary directory escaped fixture parent: {workspace}")
        if not args.benchmark_only:
            report["correctness"] = check_fixture(cli, workspace)
        if args.check_background:
            report["background"] = check_background(cli, workspace)
        if not args.check_only:
            report["benchmark"] = benchmark(cli, rg, workspace, args.files, args.repeats)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
