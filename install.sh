#!/bin/sh
# One-line installer for tsugi and git-tsugi on macOS and Linux.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.sh | sh
#
# Optional environment variables:
#   TSUGI_VERSION=0.4.0          Pin a specific release tag (with or without leading 'v')
#   TSUGI_INSTALL_DIR=$HOME/.local/bin
#   TSUGI_FORCE=1                Reinstall even if already at target version
#   TSUGI_RUN_SETUP=1            Run `tsugi setup` automatically (0 to skip prompt)
#   TSUGI_NO_MODIFY_PATH=1       Do not edit shell profile files
#   TSUGI_DRY_RUN=1              Print planned actions without changing disk

set -eu

REPO="hassanibnasad/tsugi"
INSTALL_DIR="${TSUGI_INSTALL_DIR:-$HOME/.local/bin}"
INSTALL_DIR="${INSTALL_DIR%/}"
TMP_DIR=""

cleanup() {
    if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
        rm -rf "$TMP_DIR"
    fi
}
trap cleanup EXIT

fail() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || fail "required command '$1' not found"
}

detect_archive() {
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$os" in
        Linux)
            case "$arch" in
                x86_64 | amd64) printf '%s' "tsugi-linux-x86_64.tar.gz" ;;
                *) fail "unsupported Linux architecture '$arch'; build from source with 'cargo build --release'" ;;
            esac
            ;;
        Darwin)
            case "$arch" in
                arm64 | aarch64) printf '%s' "tsugi-macos-arm64.tar.gz" ;;
                x86_64) printf '%s' "tsugi-macos-x86_64.tar.gz" ;;
                *) fail "unsupported macOS architecture '$arch'; build from source with 'cargo build --release'" ;;
            esac
            ;;
        *)
            fail "unsupported OS '$os'; on Windows use install.ps1"
            ;;
    esac
}

resolve_tag() {
    if [ -n "${TSUGI_VERSION:-}" ]; then
        case "$TSUGI_VERSION" in
            v*) printf '%s' "$TSUGI_VERSION" ;;
            *) printf 'v%s' "$TSUGI_VERSION" ;;
        esac
        return
    fi

    api_url="https://api.github.com/repos/$REPO/releases/latest"
    tag="$(curl -fsSL -H "User-Agent: tsugi-installer" "$api_url" \
        | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n 1)"
    [ -n "$tag" ] || fail "failed to determine latest release tag from $api_url"
    printf '%s' "$tag"
}

verify_sha256() {
    file_path="$1"
    checksum_path="$2"

    expected="$(awk 'NF { print tolower($1); exit }' "$checksum_path")"
    case "$expected" in
        [0-9a-f][0-9a-f][0-9a-f][0-9a-f]*) ;;
        *) fail "checksum file '$checksum_path' does not contain a valid SHA-256 digest" ;;
    esac
    [ "${#expected}" -eq 64 ] || fail "checksum file '$checksum_path' does not contain a valid 64-char SHA-256 digest"

    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$file_path" | awk '{ print tolower($1) }')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$file_path" | awk '{ print tolower($1) }')"
    else
        fail "neither 'sha256sum' nor 'shasum' is available to verify download integrity"
    fi

    [ "$actual" = "$expected" ] || fail "SHA-256 checksum mismatch (expected $expected, got $actual)"
}

installed_version() {
    bin="$INSTALL_DIR/tsugi"
    if [ ! -x "$bin" ]; then
        return 0
    fi
    "$bin" --version 2>/dev/null \
        | sed -n 's/.*\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\(-[0-9A-Za-z.-]*\)\{0,1\}\).*/\1/p' \
        | head -n 1 || true
}

path_contains_dir() {
    case ":${PATH:-}:" in
        *":$1:"*) return 0 ;;
        *) return 1 ;;
    esac
}

ensure_path_in_profile() {
    if path_contains_dir "$INSTALL_DIR"; then
        return 0
    fi

    if [ "${TSUGI_NO_MODIFY_PATH:-0}" = "1" ]; then
        printf "Note: add '%s' to your PATH to run tsugi from anywhere.\n" "$INSTALL_DIR"
        return 0
    fi

    shell_name="$(basename "${SHELL:-sh}")"
    case "$shell_name" in
        zsh)
            profile="$HOME/.zshrc"
            line="export PATH=\"$INSTALL_DIR:\$PATH\" # added by tsugi installer"
            reload="source \"$profile\""
            ;;
        bash)
            profile="$HOME/.bashrc"
            line="export PATH=\"$INSTALL_DIR:\$PATH\" # added by tsugi installer"
            reload="source \"$profile\""
            ;;
        fish)
            profile="$HOME/.config/fish/config.fish"
            line="fish_add_path \"$INSTALL_DIR\" # added by tsugi installer"
            reload="source \"$profile\""
            ;;
        *)
            profile="$HOME/.profile"
            line="export PATH=\"$INSTALL_DIR:\$PATH\" # added by tsugi installer"
            reload=". \"$profile\""
            ;;
    esac

    if [ "${TSUGI_DRY_RUN:-0}" = "1" ]; then
        printf "[dry-run] Would append PATH entry to %s: %s\n" "$profile" "$line"
        return 0
    fi

    mkdir -p "$(dirname "$profile")"
    if [ -f "$profile" ] && grep -Fq "$INSTALL_DIR" "$profile" 2>/dev/null; then
        printf "PATH entry for '%s' already present in %s (restart shell or run: %s).\n" "$INSTALL_DIR" "$profile" "$reload"
        return 0
    fi

    printf '\n%s\n' "$line" >> "$profile"
    printf "Added '%s' to %s. Restart your shell or run: %s\n" "$INSTALL_DIR" "$profile" "$reload"
}

