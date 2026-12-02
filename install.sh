#!/bin/sh
# Installs the `dkit` command for the current user, on macOS or Linux.
#
#   curl -fsSL https://raw.githubusercontent.com/deskitdev/deskit/main/install.sh | sh
#
# It downloads the latest release for this machine, checks it against its
# published checksum, and puts one file, `dkit`, in ~/.local/bin. Nothing
# needs administrator rights and nothing else is changed. To remove it,
# run `dkit remove`, or delete that file.
#
#   DESKIT_INSTALL_DIR   where to put `dkit` (default: ~/.local/bin)
#   DESKIT_VERSION       a release tag such as v0.1.0 (default: the latest)

set -eu

repo="deskitdev/deskit"
dir="${DESKIT_INSTALL_DIR:-$HOME/.local/bin}"
version="${DESKIT_VERSION:-latest}"

fail() {
    echo "install: $1" >&2
    exit 1
}

case "$(uname -s)" in
    Darwin) os="apple-darwin" ;;
    Linux) os="unknown-linux-musl" ;;
    *) fail "this script covers macOS and Linux. On Windows, download the zip from https://github.com/$repo/releases" ;;
esac
case "$(uname -m)" in
    arm64 | aarch64) arch="aarch64" ;;
    x86_64 | amd64) arch="x86_64" ;;
    *) fail "no build for $(uname -m) yet. Build from source: https://github.com/$repo#quick-start" ;;
esac
file="dkit-$arch-$os.tar.gz"

# DESKIT_DOWNLOAD_BASE is for testing this script against local files. A
# folder may be given as a path, as `dkit update` allows: curl needs it as a
# file address.
if [ -n "${DESKIT_DOWNLOAD_BASE:-}" ]; then
    base="${DESKIT_DOWNLOAD_BASE%/}"
    case "$base" in
        /*) base="file://$base" ;;
    esac
elif [ "$version" = "latest" ]; then
    base="https://github.com/$repo/releases/latest/download"
else
    base="https://github.com/$repo/releases/download/$version"
fi

command -v curl > /dev/null || fail "curl is needed to download dkit"
command -v tar > /dev/null || fail "tar is needed to unpack dkit"
if command -v sha256sum > /dev/null; then
    sum() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum > /dev/null; then
    sum() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
    fail "sha256sum or shasum is needed to check the download"
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

echo "Downloading $file"
curl -fsSL "$base/$file" -o "$work/$file" || fail "could not download $base/$file"
curl -fsSL "$base/$file.sha256" -o "$work/expected" || fail "could not download the checksum for $file"

expected="$(tr -d ' \n\r' < "$work/expected")"
actual="$(sum "$work/$file")"
[ -n "$expected" ] && [ "$expected" = "$actual" ] ||
    fail "the download does not match its checksum; nothing was installed"

tar -xzf "$work/$file" -C "$work" ./dkit 2> /dev/null || tar -xzf "$work/$file" -C "$work" dkit ||
    fail "the download does not contain dkit; nothing was installed"
chmod +x "$work/dkit"
"$work/dkit" --version > /dev/null || fail "the downloaded dkit does not run on this machine; nothing was installed"

mkdir -p "$dir"
mv -f "$work/dkit" "$dir/dkit"
echo "Installed $("$dir/dkit" --version) to $dir/dkit"

case ":$PATH:" in
    *":$dir:"*) echo "Run: dkit" ;;
    *)
        echo "$dir is not on your PATH. Add this line to your shell's startup file:"
        echo "  export PATH=\"$dir:\$PATH\""
        ;;
esac
