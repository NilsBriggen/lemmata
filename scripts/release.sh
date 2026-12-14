#!/usr/bin/env bash
# Usage: scripts/release.sh prepare 0.3.0      (or 0.3.0-beta.1)
#        scripts/release.sh commit 0.3.0
#        scripts/release.sh publish 0.3.0       (releases only, after the release pull request is merged)
# Work happens on beta; main only changes through pull requests from beta.
# prepare (on beta) bumps every version field and adds the new version's section to CHANGELOG.md,
# without committing, so the section can be edited first; a section written ahead as
# "## X.Y.Z (unreleased)" is kept and gets the date. commit checks the section isn't blank and commits
# it on beta. A beta (X.Y.Z-beta.N) is tagged right there: push beta with its tag and
# .github/workflows/release.yml publishes it as a GitHub pre-release. A release goes to main in a pull
# request; once it is merged, publish tags main's commit, and pushing that tag publishes the release.
set -euo pipefail

step=${1:-}
version=${2:-}
[[ $step == prepare || $step == commit || $step == publish ]] && [[ -n $version ]] || { echo "usage: scripts/release.sh prepare|commit|publish <version>" >&2; exit 1; }
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "not a semver version: $version" >&2; exit 1; }
cd "$(dirname "$0")/.."
beta=false
[[ $version == *-* ]] && beta=true

if [[ $step == publish ]]; then
  [[ $beta == false ]] || { echo "a beta is tagged by commit; publish is for releases" >&2; exit 1; }
  git fetch -q origin main
  [[ $(git show origin/main:Cargo.toml | grep -m1 '^version' | cut -d'"' -f2) == "$version" ]] || { echo "origin/main isn't at $version: merge the release pull request first" >&2; exit 1; }
  git rev-parse -q --verify "refs/tags/v$version" >/dev/null && { echo "v$version is tagged already" >&2; exit 1; }
  git tag -a "v$version" -m "Lemmata $version" origin/main
  echo "Tagged origin/main as v$version. Publish with: git push origin v$version"
  exit 0
fi

[[ $(git branch --show-current) == beta ]] || { echo "releases are made on beta: git switch beta" >&2; exit 1; }

if [[ $step == prepare ]]; then
  [[ -z $(git status --porcelain --untracked-files=no) ]] || { echo "commit or stash your changes first" >&2; exit 1; }
  command -v git-cliff >/dev/null || { echo "install git-cliff (pacman -S git-cliff or cargo install git-cliff)" >&2; exit 1; }
  python3 -I -c 'import pathlib, re, sys
p = pathlib.Path("Cargo.toml")
p.write_text(re.sub(r"(?m)^version = \".*\"", f"version = \"{sys.argv[1]}\"", p.read_text(), count=1))' "$version"
  cargo update --workspace --offline >/dev/null 2>&1 || cargo update --workspace >/dev/null
  if grep -q "^## $version (unreleased)" CHANGELOG.md; then
    # Written ahead of the release: it only gets today's date.
    python3 -I -c 'import datetime, pathlib, sys
p = pathlib.Path("CHANGELOG.md")
v = sys.argv[1]
today = datetime.date.today().isoformat()
p.write_text(p.read_text().replace(f"## {v} (unreleased)", f"## {v} ({today})", 1))' "$version"
  else
    # Only the new version's section is added on top, so sections edited by hand stay as they are.
    section=$(git cliff --unreleased --tag "v$version" --strip header)
    { head -n 3 CHANGELOG.md; echo; echo "$section"; tail -n +4 CHANGELOG.md; } > CHANGELOG.md.new && mv CHANGELOG.md.new CHANGELOG.md
  fi
  echo "Edit the $version section of CHANGELOG.md, then: scripts/release.sh commit $version"
  exit 0
fi

grep -q "^version = \"$version\"" Cargo.toml || { echo "Cargo.toml isn't at $version: run scripts/release.sh prepare $version first" >&2; exit 1; }
# The same section the release workflow publishes as the release notes.
notes=$(awk -v v="## $version " 'index($0, v) == 1 {on = 1; next} on && /^## / {exit} on' CHANGELOG.md)
grep -q '[^[:space:]]' <<<"$notes" || { echo "CHANGELOG.md has no section for $version, or it is blank" >&2; exit 1; }
others=$(git status --porcelain --untracked-files=no | grep -vE '^ ?M (Cargo\.toml|Cargo\.lock|CHANGELOG\.md)$' || true)
[[ -z $others ]] || { echo "only the version bump and the changelog may be uncommitted:"$'\n'"$others" >&2; exit 1; }
git add Cargo.toml Cargo.lock CHANGELOG.md
git commit -m "chore(release): v$version"
if [[ $beta == true ]]; then
  git tag -a "v$version" -m "Lemmata $version"
  echo "Tagged v$version on beta. Publish the beta with: git push --follow-tags origin beta"
else
  echo "Committed v$version on beta. Next:"
  echo "  git push origin beta"
  echo "  gh pr create --base main --head beta --title 'chore(release): v$version' --body 'Release $version'"
  echo "Merge it with a merge commit once CI and Windows pass, then: scripts/release.sh publish $version"
fi
