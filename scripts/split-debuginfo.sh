#!/usr/bin/env bash
# Splits a release build's debug symbols from the program that ships, so the program stays small
# and the symbols are kept for lemmata-relay (scripts/upload-symbols.sh sends them). Used by
# scripts/package-app.sh and .github/workflows/release.yml, after `cargo build --release`.
#
# The release profile (Cargo.toml) builds with line tables and does not strip, so every platform
# has symbols to split:
#   Linux    the DWARF is in the program; it moves to <program>.debug (what objcopy calls a
#            separate debug file), the program is stripped, and keeps a .gnu_debuglink to it.
#            Both carry the same GNU build ID, which is how a symbol file is matched to a crash.
#   macOS    cargo already wrote <program>.dSYM (.cargo/config.toml asks rustc for a packed one);
#            the program is stripped of its local symbols. Both carry the same Mach-O UUID.
#   Windows  the linker already wrote <program>.pdb beside the .exe, and an .exe holds no
#            debug info, so there is nothing to split; this only checks the .pdb is there.
#
# Safe to run twice: a program that is already stripped is left alone.
#
#   scripts/split-debuginfo.sh <target> <program>
#   scripts/split-debuginfo.sh x86_64-unknown-linux-gnu target/x86_64-unknown-linux-gnu/release/lemmata-app
set -euo pipefail

target=${1:?target}
bin=${2:?program}
[[ -f $bin ]] || { echo "split-debuginfo: $bin is not a file" >&2; exit 1; }

case $target in
  *windows*)
    dir=$(dirname "$bin")
    stem=$(basename "${bin%.exe}")
    # rustc names the .pdb after the crate, with `_` for `-`.
    pdb="$dir/${stem//-/_}.pdb"
    if [[ -f $pdb ]]; then
      echo "Windows symbols: $pdb ($(wc -c <"$pdb") bytes); $bin carries none."
    else
      echo "::warning::No $pdb: crash reports for this Windows build will not be symbolicated."
    fi
    ;;
  *apple-darwin*)
    dsym="$bin.dSYM"
    if [[ ! -d $dsym ]]; then
      echo "split-debuginfo: $dsym is missing: was the build made with split-debuginfo=packed (.cargo/config.toml)?" >&2
      exit 1
    fi
    # -x: drop the local symbols and keep the global ones the dynamic linker may need.
    strip -x "$bin"
    echo "macOS symbols: $dsym; $bin stripped to $(wc -c <"$bin") bytes."
    ;;
  *linux*)
    if ! readelf -S "$bin" | grep -q '\.debug_\(info\|line\)'; then
      echo "$bin holds no debug info: already split, nothing to do."
      exit 0
    fi
    dbg="$bin.debug"
    objcopy --only-keep-debug "$bin" "$dbg"
    strip --strip-all "$bin"
    # Relative to the program's folder, as the link records only the file name.
    (cd "$(dirname "$bin")" && objcopy --add-gnu-debuglink="$(basename "$dbg")" "$(basename "$bin")")
    # A crash is matched to its symbols by build ID; a program without one can't be.
    readelf -n "$bin" | grep -q 'Build ID' ||
      echo "::warning::$bin has no GNU build ID: the relay cannot match its symbols to a crash."
    echo "Linux symbols: $dbg ($(wc -c <"$dbg") bytes); $bin stripped to $(wc -c <"$bin") bytes."
    ;;
  *)
    echo "split-debuginfo: no rule for target $target" >&2
    exit 1
    ;;
esac
