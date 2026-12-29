#!/usr/bin/env python3
"""
Generate and validate Scoop, Homebrew, and WinGet package manifests for tsugi.

Usage:
  python scripts/update_manifests.py --version 0.4.0 --sha256-json '{"windows-x86_64":"...", ...}'
  python scripts/update_manifests.py --version 0.4.0   # fetches .sha256 from GitHub Release
  python scripts/update_manifests.py --check           # offline parity check against Cargo.toml
"""

import argparse
import json
import re
import sys
import urllib.request
from pathlib import Path
from typing import Dict

REPO = "hassanibnasad/tsugi"
ARCHIVES = {
    "windows-x86_64": "tsugi-windows-x86_64.zip",
    "linux-x86_64": "tsugi-linux-x86_64.tar.gz",
    "macos-arm64": "tsugi-macos-arm64.tar.gz",
    "macos-x86_64": "tsugi-macos-x86_64.tar.gz",
}
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
SEMVER_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?$")


def read_workspace_version(cargo_toml: Path) -> str:
    in_ws = False
    for line in cargo_toml.read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if s == "[workspace.package]":
            in_ws = True
            continue
        if in_ws and s.startswith("["):
            break
        if in_ws:
            m = re.match(r'^version\s*=\s*"([^"]+)"', s)
            if m:
                return m.group(1)
    raise ValueError(f"Could not find [workspace.package].version in {cargo_toml}")


def normalize_version(raw: str) -> str:
    ver = raw.strip().lstrip("v")
    if not SEMVER_RE.match(ver):
        raise ValueError(f"Invalid SemVer version: {raw!r}")
    return ver


def validate_sha256(name: str, digest: str) -> str:
    clean = digest.strip().lower()
    if not HEX64_RE.match(clean):
        raise ValueError(f"Invalid SHA-256 digest for {name}: {digest!r}")
    return clean


def fetch_checksums(version: str) -> Dict[str, str]:
    tag = f"v{version}"
    out: Dict[str, str] = {}
    for key, archive in ARCHIVES.items():
        url = f"https://github.com/{REPO}/releases/download/{tag}/{archive}.sha256"
        req = urllib.request.Request(url, headers={"User-Agent": "tsugi-manifest-updater"})
        with urllib.request.urlopen(req, timeout=30) as resp:
            line = resp.read().decode("utf-8").strip()
        digest = line.split()[0]
        out[key] = validate_sha256(key, digest)
    return out


