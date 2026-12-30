# shellcheck shell=bash
# Shared setup for the packaging scripts. Source it: `. "$(dirname "${BASH_SOURCE[0]}")/../env.sh"`.
#
# Exports:
#   ROOT              workspace root
#   VERSION           [workspace.package] version from Cargo.toml
#   NUMERIC_VERSION   the same as three plain numbers that grow with every release (see below)
#   DIST              output directory for release artifacts (default: $ROOT/dist/release)
#   CARGO_TARGET_DIR  cargo's target directory (default: $ROOT/target)

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export ROOT

# The version lives in one place: [workspace.package] version in the root Cargo.toml.
VERSION="$(awk '
  /^\[/ { in_pkg = ($0 == "[workspace.package]"); next }
  in_pkg && $1 == "version" { gsub(/[" ]/, "", $3); print $3; exit }
' "$ROOT/Cargo.toml")"
if [ -z "$VERSION" ]; then
  echo "error: could not read [workspace.package] version from $ROOT/Cargo.toml" >&2
  exit 1
fi
export VERSION

# Windows Installer and macOS tell versions apart by plain numbers only, so the last number also ranks the betas:
# 0.1.0-beta.2 is 0.1.102, 0.1.0 is 0.1.900 and 0.1.1-beta.1 is 0.1.1101. Keep windows/package.ps1 in sync.
if [[ ! "$VERSION" =~ ^([0-9]+\.[0-9]+)\.([0-9]+)(-beta\.([0-9]{1,2}))?$ ]]; then
  echo "error: packaging/env.sh has no number for version $VERSION, only for X.Y.Z and X.Y.Z-beta.N" >&2
  exit 1
fi
if [ -n "${BASH_REMATCH[4]}" ]; then rank=$((100 + 10#${BASH_REMATCH[4]})); else rank=900; fi
NUMERIC_VERSION="${BASH_REMATCH[1]}.$((BASH_REMATCH[2] * 1000 + rank))"
export NUMERIC_VERSION

DIST="${DIST:-$ROOT/dist/release}"
mkdir -p "$DIST"
DIST="$(cd "$DIST" && pwd)"
export DIST
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

# The license and notice files every package carries, plus the bundled Inter font's license.
copy_docs() {
  local dest="$1" f
  for f in README.md LICENSE-MIT LICENSE-APACHE NOTICE THIRD-PARTY-LICENSES.md ATTRIBUTION.md; do
    cp "$ROOT/$f" "$dest/"
  done
  cp "$ROOT/crates/doc/assets/fonts/OFL.txt" "$dest/OFL-Inter.txt"
}

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

# Download $1 to $2 unless $2 already has SHA-256 $3; fail on a mismatch.
download_verified() {
  local url="$1" dest="$2" expected="$3" tmp
  if [ -f "$dest" ] && [ "$(sha256 "$dest")" = "$expected" ]; then return 0; fi
  tmp="$(mktemp "$dest.XXXXXX")"
  curl -fsSL --retry 5 -o "$tmp" "$url" || { rm -f "$tmp"; return 1; }
  if [ "$(sha256 "$tmp")" != "$expected" ]; then
    echo "error: SHA-256 mismatch for $url" >&2
    rm -f "$tmp"
    return 1
  fi
  mv -f "$tmp" "$dest"
}
