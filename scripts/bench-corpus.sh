#!/usr/bin/env bash
# Times Lemmata builds on a generated ~150-page thesis, so build-speed changes are measured,
# not guessed. Three layouts of the same text: \include chapters, \input chapters, one file.
# Each run does: clean build, no-op, a one-sentence edit, an edit that adds a section and label
# (forces reruns). Prints the median of the build's own time (no process start, no waiting for
# the preamble format) and the step profile of the last run.
#
#   scripts/bench-corpus.sh [runs]        (default 3; run on an idle machine)
#   LEMMATA=/path/to/lemmata scripts/bench-corpus.sh
set -euo pipefail

runs=${1:-3}
root=$(cd "$(dirname "$0")/.." && pwd)
if [[ -z ${LEMMATA:-} ]]; then
    cargo build -q --profile release-cli -p lemmata-cli --manifest-path "$root/Cargo.toml"
    LEMMATA="$root/target/release-cli/lemmata"
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

chapters=12
# A chapter: 6 sections of 6 generated paragraphs, an equation, a citation and a TikZ figure each.
gen_chapter() {
    awk -v ch="$1" 'BEGIN {
        split("model data result method analysis theory proof sample error bound value system \
               process signal measure field energy network layer weight state space function", w, " ")
        n = length(w); seed = ch * 7919
        printf "\\chapter{Chapter %d}\\label{ch:%d}\n", ch, ch
        for (s = 1; s <= 6; s++) {
            printf "\\section{Section %d.%d}\\label{sec:%d-%d}\n", ch, s, ch, s
            for (p = 1; p <= 6; p++) {
                line = ""
                for (k = 1; k <= 120; k++) { seed = (seed * 1103515245 + 12345) % 2147483648; line = line " " w[1 + seed % n] }
                print line "."
                print ""
            }
            printf "\\begin{equation}\\label{eq:%d-%d} f_{%d}(x) = \\sum_{k=0}^{%d} \\frac{x^k}{k!} \\end{equation}\n", ch, s, s, s + 3
            printf "As in \\eqref{eq:%d-%d} and Section~\\ref{sec:%d-1}, see \\cite{ref%d}.\n\n", ch, s, ch, (ch * 6 + s) % 40 + 1
        }
        printf "\\begin{figure}[h]\\centering\\begin{tikzpicture}\n"
        for (i = 0; i < 20; i++) printf "\\draw (%d,0) -- (%d,%.1f) circle (2pt);\n", i / 2, i / 2, (i * ch) % 7 / 2
        printf "\\end{tikzpicture}\\caption{Figure of chapter %d}\\end{figure}\n", ch
        if (ch == 7) {
            printf "\\begin{figure}[h]\\centering\\begin{tikzpicture}\\begin{axis}\n\\addplot table {chapters/data.dat};\n\\end{axis}\\end{tikzpicture}\\caption{Data}\\end{figure}\n"
        }
        print "%EDIT-HERE"
    }'
}

make_variant() { # name, mode (include|input|single)
    local d="$work/$1" mode=$2 i
    mkdir -p "$d/chapters"
    for i in $(seq 1 40); do
        printf '@article{ref%d, author={Author %d and Other %d}, title={Title %d}, journal={Journal}, year={%d}}\n' \
            "$i" "$i" "$i" "$i" $((1980 + i))
    done >"$d/refs.bib"
    awk 'BEGIN { for (i = 0; i < 500; i++) printf "%d %.4f\n", i, sin(i / 20) * i }' >"$d/chapters/data.dat"
    {
        printf '\\chapter{Code}\n\\begin{lstlisting}[language=C]\n'
        for i in $(seq 1 300); do printf 'int f%d(int x) { return x * %d + 1; }\n' "$i" "$i"; done
        printf '\\end{lstlisting}\n'
    } >"$d/chapters/appendix.tex"
    for i in $(seq 1 "$chapters"); do gen_chapter "$i" >"$d/chapters/ch$(printf %02d "$i").tex"; done
    {
        cat <<'EOF'
\documentclass[11pt]{report}
\usepackage[T1]{fontenc}
\usepackage{amsmath,amssymb,graphicx,tikz,pgfplots,listings}
\pgfplotsset{compat=1.16}
\usepackage[backend=biber]{biblatex}
\addbibresource{refs.bib}
\usepackage{hyperref}
\begin{document}
\tableofcontents
EOF
        for i in $(seq 1 "$chapters"); do
            local c="chapters/ch$(printf %02d "$i")"
            case $mode in
                include) echo "\\include{$c}" ;;
                input) echo "\\input{$c}" ;;
                single) cat "$d/$c.tex" ;;
            esac
        done
        echo '\appendix'
        case $mode in
            include) echo '\include{chapters/appendix}' ;;
            input) echo '\input{chapters/appendix}' ;;
            single) cat "$d/chapters/appendix.tex" ;;
        esac
        printf '\\printbibliography\n\\end{document}\n'
    } >"$d/main.tex"
    if [[ $mode == single ]]; then rm -f "$d"/chapters/ch*.tex "$d/chapters/appendix.tex"; fi
}

# The file the edits go into: chapter 5, or the main file for the single-file layout.
edit_target() { if [[ -f $1/chapters/ch05.tex ]]; then echo "$1/chapters/ch05.tex"; else echo "$1/main.tex"; fi; }

build() { # dir -> prints "ms<TAB>profile"
    local out ms profile
    out=$("$LEMMATA" --trust build --warm "$1" 2>&1) || true
    ms=$(grep -oE '[0-9]+ ms' <<<"$out" | tail -1 | grep -oE '[0-9]+' || echo -1)
    profile=$(grep -E '^  .*(preamble|[0-9] s)' <<<"$out" | tail -1 | sed 's/^  //' || true)
    printf '%s\t%s\n' "$ms" "$profile"
}

median() { sort -n | awk '{ a[NR] = $1 } END { print a[int((NR + 1) / 2)] }'; }

printf '%-8s %-8s %10s  %s\n' layout scenario median_ms "profile (last run)"
for layout in include input single; do
    make_variant "$layout" "$layout"
    d="$work/$layout"
    declare -A times=() profiles=()
    for r in $(seq 1 "$runs"); do
        rm -rf "$d/.lemmata"
        for scenario in clean noop edit rerun; do
            case $scenario in
                edit) sed -i "s/^%EDIT-HERE\$/One more sentence $r.\n%EDIT-HERE/" "$(edit_target "$d")" ;;
                rerun) sed -i "s/^%EDIT-HERE\$/\\\\section{New $r}\\\\label{sec:new$r} See Section~\\\\ref{sec:new$r}.\n%EDIT-HERE/" "$(edit_target "$d")" ;;
            esac
            IFS=$'\t' read -r ms profile < <(build "$d")
            times[$scenario]+="$ms "
            profiles[$scenario]=$profile
        done
    done
    for scenario in clean noop edit rerun; do
        m=$(tr ' ' '\n' <<<"${times[$scenario]}" | grep -v '^$' | median)
        printf '%-8s %-8s %10s  %s\n' "$layout" "$scenario" "$m" "${profiles[$scenario]}"
    done
    unset times profiles
done
