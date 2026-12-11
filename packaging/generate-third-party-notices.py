#!/usr/bin/env python3
"""Write a release notice for the packages selected by Cargo for one target."""

import argparse
import json
import os
import re
import subprocess
from pathlib import Path
from urllib.parse import urlsplit


ROOT = Path(__file__).resolve().parents[1]
SUPPLEMENTS = ROOT / "packaging" / "third-party"
LICENSE_NAME = re.compile(
    r"^(?:licen[cs]es?|copying|copyright|notice|unlicen[cs]e|ofl|ufl)(?:$|[-_.])",
    re.IGNORECASE,
)
TEXT_SUFFIXES = {"", ".txt", ".md", ".rst", ".adoc", ".markdown"}
PACKAGE_IDENTITY = re.compile(r"^([a-zA-Z0-9_-]+) v(\S+)")
FONT_NOTICES = {
    "fonts/emoji-icon-font-mit-license.txt": "emoji-icon-font.ttf",
    "fonts/Hack-Regular.txt": "Hack-Regular.ttf",
    "fonts/OFL.txt": "NotoEmoji-Regular.ttf",
    "fonts/UFL.txt": "Ubuntu-Light.ttf",
}


def cargo(command, args, offline):
    flags = ["--locked", "--color", "never"]
    if offline:
        flags.append("--offline")
    return subprocess.check_output(
        ["cargo", command, *flags, *args], cwd=ROOT, encoding="utf-8"
    )


def release_packages(target, features, offline):
    # Cargo metadata can resolve optional dependencies that the release feature
    # graph never builds. Cargo tree gives the target's active packages.
    feature_flags = ["--features", features] if features else []
    tree = cargo("tree", [
        "--target", target, "--edges", "normal,build", "--prefix", "none", "--format", "{p}",
        *feature_flags,
    ], offline)
    identities = set()
    for line in filter(str.strip, tree.splitlines()):
        identity = PACKAGE_IDENTITY.match(line)
        if not identity:
            raise ValueError("unexpected entry in the Cargo release tree")
        identities.add(identity.groups())
    metadata = json.loads(cargo("metadata", [
        "--format-version", "1", "--filter-platform", target,
        *feature_flags,
    ], offline))
    root_id = metadata["resolve"]["root"]
    if not root_id:
        raise ValueError("the Cargo manifest must select a release package")
    packages = {}
    for package in metadata["packages"]:
        identity = (package["name"], package["version"])
        if identity not in identities:
            continue
        if identity in packages:
            raise ValueError(f"multiple Cargo sources match {identity[0]} {identity[1]}")
        packages[identity] = package
    if missing := identities.difference(packages):
        raise ValueError(f"Cargo metadata has no entries for {sorted(missing)}")
    return [
        packages[identity] for identity in sorted(packages)
        if packages[identity]["id"] != root_id
    ]


def packaged_notice(path):
    if not (
        LICENSE_NAME.match(path.name)
        or path.parent.name.lower() in {"licenses", "notices"}
    ):
        return False
    # Some archives use LICENSE.APACHE, LICENSE.MIT or LICENSE.chromium.
    suffix = path.suffix.lower()
    text = suffix in TEXT_SUFFIXES or (
        path.name.lower().startswith("license.")
        and suffix in {".apache", ".mit", ".chromium", ".bsd", ".zlib"}
    )
    return text and path.is_file()


def read_text(path):
    try:
        return path.read_text(encoding="utf-8-sig").strip("\n")
    except UnicodeDecodeError:
        return path.read_text(encoding="cp1252").strip("\n")


def github_repository(package):
    url = urlsplit(package["repository"] or "")
    if url.hostname != "github.com":
        return None
    parts = url.path.strip("/").split("/")
    if len(parts) < 2:
        return None
    return f"{parts[0]}/{parts[1].removesuffix('.git')}".lower()


