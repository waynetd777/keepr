# Copyright © 2026 Wayne Davies. Free software under the GNU General Public License, version 3 or later.
# See LICENSE for the full text.
# SPDX-License-Identifier: GPL-3.0-or-later

"""Publishes a release in one go: bumps the version (tools/bump_version.py, once the current one
has a release), builds the app, has Apple notarise it (tools/notarize.py), makes the DMG with the
update files and notarises that too, commits the bump as "<Name> <version>", pushes, creates the
GitHub release with the DMG and the update files, then installs the app in /Applications and opens
it again if it was running. Publishing the release starts .github/workflows/windows-release.yml,
which adds the Windows installer and its update entry a few minutes later (tools/update_windows.py).

    make release NOTES="What's new"                 # shown in the app's update offer and on the release
    make release NOTES="…" VERSION=1.1.0            # a minor or major step
    make release NOTES="…" INSTALL=0                # without installing it here
    make release NOTES="…" DRY_RUN=1                # print the steps, change nothing

Refuses to start without NOTES, without signing.local's Developer ID certificate and notarytool
profile (tools/notarize.py), or while the working tree has changes other than a bump left by an
earlier try, so what's released is what's committed. After a failure, run it again: a version with
no release yet is kept, so it carries on with the same one.
"""

import json
import os
import shlex
import subprocess
import sys
from pathlib import Path

from bump_version import released

ROOT = Path(__file__).resolve().parent.parent
NAME = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text())["productName"]
OUT = "src-tauri/target/release/bundle/dmg"
INSTALLED = f"/Applications/{NAME}.app"
# What tools/bump_version.py changes, and all the release commits.
BUMPED = ["src-tauri/tauri.conf.json", "package.json", "package-lock.json", "src-tauri/Cargo.toml", "src-tauri/Cargo.lock"]
DRY_RUN = os.environ.get("DRY_RUN", "") not in ("", "0")
# Added to every release's notes: how to install, and how to get past Windows' first-run warning.
# The Windows installer is added by .github/workflows/windows-release.yml once the release is published.
FIRST_RUN = (
    "\n### Installing\n\n"
    "**Mac** (macOS 13 or later): open `Keepr.dmg` and drag Keepr onto Applications. It's signed"
    " and notarised by Apple, so it opens like any other Mac app.\n\n"
    "**Windows** (10 or 11, 64-bit): run `Keepr_x64-setup.exe` (added to the release a few minutes"
    " after it is published). If Windows says it protected your PC, click **More info**, then"
    " **Run anyway**: the app isn't code-signed. It installs for you alone, with no administrator"
    " password.\n"
)


def run(*cmd):
    print("+", shlex.join(cmd), flush=True)
    if not DRY_RUN:
        subprocess.run(cmd, cwd=ROOT, check=True)


def output(*cmd):
    return subprocess.run(cmd, cwd=ROOT, check=True, capture_output=True, text=True).stdout


def version():
    old = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text())["version"]
    if not DRY_RUN:
        return old
    major, minor, patch = old.split(".")  # what make app's bump would make it
    return os.environ.get("VERSION") or (f"{major}.{minor}.{int(patch) + 1}" if released(old) else old)


def running():
    """Whether the installed app is open: its binary with no arguments, not the command line."""
    lines = output("ps", "-axo", "args=").splitlines()
    return f"{INSTALLED}/Contents/MacOS/{NAME}" in (line.strip() for line in lines)


def main():
    notes = os.environ.get("NOTES", "").strip()
    if not notes:
        sys.exit('release: say what\'s new: make release NOTES="…" (the update offer and the release show it)')
    changed = [line[3:] for line in output("git", "status", "--porcelain").splitlines() if line[3:] not in BUMPED]
    if changed:
        sys.exit("release: commit or stash these first, so what's released is what's committed:\n  " + "\n  ".join(changed))
    run("python3", "tools/notarize.py", "check")  # before the bump, so a missing profile stops nothing half-done
    run("make", "--no-print-directory", "app")
    run("python3", "tools/notarize.py", "app")  # stapled before make dmg packs it for the updater
    run("make", "--no-print-directory", "dmg")  # which gives NOTES to tools/update_files.py
    run("python3", "tools/notarize.py", "dmg")
    v = version()
    title = f"{NAME} {v}"
    if DRY_RUN or output("git", "status", "--porcelain", "--", *BUMPED):
        run("git", "commit", "-q", "-m", title, "--", *BUMPED)
    run("git", "push", "-q", "origin", "HEAD")
    head = "HEAD" if DRY_RUN else output("git", "rev-parse", "HEAD").strip()
    dash = NAME.replace(" ", "-")
    files = [f"{OUT}/{dash}.dmg", f"{OUT}/{dash}.app.tar.gz", f"{OUT}/latest.json"]
    run("gh", "release", "create", f"v{v}", *files, "--target", head, "--title", title, "--notes", notes + "\n" + FIRST_RUN)
    if os.environ.get("INSTALL", "1") != "0":
        was_running = running()
        run("make", "--no-print-directory", "-o", "app", "install-app")
        if was_running:
            run("open", INSTALLED)
    print(f"released {title}")


if __name__ == "__main__":
    main()
