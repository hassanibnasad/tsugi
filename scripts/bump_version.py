#!/usr/bin/env python3
"""
SemVer validation and bumping helper for the tsugi workspace.

Keeps `[workspace.package].version` in `Cargo.toml`, internal package versions
in `Cargo.lock`, headings in `CHANGELOG.md`, and optional release tags (`vX.Y.Z`)
synchronized from a single command.
"""

import argparse
import datetime as dt
import re
import sys
from pathlib import Path
from typing import Optional, Tuple

SEMVER_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-([0-9A-Za-z.-]+))?(?:\+([0-9A-Za-z.-]+))?$"
)
WORKSPACE_SECTION_RE = re.compile(r"^\[workspace\.package\]\s*$")
ANY_SECTION_RE = re.compile(r"^\[.*\]\s*$")
VERSION_LINE_RE = re.compile(r'^(\s*version\s*=\s*)"([^"]+)"(.*)$')
INTERNAL_PACKAGES = {"tsugi-cli", "tsugi-core"}


def validate_semver(version: str) -> str:
    """Validate that `version` conforms to Semantic Versioning (without leading `v`)."""
    cleaned = version.strip()
    if not SEMVER_RE.match(cleaned):
        raise ValueError(f"Invalid SemVer string '{version}' (expected X.Y.Z without leading 'v')")
    return cleaned


def read_workspace_version(cargo_toml: Path) -> str:
    """Read `[workspace.package].version` from root `Cargo.toml`."""
    in_ws_pkg = False
    for line in cargo_toml.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if WORKSPACE_SECTION_RE.match(stripped):
            in_ws_pkg = True
            continue
        if in_ws_pkg and ANY_SECTION_RE.match(stripped):
            break
        if in_ws_pkg:
            m = VERSION_LINE_RE.match(line)
            if m:
                return m.group(2)
    raise ValueError(f"Could not find [workspace.package].version in {cargo_toml}")


def _read_text_preserve_eol(path: Path) -> Tuple[str, str, bool]:
    """Read UTF-8 text preserving exact line endings; return `(raw, newline, trailing_nl)`."""
    with path.open("r", encoding="utf-8", newline="") as f:
        raw = f.read()
    newline = "\r\n" if "\r\n" in raw else "\n"
    trailing_nl = raw.endswith(("\n", "\r\n"))
    return raw, newline, trailing_nl


def _write_text_preserve_eol(path: Path, lines: list, newline: str, trailing_nl: bool) -> None:
    """Write lines with the exact line-ending sequence without OS newline translation."""
    updated = newline.join(lines) + (newline if trailing_nl else "")
    with path.open("w", encoding="utf-8", newline="") as f:
        f.write(updated)


def replace_workspace_version(cargo_toml: Path, new_version: str, dry_run: bool = False) -> Tuple[str, bool]:
    """Update `[workspace.package].version` in `Cargo.toml`; return `(old_version, changed)`."""
    raw, newline, trailing_nl = _read_text_preserve_eol(cargo_toml)
    lines = raw.splitlines()

    in_ws_pkg = False
    old_version: Optional[str] = None
    changed = False
    out_lines = []

    for line in lines:
        stripped = line.strip()
        if WORKSPACE_SECTION_RE.match(stripped):
            in_ws_pkg = True
        elif in_ws_pkg and ANY_SECTION_RE.match(stripped):
            in_ws_pkg = False

        if in_ws_pkg and old_version is None:
            m = VERSION_LINE_RE.match(line)
            if m:
                old_version = m.group(2)
                if old_version != new_version:
                    line = f'{m.group(1)}"{new_version}"{m.group(3)}'
                    changed = True
        out_lines.append(line)

    if old_version is None:
        raise ValueError(f"Could not find [workspace.package].version in {cargo_toml}")

    if changed and not dry_run:
        _write_text_preserve_eol(cargo_toml, out_lines, newline, trailing_nl)

    return old_version, changed