def package_notices(package, sources):
    directory = Path(package["manifest_path"]).resolve().parent
    files = {path for path in directory.rglob("*") if packaged_notice(path)}
    if declared := package["license_file"]:
        files.add(directory / declared)
    if package["name"] == "epaint_default_fonts":
        fonts = {
            path.name for path in (directory / "fonts").iterdir()
            if path.suffix.lower() in {".ttf", ".otf", ".woff", ".woff2"}
        }
        if fonts != set(FONT_NOTICES.values()):
            raise ValueError("epaint's bundled font list differs from the verified notices")
        files.update(directory / path for path in FONT_NOTICES)

    documents = []
    for path in sorted(files):
        relative = path.resolve().relative_to(directory).as_posix()
        label = f"{relative} (bundled font: {FONT_NOTICES[relative]})" if relative in FONT_NOTICES else relative
        documents.append((label, read_text(path)))

    # Crates from upstream workspaces sometimes omit the repository's license
    # when published. Only add checked-in copies for reviewed source revisions.
    vcs_file = directory / ".cargo_vcs_info.json"
    commit = json.loads(vcs_file.read_text(encoding="utf-8"))["git"]["sha1"] if vcs_file.is_file() else None
    repository = github_repository(package)
    rule = next((rule for rule in sources.get(repository, []) if commit in rule["revisions"]), None)
    if rule:
        for upstream, snapshot in rule["files"].items():
            url = f"https://github.com/{repository}/blob/{commit}/{upstream}"
            documents.append((url, read_text(SUPPLEMENTS / snapshot)))
    if package["name"] == "khronos_api":
        # These registry XML copyright blocks are used to generate GL bindings.
        for path in ("api/xml/gl.xml", "api/xml/glx.xml", "api/xml/wgl.xml", "api_egl/api/egl.xml"):
            registry = read_text(directory / path)
            comment = next((
                left or right
                for left, right in re.findall(r"<comment>(.*?)</comment>|<!--(.*?)-->", registry, re.DOTALL)
                if "Copyright" in (left or right)
            ), None)
            if not comment:
                raise ValueError(f"expected a Khronos registry copyright block in {path}")
            documents.append((f"{path} (registry notice)", comment.strip("\n")))
    if not documents:
        if rule and "note" in rule:
            return [], rule["note"]
        raise ValueError(f"no license text found for {package['name']} {package['version']}")
    return documents, rule.get("note") if rule else None


def rust_standard_library_notice():
    version = subprocess.check_output(
        [os.environ.get("RUSTC", "rustc"), "--version", "--verbose"],
        cwd=ROOT, encoding="utf-8",
    )
    fields = dict(line.split(": ", 1) for line in version.splitlines() if ": " in line)
    release = fields["release"]
    commit = fields["commit-hash"]
    ref = commit if re.fullmatch(r"[a-f0-9]{40}", commit) else release
    notice = [
        f"Rust Standard Library {release}",
        "  Copyright The Rust Project Developers and contributors.",
        "  Apache-2.0 OR MIT, with exceptions described by the Rust Project.",
        f"  Source notice: https://github.com/rust-lang/rust/blob/{ref}/COPYRIGHT",
        "  Detailed attributions: COPYRIGHT-library.html, packaged from the build toolchain.",
    ]
    if re.fullmatch(r"\d+\.\d+\.\d+", release):
        notice.append(f"  Release manifest: https://static.rust-lang.org/dist/channel-rust-{release}.toml")
    return notice


def render(target, packages):
    sources = json.loads((SUPPLEMENTS / "sources.json").read_text(encoding="utf-8"))
    lines = [
        "FindWiz third-party notices",
        f"Release target: {target}",
        "",
        "Third-party components retain the licenses stated by their authors.",
        "FindWiz's project license does not alter those licenses.",
        "This inventory covers the locked Cargo release build, including build tools",
        "and code generators. Identical notice texts are listed once.",
        "",
        *rust_standard_library_notice(),
        "",
    ]
    documents = {}
    for package in packages:
        license_expression = package["license"]
        if not (license_expression or package["license_file"]):
            raise ValueError(f"no license metadata for {package['name']} {package['version']}")
        lines += [
            f"{package['name']} {package['version']}",
            f"  Published license: {license_expression or 'see the declared license file'}",
        ]
        repository = package["repository"]
        if repository and urlsplit(repository).scheme in {"https", "http"}:
            lines.append(f"  Project: {repository}")
        notices, note = package_notices(package, sources)
        if note:
            lines.append(f"  {note}")
        for label, notice in notices:
            number = documents.setdefault(notice, len(documents) + 1)
            lines.append(f"  Text {number}: {label}")
        lines.append("")

    for notice, number in documents.items():
        lines.extend([f"=== Text {number} ===", notice, ""])
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, help="Cargo release target triple")
    parser.add_argument("--features", default="", help="additional Cargo release features")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--offline", action="store_true", help="use only cached Cargo archives")
    args = parser.parse_args()
    try:
        notice = render(args.target, release_packages(args.target, args.features, args.offline))
        with args.output.open("w", encoding="utf-8", newline="\n") as destination:
            destination.write(notice)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Could not generate third-party notices: {error}\n")


if __name__ == "__main__":
    main()

