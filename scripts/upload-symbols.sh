#!/usr/bin/env bash
# Uploads one build's debug symbols to lemmata-relay, so the relay can turn the addresses in an
# opt-in crash report into function names and lines. Used by .github/workflows/release.yml.
#
# Optional, and never the reason a release fails: with no token, no symbol files or a relay that
# does not answer, it says so and exits 0.
#
#   LEMMATA_SYMBOLS_TOKEN=... scripts/upload-symbols.sh <target> <version>
#   LEMMATA_SYMBOLS_TOKEN=... scripts/upload-symbols.sh x86_64-pc-windows-msvc 4.7.0
#
# LEMMATA_RELAY_URL overrides the hosted relay (https://relay.lemmata.briggen.dev).
# Wire format: docs/relay-protocol.md ("Symbol upload").
set -uo pipefail

target=${1:?target}
version=${2:?version}
relay=${LEMMATA_RELAY_URL:-https://relay.lemmata.briggen.dev}
relay=${relay%/}

if [[ -z ${LEMMATA_SYMBOLS_TOKEN:-} ]]; then
  echo "No LEMMATA_SYMBOLS_TOKEN: not uploading symbols."
  exit 0
fi

cd "$(dirname "$0")/.." || exit 0

# `cargo build --target T` puts the program under target/T/release, a plain build under target/release.
dir=target/$target/release
[[ -d $dir ]] || dir=target/release

# Windows' .pdb, split DWARF (.dwp) and separate debug files (.debug). A build that strips its
# symbols (the release profile does on Linux and macOS) leaves nothing to send.
files=()
while IFS= read -r f; do files+=("$(basename "$f")"); done < <(
  find "$dir" -maxdepth 1 -type f \( -name 'lemmata*.pdb' -o -name 'lemmata*.dwp' -o -name 'lemmata*.debug' \) 2>/dev/null
)
if [[ ${#files[@]} -eq 0 ]]; then
  echo "No debug symbol files in $dir for $target: nothing to upload."
  exit 0
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if ! tar -czf "$tmp/symbols.tar.gz" -C "$dir" "${files[@]}"; then
  echo "::warning::Could not pack the symbols for $target; skipped."
  exit 0
fi

echo "Uploading ${#files[@]} symbol file(s) for $version $target to $relay"
if ! curl --fail-with-body --silent --show-error --max-time 300 \
  -X POST "$relay/api/v1/admin/symbols" \
  -H "Authorization: Bearer $LEMMATA_SYMBOLS_TOKEN" \
  -H "X-Relay-Version: $version" \
  -H "X-Relay-Target: $target" \
  -H "Content-Type: application/gzip" \
  --data-binary "@$tmp/symbols.tar.gz"; then
  echo
  echo "::warning::The relay did not take the symbols for $target; crash reports for this build will not be symbolicated."
  exit 0
fi
echo
echo "Symbols uploaded."