def read_lockfile_package_versions(cargo_lock: Path) -> dict:
    """Return `{package_name: version}` for internal tsugi crates in `Cargo.lock`."""
    found = {}
    current_pkg: Optional[str] = None
    in_pkg = False

    for line in cargo_lock.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped == "[[package]]":
            in_pkg = True
            current_pkg = None
            continue
        if in_pkg and stripped.startswith("[") and stripped != "[[package]]":
            in_pkg = False
            current_pkg = None
            continue
        if not in_pkg:
            continue

        if stripped.startswith("name = "):
            name = stripped.split("=", 1)[1].strip().strip('"')
            current_pkg = name if name in INTERNAL_PACKAGES else None
        elif current_pkg and stripped.startswith("version = "):
            ver = stripped.split("=", 1)[1].strip().strip('"')
            found[current_pkg] = ver
            current_pkg = None

    return found


def update_lockfile_versions(cargo_lock: Path, new_version: str, dry_run: bool = False) -> bool:
    """Update `tsugi-cli` and `tsugi-core` versions in `Cargo.lock`."""
    if not cargo_lock.is_file():
        return False

    raw, newline, trailing_nl = _read_text_preserve_eol(cargo_lock)
    lines = raw.splitlines()

    in_pkg = False
    target_pkg: Optional[str] = None
    changed = False
    out_lines = []

    for line in lines:
        stripped = line.strip()
        if stripped == "[[package]]":
            in_pkg = True
            target_pkg = None
        elif in_pkg and stripped.startswith("[") and stripped != "[[package]]":
            in_pkg = False
            target_pkg = None
        elif in_pkg and stripped.startswith("name = "):
            name = stripped.split("=", 1)[1].strip().strip('"')
            target_pkg = name if name in INTERNAL_PACKAGES else None
        elif in_pkg and target_pkg:
            m = VERSION_LINE_RE.match(line)
            if m:
                if m.group(2) != new_version:
                    line = f'{m.group(1)}"{new_version}"{m.group(3)}'
                    changed = True
                target_pkg = None
        out_lines.append(line)

    if changed and not dry_run:
        _write_text_preserve_eol(cargo_lock, out_lines, newline, trailing_nl)

    return changed


def has_changelog_heading(changelog_path: Path, version: str) -> bool:
    """Return True if `CHANGELOG.md` contains a heading for `version` (`## [X.Y.Z]`)."""
    if not changelog_path.is_file():
        return False
    pattern = re.compile(rf"^## \[{re.escape(version)}\](?:\s|$)")
    return any(pattern.match(line.strip()) for line in changelog_path.read_text(encoding="utf-8").splitlines())


def update_changelog(changelog_path: Path, new_version: str, release_date: str, dry_run: bool = False) -> bool:
    """Insert `## [X.Y.Z] - YYYY-MM-DD` beneath `## [Unreleased]` if missing."""
    if has_changelog_heading(changelog_path, new_version):
        return False

    raw, newline, trailing_nl = _read_text_preserve_eol(changelog_path)
    lines = raw.splitlines()

    heading = f"## [{new_version}] - {release_date}"
    out_lines = []
    inserted = False

    for line in lines:
        out_lines.append(line)
        if not inserted and line.strip().lower() == "## [unreleased]":
            out_lines.append("")
            out_lines.append(heading)
            inserted = True

    if not inserted:
        out_lines.append("")
        out_lines.append(heading)

    if not dry_run:
        _write_text_preserve_eol(changelog_path, out_lines, newline, trailing_nl)

    return True


