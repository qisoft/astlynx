"""Synchronize the Astlynx release version. Requires Python 3.11+."""

import argparse
import json
from pathlib import Path
import re
import subprocess
import tomllib

FILES = ("Cargo.toml", "Cargo.lock", "package.json")
SEMVER = r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
RELEASE = re.compile(rf"chore\(release\): v({SEMVER})")


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def current():
    package = tomllib.loads(Path(FILES[0]).read_text())["package"]
    locked = tomllib.loads(Path(FILES[1]).read_text())["package"]
    npm = json.loads(Path(FILES[2]).read_text())
    versions = [item["version"] for item in locked
                if item["name"] == "astlynx" and "source" not in item]
    version = package["version"]
    if (package["name"] != "astlynx" or npm["name"] != "astlynx"
            or not re.fullmatch(SEMVER, version)
            or versions != [version] or npm["version"] != version):
        raise SystemExit("Expected matching Astlynx versions in " + ", ".join(FILES))
    return version


def bump(version, message):
    major, minor, patch = map(int, version.split("."))
    subject, _, body = message.partition("\n")
    # GitHub merge commits put the PR title on the first nonempty body line.
    if subject.startswith("Merge pull request #") and body.strip():
        subject = body.strip().splitlines()[0]
    header = re.match(r"([\w-]+)(?:\([^)]+\))?(!)?:\s", subject)
    if header and header[1] == "docs":
        return version
    if (header and header[2]) or re.search(r"^BREAKING[ -]CHANGE:\s", body, re.M):
        return f"{major + 1}.0.0"
    if header and header[1] == "feat":
        return f"{major}.{minor + 1}.0"
    return f"{major}.{minor}.{patch + 1}"


def planned(version):
    # A newer successful run can cover several pushes. Count each integration
    # once, even when jobs finish out of order or a previous run failed.
    last = git("log", "--first-parent", "-1", "--format=%H",
               "--extended-regexp", "--grep=^chore\\(release\\): v[0-9]+\\.[0-9]+\\.[0-9]+$",
               "--author=github-actions\\[bot\\]@users.noreply.github.com")
    if last:
        marker = RELEASE.fullmatch(git("show", "-s", "--format=%s", last))
        if not marker or marker[1] != version:
            raise SystemExit("Unexpected release commit or manual version change")
        commits = git("rev-list", "--first-parent", "--reverse", f"{last}..HEAD").split()
    else:
        first = git("log", "--first-parent", "-1", "--diff-filter=A",
                    "--format=%H", "--", "scripts/version.py")
        if not first:
            raise SystemExit("Missing version history. Fetch full history first.")
        commits = [first] + git("rev-list", "--first-parent", "--reverse",
                                f"{first}..HEAD").split()
    for commit in commits:
        version = bump(version, git("show", "-s", "--format=%B", commit))
    return version


def write(old, new):
    # Preserve comments, formatting and dependency versions in the lockfile.
    patterns = (
        r'(?m)^\[package\]\nname = "astlynx"\nversion = "',
        r'(?m)^\[\[package\]\]\nname = "astlynx"\nversion = "',
        r'(?m)^  "version": "',
    )
    updates = {}
    for filename, prefix in zip(FILES, patterns):
        text = Path(filename).read_text()
        updated, count = re.subn(prefix + re.escape(old) + '"',
                                 lambda m: m[0][:-len(old)-1] + new + '"', text)
        if count != 1:
            raise SystemExit(f"Cannot safely update {filename}")
        updates[filename] = updated
    for filename, updated in updates.items():
        Path(filename).write_text(updated)
    if current() != new:
        raise SystemExit("Version verification failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["check", "plan", "apply"])
    action = parser.parse_args().action
    version = current()
    if action != "check":
        target = planned(version)
        if action == "apply" and version != target:
            write(version, target)
        version = target
    print(version)


if __name__ == "__main__":
    main()