main() {
    need_cmd curl
    need_cmd tar
    need_cmd awk
    need_cmd sed

    archive="$(detect_archive)"
    tag="$(resolve_tag)"
    target_ver="${tag#v}"
    base_url="https://github.com/$REPO/releases/download/$tag"
    archive_url="$base_url/$archive"
    checksum_url="$archive_url.sha256"

    current_ver="$(installed_version)"
    already_current=0
    if [ "$current_ver" = "$target_ver" ] && [ -x "$INSTALL_DIR/git-tsugi" ] && [ "${TSUGI_FORCE:-0}" != "1" ]; then
        already_current=1
    fi

    if [ "${TSUGI_DRY_RUN:-0}" = "1" ]; then
        printf '[dry-run] Target tag:    %s\n' "$tag"
        printf '[dry-run] Install dir:   %s\n' "$INSTALL_DIR"
        printf '[dry-run] Archive URL:   %s\n' "$archive_url"
        printf '[dry-run] Checksum URL:  %s\n' "$checksum_url"
        printf '[dry-run] Installed ver: %s\n' "${current_ver:-none}"
        printf '[dry-run] Skip download: %s\n' "$already_current"
        ensure_path_in_profile
        return 0
    fi

    if [ "$already_current" -eq 1 ]; then
        printf 'tsugi v%s is already installed at %s (skipping download; set TSUGI_FORCE=1 to reinstall).\n' "$target_ver" "$INSTALL_DIR"
    else
        TMP_DIR="$(mktemp -d)"
        archive_path="$TMP_DIR/$archive"
        checksum_path="$TMP_DIR/$archive.sha256"
        extract_dir="$TMP_DIR/extract"

        printf 'Downloading tsugi %s (%s)...\n' "$tag" "$archive"
        curl -fsSL -H "User-Agent: tsugi-installer" "$archive_url" -o "$archive_path"
        curl -fsSL -H "User-Agent: tsugi-installer" "$checksum_url" -o "$checksum_path"

        printf 'Verifying SHA-256 checksum...\n'
        verify_sha256 "$archive_path" "$checksum_path"

        mkdir -p "$extract_dir" "$INSTALL_DIR"
        tar -xzf "$archive_path" -C "$extract_dir"
        [ -f "$extract_dir/tsugi" ] && [ -f "$extract_dir/git-tsugi" ] || \
            fail "archive did not contain expected tsugi and git-tsugi binaries"

        cp "$extract_dir/tsugi" "$INSTALL_DIR/tsugi"
        cp "$extract_dir/git-tsugi" "$INSTALL_DIR/git-tsugi"
        chmod 755 "$INSTALL_DIR/tsugi" "$INSTALL_DIR/git-tsugi"

        if [ "$(uname -s)" = "Darwin" ] && command -v xattr >/dev/null 2>&1; then
            xattr -d com.apple.quarantine "$INSTALL_DIR/tsugi" "$INSTALL_DIR/git-tsugi" 2>/dev/null || true
        fi

        printf 'Installed tsugi v%s and git-tsugi to %s.\n' "$target_ver" "$INSTALL_DIR"
    fi

    ensure_path_in_profile

    ver_out="$("$INSTALL_DIR/tsugi" --version 2>/dev/null || true)"
    if [ -n "$ver_out" ]; then
        printf 'Verified: %s\n' "$ver_out"
    fi

    if [ "${TSUGI_RUN_SETUP:-}" = "1" ]; then
        "$INSTALL_DIR/tsugi" setup
    elif [ "${TSUGI_RUN_SETUP:-}" = "0" ]; then
        printf "Next step: run 'tsugi setup' to download the AI model (~2 GB).\n"
    elif [ "$already_current" -eq 0 ] && [ "${CI:-}" != "true" ] && [ "${CI:-}" != "1" ] && ( : </dev/tty ) 2>/dev/null; then
        printf 'Download AI model (~2 GB) now? [Y/n] ' > /dev/tty
        IFS= read -r answer < /dev/tty || answer="n"
        case "$answer" in
            "" | y | Y | yes | YES)
                "$INSTALL_DIR/tsugi" setup
                ;;
            *)
                printf "Skipped. Run 'tsugi setup' whenever you're ready.\n"
                ;;
        esac
    elif [ "$already_current" -eq 0 ]; then
        printf "Next step: run 'tsugi setup' to download the AI model (~2 GB).\n"
    fi
}

main "$@"