def write_lf(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as f:
        f.write(text)


def render_scoop(version: str, hashes: Dict[str, str]) -> str:
    base = f"https://github.com/{REPO}/releases/download/v{version}"
    data = {
        "version": version,
        "description": "Local-first, AI-powered terminal Git diagnostic and resolution assistant",
        "homepage": f"https://github.com/{REPO}",
        "license": "Apache-2.0",
        "architecture": {
            "64bit": {
                "url": f"{base}/{ARCHIVES['windows-x86_64']}",
                "hash": hashes["windows-x86_64"],
            }
        },
        "bin": ["tsugi.exe", "git-tsugi.exe"],
        "notes": [
            "Run 'tsugi setup' once to download the local AI model (~2 GB) and llama.cpp binaries if needed.",
            "Tier-0 fixes, 'tsugi diagnose', 'tsugi pr-ready', 'tsugi recover', and 'tsugi undo' work immediately.",
        ],
        "checkver": "github",
        "autoupdate": {
            "architecture": {
                "64bit": {
                    "url": f"https://github.com/{REPO}/releases/download/v$version/{ARCHIVES['windows-x86_64']}"
                }
            },
            "hash": {"url": "$url.sha256"},
        },
    }
    return json.dumps(data, indent=2) + "\n"


def render_homebrew(version: str, hashes: Dict[str, str]) -> str:
    base = f"https://github.com/{REPO}/releases/download/v{version}"
    return f"""class Tsugi < Formula
  desc "Local-first, AI-powered terminal Git diagnostic and resolution assistant"
  homepage "https://github.com/{REPO}"
  version "{version}"
  license "Apache-2.0"

  on_macos do
    if Hardware::CPU.arm?
      url "{base}/{ARCHIVES['macos-arm64']}"
      sha256 "{hashes['macos-arm64']}"
    else
      url "{base}/{ARCHIVES['macos-x86_64']}"
      sha256 "{hashes['macos-x86_64']}"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "{base}/{ARCHIVES['linux-x86_64']}"
      sha256 "{hashes['linux-x86_64']}"
    end
  end

  def install
    bin.install "tsugi"
    bin.install "git-tsugi"
  end

  def caveats
    <<~EOS
      Run `tsugi setup` once to download the local AI model (~2 GB) and llama.cpp binaries if needed.
      Tier-0 fixes, `tsugi diagnose`, `tsugi pr-ready`, `tsugi recover`, and `tsugi undo` work immediately.
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{{bin}}/tsugi --version")
  end
end
"""


def render_winget_version(version: str) -> str:
    return f"""# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.1.6.0.schema.json
PackageIdentifier: hassanibnasad.tsugi
PackageVersion: {version}
DefaultLocale: en-US
ManifestType: version
ManifestVersion: 1.6.0
"""


def render_winget_installer(version: str, win_hash: str) -> str:
    base = f"https://github.com/{REPO}/releases/download/v{version}"
    return f"""# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.1.6.0.schema.json
PackageIdentifier: hassanibnasad.tsugi
PackageVersion: {version}
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
  - RelativeFilePath: tsugi.exe
    PortableCommandAlias: tsugi
  - RelativeFilePath: git-tsugi.exe
    PortableCommandAlias: git-tsugi
Installers:
  - Architecture: x64
    InstallerUrl: {base}/{ARCHIVES['windows-x86_64']}
    InstallerSha256: {win_hash.upper()}
ManifestType: installer
ManifestVersion: 1.6.0
"""


def render_winget_locale(version: str) -> str:
    return f"""# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.1.6.0.schema.json
PackageIdentifier: hassanibnasad.tsugi
PackageVersion: {version}
PackageLocale: en-US
Publisher: hassanibnasad
PublisherUrl: https://github.com/hassanibnasad
PublisherSupportUrl: https://github.com/{REPO}/issues
PackageName: tsugi
PackageUrl: https://github.com/{REPO}
License: Apache-2.0
LicenseUrl: https://github.com/{REPO}/blob/main/LICENSE
ShortDescription: Local-first, AI-powered terminal Git diagnostic and resolution assistant
Description: >-
  Tsugi diagnoses and resolves Git issues using a deterministic state probe,
  80+ Tier-0 fast-path rules, a grammar-constrained local 1.5B SLM (with
  optional hybrid escalation), hard safety guardrails, and instant rollback
  via 3-parent shadow snapshots.
Tags:
  - git
  - ai
  - cli
  - llm
  - terminal
ReleaseNotesUrl: https://github.com/{REPO}/releases/tag/v{version}
ManifestType: defaultLocale
ManifestVersion: 1.6.0
"""


def write_all_manifests(repo_root: Path, version: str, hashes: Dict[str, str]) -> None:
    write_lf(repo_root / "bucket" / "tsugi.json", render_scoop(version, hashes))
    write_lf(repo_root / "packaging" / "homebrew" / "tsugi.rb", render_homebrew(version, hashes))

    wg_dir = repo_root / "packaging" / "winget" / "manifests" / "h" / "hassanibnasad" / "tsugi" / version
    write_lf(wg_dir / "hassanibnasad.tsugi.yaml", render_winget_version(version))
    write_lf(wg_dir / "hassanibnasad.tsugi.installer.yaml", render_winget_installer(version, hashes["windows-x86_64"]))
    write_lf(wg_dir / "hassanibnasad.tsugi.locale.en-US.yaml", render_winget_locale(version))


def check_manifests(repo_root: Path) -> None:
    version = normalize_version(read_workspace_version(repo_root / "Cargo.toml"))
    expected_tag = f"v{version}"

    # 1. Scoop
    scoop_path = repo_root / "bucket" / "tsugi.json"
    if not scoop_path.is_file():
        raise ValueError(f"Missing Scoop manifest: {scoop_path}")
    scoop = json.loads(scoop_path.read_text(encoding="utf-8"))
    if scoop.get("version") != version:
        raise ValueError(f"Scoop version {scoop.get('version')!r} != Cargo.toml {version!r}")
    win_arch = scoop.get("architecture", {}).get("64bit", {})
    win_hash = validate_sha256("scoop", win_arch.get("hash", ""))
    if expected_tag not in win_arch.get("url", ""):
        raise ValueError(f"Scoop URL does not reference {expected_tag}: {win_arch.get('url')!r}")

    # 2. Homebrew
    brew_path = repo_root / "packaging" / "homebrew" / "tsugi.rb"
    if not brew_path.is_file():
        raise ValueError(f"Missing Homebrew formula: {brew_path}")
    brew_text = brew_path.read_text(encoding="utf-8")
    m = re.search(r'^\s*version\s+"([^"]+)"', brew_text, re.MULTILINE)
    if not m or m.group(1) != version:
        raise ValueError(f"Homebrew version {m.group(1) if m else None!r} != Cargo.toml {version!r}")
    brew_hashes = re.findall(r'^\s*sha256\s+"([0-9a-f]{64})"', brew_text, re.MULTILINE)
    if len(brew_hashes) != 3:
        raise ValueError(f"Expected 3 SHA-256 digests in {brew_path}, found {len(brew_hashes)}")
    if expected_tag not in brew_text:
        raise ValueError(f"Homebrew formula does not reference {expected_tag}")

    # 3. WinGet
    wg_dir = repo_root / "packaging" / "winget" / "manifests" / "h" / "hassanibnasad" / "tsugi" / version
    for fname in (
        "hassanibnasad.tsugi.yaml",
        "hassanibnasad.tsugi.installer.yaml",
        "hassanibnasad.tsugi.locale.en-US.yaml",
    ):
        fpath = wg_dir / fname
        if not fpath.is_file():
            raise ValueError(f"Missing WinGet manifest: {fpath}")
        ftext = fpath.read_text(encoding="utf-8")
        if f"PackageVersion: {version}" not in ftext:
            raise ValueError(f"WinGet manifest {fpath} does not match version {version}")
    inst_text = (wg_dir / "hassanibnasad.tsugi.installer.yaml").read_text(encoding="utf-8")
    wg_m = re.search(r"InstallerSha256:\s*([0-9A-Fa-f]{64})", inst_text)
    if not wg_m or wg_m.group(1).lower() != win_hash:
        raise ValueError("WinGet InstallerSha256 does not match Scoop hash")
    if expected_tag not in inst_text:
        raise ValueError(f"WinGet installer URL does not reference {expected_tag}")

    print(f"[+] Package manifests parity verified: {version} (Scoop, Homebrew, WinGet)")


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate or validate tsugi package manager manifests")
    parser.add_argument("--version", default=None, help="Release version (X.Y.Z, defaults to Cargo.toml)")
    parser.add_argument("--sha256-json", default=None, help="JSON object mapping platform keys to SHA-256 digests")
    parser.add_argument("--check", action="store_true", help="Verify manifests match Cargo.toml offline")
    parser.add_argument("--root", default=str(Path(__file__).resolve().parent.parent), help="Repository root")
    args = parser.parse_args()

    repo_root = Path(args.root).resolve()

    try:
        if args.check:
            check_manifests(repo_root)
            return

        version = normalize_version(args.version or read_workspace_version(repo_root / "Cargo.toml"))
        if args.sha256_json:
            raw = json.loads(args.sha256_json)
            missing = sorted(set(ARCHIVES.keys()) - set(raw.keys()))
            if missing:
                raise ValueError(f"Missing SHA-256 key(s): {', '.join(missing)}")
            hashes = {k: validate_sha256(k, raw[k]) for k in ARCHIVES}
        else:
            hashes = fetch_checksums(version)

        write_all_manifests(repo_root, version, hashes)
        check_manifests(repo_root)
    except ValueError as err:
        print(f"[!] Error: {err}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
