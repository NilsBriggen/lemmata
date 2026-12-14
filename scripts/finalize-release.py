#!/usr/bin/env python3
"""Collect the per-platform build artifacts into release assets.

Usage: finalize-release.py <artifacts-dir> <out-dir> <version> <tag> <repo>

<artifacts-dir> holds one folder per build job, named after the platform
label (linux_x86_64, linux_aarch64, macos_universal, windows_x86_64), each
containing that job's installers (scripts/package-app.sh), and one folder per command-line
build, named cli_<label>, holding lemmata-cli_<version>_<label>.tar.gz (.zip on
Windows) as scripts/package-cli.sh made it. This script:

  * copies every installer to Lemmata_<version>_<label><ext>
  * copies the command-line archives as they are
  * writes the app's updater manifest from the .sig files: latest.json for a
    plain X.Y.Z version, beta.json for a pre-release (X.Y.Z-beta.N). Only
    latest.json reaches the stable channel (through lemmata.briggen.dev); the
    app reads beta.json only when the user turned on beta updates
  * writes SHA256SUMS.txt

The names are a contract with the website (docs/website-handoff.md) and the
package-manager templates in packaging/. Change them in all three places.
"""

import hashlib
import json
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path

# Suffix patterns from cargo-packager and cargo-generate-rpm → the extension we publish.
KINDS = [
    (".AppImage", ".AppImage"),
    (".deb", ".deb"),
    (".rpm", ".rpm"),
    (".aarch64.dmg", "_aarch64.dmg"),
    (".x86_64.dmg", "_x86_64.dmg"),
    (".dmg", ".dmg"),
    # Per-architecture macOS update tarballs before the plain one, so the longer suffix wins.
    (".aarch64.app.tar.gz", "_aarch64.app.tar.gz"),
    (".x86_64.app.tar.gz", "_x86_64.app.tar.gz"),
    (".app.tar.gz", ".app.tar.gz"),
    ("-setup.exe", "-setup.exe"),
    (".msi", ".msi"),
]

# Which published file each updater platform downloads.
UPDATER = {
    "linux_x86_64": [("linux-x86_64", ".AppImage")],
    "linux_aarch64": [("linux-aarch64", ".AppImage")],
    "macos_universal": [("darwin-aarch64", "_aarch64.app.tar.gz"), ("darwin-x86_64", "_x86_64.app.tar.gz")],
    "windows_x86_64": [("windows-x86_64", "-setup.exe")],
}


def kind_of(name: str):
    for suffix, ext in KINDS:
        if name.endswith(suffix):
            return ext
    return None


def main() -> None:
    artifacts, out, version, tag, repo = sys.argv[1:6]
    artifacts, out = Path(artifacts), Path(out)
    out.mkdir(parents=True, exist_ok=True)
    signatures: dict[tuple[str, str], str] = {}
    published: list[Path] = []

    for job in sorted(p for p in artifacts.iterdir() if p.is_dir()):
        label = job.name
        # The run's other artifacts (macos-bin-* for the universal app, miktex-pdfs from the
        # Windows tests) aren't for the release; installers come in platform folders.
        if not label.startswith(("cli_", "linux_", "windows_", "macos_")):
            print(f"{label}: not a release platform, skipped")
            continue
        if label.startswith("cli_"):
            platform = label[len("cli_"):]
            archives = [f for f in job.rglob("*") if f.is_file()]
            expected = {f"lemmata-cli_{version}_{platform}{ext}" for ext in (".tar.gz", ".zip")}
            if len(archives) != 1 or archives[0].name not in expected:
                sys.exit(f"{label} should hold one of {sorted(expected)}, not {[a.name for a in archives]}")
            shutil.copy(archives[0], out / archives[0].name)
            published.append(out / archives[0].name)
            print(f"{archives[0].relative_to(artifacts)} -> {archives[0].name}")
            continue
        for f in sorted(job.rglob("*")):
            if not f.is_file():
                continue
            is_sig = f.name.endswith(".sig")
            ext = kind_of(f.name[:-4] if is_sig else f.name)
            if ext is None:
                # A renamed installer would otherwise be missing from the release without a word.
                sys.exit(f"{f.relative_to(artifacts)} matches no known installer name (KINDS)")
            target = out / f"Lemmata_{version}_{label}{ext}"
            if is_sig:
                signatures[(label, ext)] = f.read_text().strip()
                shutil.copy(f, target.with_name(target.name + ".sig"))
            else:
                if target.exists():
                    sys.exit(f"two {ext} files for {label}: {target.name}")
                shutil.copy(f, target)
                published.append(target)
            print(f"{f.relative_to(artifacts)} -> {target.name}{'.sig' if is_sig else ''}")

    if not published:
        sys.exit("no installers found")

    prerelease = "-" in version
    if signatures:
        base = f"https://github.com/{repo}/releases/download/{tag}"
        platforms = {}
        for label, entries in UPDATER.items():
            for platform, ext in entries:
                sig = signatures.get((label, ext))
                if sig:
                    platforms[platform] = {"signature": sig, "url": f"{base}/Lemmata_{version}_{label}{ext}"}
        # A release without a platform would leave that platform's users on the old version.
        missing = [p for entries in UPDATER.values() for p, _ in entries if p not in platforms]
        if missing:
            sys.exit(f"no signed installer for {', '.join(missing)}: the updater manifest would leave them out")
        manifest = {
            "version": version,
            "notes": f"https://github.com/{repo}/releases/tag/{tag}",
            "pub_date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "platforms": platforms,
        }
        # Stable users only ever see latest.json; a beta must never be named that.
        name = "beta.json" if prerelease else "latest.json"
        (out / name).write_text(json.dumps(manifest, indent=2) + "\n")
        print(f"wrote {name} for {', '.join(platforms)}")
    else:
        sys.exit("no .sig files, so no updater manifest (TAURI_SIGNING_PRIVATE_KEY secret not set?)")

    lines = []
    for f in sorted(out.iterdir()):
        if f.name == "SHA256SUMS.txt":
            continue
        digest = hashlib.sha256(f.read_bytes()).hexdigest()
        lines.append(f"{digest}  {f.name}")
    (out / "SHA256SUMS.txt").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()
