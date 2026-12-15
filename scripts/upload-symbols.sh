#!/usr/bin/env bash
# Uploads one build's debug symbols to lemmata-relay, so the relay can turn the addresses in an
# opt-in crash report into function names and lines. Used by .github/workflows/release.yml.
#
# Optional, and never the reason a release fails: with no token, no symbol files or a relay that
# does not answer, it says so and exits 0. A file the relay rejects is reported as a ::warning::
# together with the relay's own answer, so it shows on the run's summary instead of being lost.
#
#   LEMMATA_SYMBOLS_TOKEN=... scripts/upload-symbols.sh <target> <version>
#   LEMMATA_SYMBOLS_TOKEN=... scripts/upload-symbols.sh x86_64-pc-windows-msvc 4.7.0
#
# LEMMATA_RELAY_URL overrides the hosted relay (https://relay.lemmata.briggen.dev).
#
# Wire format (lemmata-relay README, "Uploading symbols from CI"): one POST per debug file,
#   POST /api/v1/admin/symbols?version=V&target=T&name=FILE
#   Authorization: Bearer $LEMMATA_SYMBOLS_TOKEN
#   body: the file itself, raw or gzipped (the relay recognises gzip by its magic bytes).
# version, target and name may only hold [A-Za-z0-9._+-]; the relay answers 400 otherwise.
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

# Windows' .pdb, split DWARF (.dwp) and the separate debug files scripts/split-debuginfo.sh makes
# (Linux .debug) go as they are. A macOS .dSYM is a folder: its one DWARF file is sent as
# <name>.dwarf. A program that was not split (a plain `cargo build --release` keeps its symbols
# inside it) leaves nothing to send.
files=()
names=()
while IFS= read -r f; do files+=("$f"); names+=("$(basename "$f")"); done < <(
  find "$dir" -maxdepth 1 -type f \( -name 'lemmata*.pdb' -o -name 'lemmata*.dwp' -o -name 'lemmata*.debug' \) 2>/dev/null | sort
)
while IFS= read -r d; do
  # <bundle>/Contents/Resources/DWARF/<program>: the Mach-O file holding the debug info.
  for f in "$d"/Contents/Resources/DWARF/*; do
    [[ -f $f ]] || continue
    files+=("$f")
    names+=("$(basename "$f").dwarf")
  done
done < <(find "$dir" -maxdepth 1 -type d -name 'lemmata*.dSYM' 2>/dev/null | sort)
if [[ ${#files[@]} -eq 0 ]]; then
  echo "No debug symbol files in $dir for $target: nothing to upload."
  exit 0
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

sent=0
for i in "${!files[@]}"; do
  file=${files[$i]}
  name=${names[$i]}
  if ! gzip -c "$file" > "$tmp/$name.gz"; then
    echo "::warning::Could not compress $name for $target; skipped."
    continue
  fi
  echo "Uploading $name for $version $target to $relay"
  # --fail-with-body: an HTTP 4xx/5xx fails the command and still prints the relay's JSON error.
  if curl --fail-with-body --silent --show-error --max-time 300 \
    -X POST "$relay/api/v1/admin/symbols?version=$version&target=$target&name=$name" \
    -H "Authorization: Bearer $LEMMATA_SYMBOLS_TOKEN" \
    -H "Content-Type: application/gzip" \
    --data-binary "@$tmp/$name.gz"; then
    echo
    sent=$((sent + 1))
  else
    echo
    echo "::warning::The relay did not take $name for $target; crash reports for this build will not be symbolicated."
  fi
done
echo "Symbols uploaded: $sent of ${#files[@]} file(s)."
exit 0
