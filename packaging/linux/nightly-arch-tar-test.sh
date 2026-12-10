#!/usr/bin/env bash
# Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
# Validate the staged Arch launcher without building or opening Lantern Word.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
stage="$work/source"
dst="$work/dist"
base=lantern-word-0.0.1-nightly.1-linux-x86_64
mkdir -p "$stage/bin" "$dst" "$work/extract"

# A local argv/env recorder stands in for the compiled binaries. It never opens a UI.
cat >"$stage/bin/lantern-word" <<'RECORDER'
#!/bin/sh
printf 'XDG_CONFIG_HOME=%s\n' "${XDG_CONFIG_HOME:-}"
printf 'XDG_DATA_HOME=%s\n' "${XDG_DATA_HOME:-}"
printf '<%s>\n' "$@"
RECORDER
chmod 755 "$stage/bin/lantern-word"
cp "$stage/bin/lantern-word" "$stage/bin/lantern-word-cli"

bash "$HERE/nightly-arch-tar.sh" "$stage" "$work/stage" "$dst" "$base"
tar -xzf "$dst/$base.tar.gz" -C "$work/extract"
bin="$work/extract/$base/bin"
# Simulate the existing Arch bin-tree copy and public launcher rename.
mkdir -p "$work/installed"
cp -R "$bin" "$work/installed/bin"
bin="$work/installed/bin"
mv "$bin/lantern-word" "$bin/lantern-word-nightly"
mv "$bin/lantern-word-cli" "$bin/lantern-word-nightly-cli"

test ! -e "$stage/bin/.lantern-word-nightly"
cmp "$stage/bin/lantern-word" "$bin/.lantern-word-nightly/lantern-word"
cmp "$stage/bin/lantern-word-cli" "$bin/lantern-word-nightly-cli"
export HOME="$work/home with space"
# The launcher must not redirect XDG_* (the profile holds the state); the recorder prints them so
# a regression to the environment model is visible.
export XDG_CONFIG_HOME="$work/xdg config with space"
export XDG_DATA_HOME="$work/xdg data with space"
expect() {
  expected="$1"
  shift
  actual=$(PATH="$bin:$PATH" lantern-word-nightly "$@")
  if [[ "$actual" != "$expected" ]]; then
    printf 'expected:\n%s\nactual:\n%s\n' "$expected" "$actual" >&2
    exit 1
  fi
}
profile="$XDG_DATA_HOME/lantern-word-nightly"
prefix="$(printf 'XDG_CONFIG_HOME=%s\nXDG_DATA_HOME=%s' "$XDG_CONFIG_HOME" "$XDG_DATA_HOME")"
# Run from a directory that holds no .lantern-word-nightly: a launcher found through PATH must
# resolve its own folder, and must never follow XDG_* to the profile.
cd "$work"
expect "$(printf '%s\n<%s>\n<%s>\n<%s>\n<%s>\n<%s>' "$prefix" \
  --launch-profile nightly-v1 --profile-root "$profile" --)"
expect "$(printf '%s\n<%s>\n<%s>\n<%s>\n<%s>\n<%s>\n<%s>\n<%s>' "$prefix" \
  --launch-profile nightly-v1 --profile-root "$profile" -- 'doc with spaces.docx' '--other-name.docx')" \
  'doc with spaces.docx' '--other-name.docx'
expect "$(printf '%s\n<%s>' "$prefix" --version)" --version
expect "$(printf '%s\n<%s>' "$prefix" -V)" -V
# The Lantern's form passes through untouched: wrapping it again would make its tokens
# file names and ignore the root it chose.
root="$work/launcher profile with space"
expect "$(printf '%s\n<%s>\n<%s>\n<%s>\n<%s>\n<%s>\n<%s>' "$prefix" \
  --launch-profile nightly-v1 --profile-root "$root" -- 'a.docx')" \
  --launch-profile nightly-v1 --profile-root "$root" -- 'a.docx'
expect "$(printf '%s\n<%s>\n<%s>\n<%s>\n<%s>\n<%s>' "$prefix" \
  --launch-profile nightly-v1 --profile-root "$root" --version)" \
  --launch-profile nightly-v1 --profile-root "$root" --version

echo "PASS: Arch Nightly handoff isolates the profile and preserves launch arguments"
