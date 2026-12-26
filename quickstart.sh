#!/usr/bin/env bash
#
# Build virtty and print the path to the executable. Then offer to build a .deb and
# an .rpm package, and to install the one that suits this system.
#
# Usage: ./quickstart.sh [--packages]
#
#   --packages   Build the executable and both packages without asking anything.
#
# Only the path goes to standard output. Without a terminal, nothing is asked and
# only the executable is built.

set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

TARGET="$PWD/target"
PACKAGES="$TARGET/packages"
# The packaging tools stay inside the project; nothing is added to the system.
TOOLS="$TARGET/tools"

say() {
    printf '%s\n' "$@" >&2
}

fail() {
    printf 'quickstart: %s\n' "$@" >&2
    exit 1
}

# Anything but a clear yes is a no.
ask() {
    local answer
    printf '\n%s [y/N] ' "$1" >&2
    read -r answer || return 1
    [[ "$answer" =~ ^[Yy]([Ee][Ss])?$ ]]
}

# "deb", "rpm", or nothing if this system uses neither.
system_format() {
    local ids
    # shellcheck source=/dev/null
    ids=$(. /etc/os-release 2>/dev/null && echo "${ID:-} ${ID_LIKE:-}") || return 0
    case " $ids " in
        *" debian "* | *" ubuntu "*) echo deb ;;
        *" fedora "* | *" rhel "* | *" centos "* | *suse*) echo rpm ;;
    esac
}

# How to install the development files here.
libvirt_hint() {
    case "$(system_format)" in
        deb) echo "Run: sudo apt install pkg-config libvirt-dev" ;;
        rpm) echo "Install: pkgconf-pkg-config and libvirt-devel" ;;
        *) echo "Install pkg-config and libvirt's development package." ;;
    esac
}

need_tool() {
    [[ -x "$TOOLS/bin/$1" ]] && return
    say "Building $1 (only needed the first time)…"
    cargo install --quiet --locked --root "$TOOLS" "$1@$2" >&2
}

build_packages() {
    need_tool cargo-deb 3.8.0
    need_tool cargo-generate-rpm 0.21.1
    # Start empty, so that the files found below are the ones just built.
    rm -rf -- "$PACKAGES"
    mkdir -p -- "$PACKAGES"

    export CARGO_TARGET_DIR="$TARGET"
    "$TOOLS/bin/cargo-deb" --no-build --output "$PACKAGES/" >&2
    # The tool's automatic list would name every library that this machine's libvirt
    # uses, many of which other distributions lack. So list what virtty itself needs,
    # including the newest glibc version that the executable asks for.
    local glibc requires
    glibc=$(objdump -T "$TARGET/release/virtty" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -n 1)
    requires="requires = { iproute = '*'"
    requires+=", 'libvirt.so.0()(64bit)' = '*'"
    requires+=", 'libgcc_s.so.1()(64bit)' = '*'"
    requires+=", 'libc.so.6($glibc)(64bit)' = '*' }"
    "$TOOLS/bin/cargo-generate-rpm" --target-dir "$TARGET" --output "$PACKAGES/" \
        --auto-req disabled --set-metadata "$requires" >&2
    say "" "Packages:" "$PACKAGES"/*
}

install_package() {
    local package=("$PACKAGES"/*."$1")
    local command
    case "$1" in
        # --reinstall replaces an earlier build that has the same version number.
        deb) command=(sudo apt-get install --reinstall "${package[0]}") ;;
        rpm)
            if command -v zypper >/dev/null; then
                command=(sudo zypper install --force --allow-unsigned-rpm "${package[0]}")
            elif rpm -q virtty >/dev/null 2>&1; then
                command=(sudo dnf reinstall "${package[0]}")
            else
                command=(sudo dnf install "${package[0]}")
            fi
            ;;
    esac
    ask "Install the .$1 on this system? This runs: ${command[*]}" || return 0
    "${command[@]}" >&2
    say "" "Installed. Start it with: virtty"
}

packages_only=false
case "$*" in
    "") ;;
    --packages) packages_only=true ;;
    *) fail "Usage: ./quickstart.sh [--packages]" ;;
esac

command -v cargo >/dev/null ||
    fail "Rust is not installed. See https://rustup.rs"
command -v pkg-config >/dev/null ||
    fail "pkg-config is missing. $(libvirt_hint)"
pkg-config --exists libvirt ||
    fail "The libvirt development files are missing. $(libvirt_hint)"

cargo build --release --locked --target-dir "$TARGET" >&2
say "" "Built:"
echo "$TARGET/release/virtty"

if "$packages_only"; then
    build_packages
    exit 0
fi
[[ -t 0 && -t 2 ]] || exit 0

ask "Also build a .deb and an .rpm package?" || exit 0
build_packages

format=$(system_format)
if [[ -n "$format" ]]; then
    install_package "$format"
else
    say "" "This system uses neither .deb nor .rpm, so there is nothing to install."
fi