def check_parity(repo_root: Path, expected_tag: Optional[str] = None) -> None:
    """Verify Cargo.toml, Cargo.lock, CHANGELOG.md, and optional `vX.Y.Z` tag agree."""
    cargo_toml = repo_root / "Cargo.toml"
    cargo_lock = repo_root / "Cargo.lock"
    changelog = repo_root / "CHANGELOG.md"

    ws_version = validate_semver(read_workspace_version(cargo_toml))

    if cargo_lock.is_file():
        lock_versions = read_lockfile_package_versions(cargo_lock)
        missing = sorted(INTERNAL_PACKAGES - set(lock_versions.keys()))
        if missing:
            raise ValueError(f"Missing workspace crate(s) in {cargo_lock}: {', '.join(missing)}")
        mismatched = {k: v for k, v in lock_versions.items() if v != ws_version}
        if mismatched:
            raise ValueError(
                f"Cargo.lock version mismatch vs Cargo.toml ({ws_version}): {mismatched}"
            )

    if not has_changelog_heading(changelog, ws_version):
        raise ValueError(
            f"{changelog} does not contain a '## [{ws_version}]' release section"
        )

    if expected_tag is not None:
        tag = expected_tag.strip()
        if not tag.startswith("v"):
            raise ValueError(f"Release tag '{tag}' must start with 'v' (e.g. v{ws_version})")
        tag_version = validate_semver(tag[1:])
        if tag_version != ws_version:
            raise ValueError(
                f"Git tag '{tag}' resolves to {tag_version}, which does not match Cargo.toml version {ws_version}"
            )

    print(f"[+] Version parity verified: {ws_version}" + (f" (tag {expected_tag})" if expected_tag else ""))


def main() -> None:
    parser = argparse.ArgumentParser(description="Validate or bump SemVer across tsugi Cargo and changelog files")
    parser.add_argument("new_version", nargs="?", help="New SemVer string (without leading 'v', e.g. 0.2.0)")
    parser.add_argument("--check", action="store_true", help="Verify version parity across Cargo.toml, Cargo.lock, and CHANGELOG.md")
    parser.add_argument("--tag", default=None, help="Verify that tag matches Cargo.toml (e.g. v0.1.0)")
    parser.add_argument("--date", default=dt.date.today().isoformat(), help="Release date for CHANGELOG.md (YYYY-MM-DD)")
    parser.add_argument("--dry-run", action="store_true", help="Preview changes without modifying files")
    parser.add_argument("--root", default=str(Path(__file__).resolve().parent.parent), help="Repository root path")
    args = parser.parse_args()

    repo_root = Path(args.root).resolve()

    if args.check:
        if args.new_version:
            parser.error("Do not pass positional new_version together with --check")
        try:
            check_parity(repo_root, expected_tag=args.tag)
        except ValueError as err:
            print(f"[!] Version parity check failed: {err}", file=sys.stderr)
            sys.exit(1)
        return

    if not args.new_version:
        parser.error("Specify either a target SemVer version (e.g. 0.2.0) or --check")

    try:
        target = validate_semver(args.new_version)
        cargo_toml = repo_root / "Cargo.toml"
        cargo_lock = repo_root / "Cargo.lock"
        changelog = repo_root / "CHANGELOG.md"

        old_ver, toml_changed = replace_workspace_version(cargo_toml, target, dry_run=args.dry_run)
        lock_changed = update_lockfile_versions(cargo_lock, target, dry_run=args.dry_run)
        cl_changed = update_changelog(changelog, target, args.date, dry_run=args.dry_run) if changelog.is_file() else False

        prefix = "[dry-run] " if args.dry_run else ""
        print(f"{prefix}[*] Version bump: {old_ver} -> {target}")
        print(f"{prefix}    - Cargo.toml updated:   {toml_changed}")
        print(f"{prefix}    - Cargo.lock updated:   {lock_changed}")
        print(f"{prefix}    - CHANGELOG.md updated: {cl_changed}")
        if not args.dry_run:
            check_parity(repo_root, expected_tag=f"v{target}")
            print(f"\n[+] Ready to commit & tag: git tag -a v{target} -m \"Release v{target}\"")
    except ValueError as err:
        print(f"[!] Error: {err}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
