#!/usr/bin/env bash
# Runs this Domain's walkthroughs (<module>/fixtures/walkthrough), which the
# gates only compile: a walkthrough that nobody runs rots unnoticed.
#
# Run it from a Platform checkout with this repository mounted at
# apps/domains/planning and the walkthrough binaries already built, as CI does
# through the shared workflow's build_args. DATABASE_URL names a PostgreSQL 18
# role that may create databases: every walkthrough gets its own empty
# database, dropped afterwards. Only Planning is mounted, so each walkthrough
# takes its Planning-only path.
#
#   scripts/run-walkthroughs.sh                    every walkthrough
#   scripts/run-walkthroughs.sh mrp sequencing     only the named ones
#   scripts/run-walkthroughs.sh --affected FILE... those the changed files can affect
#   scripts/run-walkthroughs.sh --package NAME...  print the Cargo packages to build
#
# Failing walkthroughs are all reported, then the script exits 1.
set -euo pipefail

ALL=(projections mrp sequencing)

package() {
  case "$1" in
    projections) echo bilibi-planning-walkthrough ;;
    mrp) echo bilibi-planning-mrp-walkthrough ;;
    sequencing) echo bilibi-planning-sequencing-walkthrough ;;
    *) echo "Unknown walkthrough: $1 (known: ${ALL[*]})" >&2; exit 1 ;;
  esac
}

# MRP reads the projections, and sequencing reads both, so a change runs its
# own walkthrough and those of the modules that read it. Text and the checks
# that never compile run none; any other file (the Platform pin, the container
# declaration, this script, the CI workflow) runs all.
affected() {
  local level=0 file
  for file in "$@"; do
    case "$file" in
      *.md|LICENSE|.gitignore|scripts/file-length-ratchet.py) ;;
      .github/workflows/ci.yml) level=3 ;;
      .github/workflows/*) ;;
      sequencing/*) (( level < 1 )) && level=1 ;;
      mrp/*) (( level < 2 )) && level=2 ;;
      *) level=3 ;;
    esac
  done
  (( level == 0 )) || echo "${ALL[@]:3-level}"
}

case "${1:-}" in
  --affected) shift; affected "$@"; exit ;;
  --package) shift; for name in "$@"; do package "$name"; done; exit ;;
esac

names=("$@")
(( ${#names[@]} )) || names=("${ALL[@]}")
for name in "${names[@]}"; do package "$name" >/dev/null; done

: "${DATABASE_URL:?DATABASE_URL must name a PostgreSQL 18 role that may create databases}"
bin=${BILIBI_BUILD_DIR:-${CARGO_TARGET_DIR:-$(pwd -P)/target}/debug}
admin_url=$DATABASE_URL
failed=()
for name in "${names[@]}"; do
  database="walkthrough_$name"
  psql "$admin_url" -q -v ON_ERROR_STOP=1 \
    -c "drop database if exists $database" -c "create database $database"
  printf '\n== Walkthrough: %s\n' "$name"
  started=$SECONDS
  if DATABASE_URL="${admin_url%/*}/$database" BILIBI_ENV=development \
      timeout "${WALKTHROUGH_TIMEOUT:-600}" "$bin/$(package "$name")"; then
    echo "== $name passed in $(( SECONDS - started ))s"
  else
    echo "== $name failed in $(( SECONDS - started ))s" >&2
    failed+=("$name")
  fi
  psql "$admin_url" -q -c "drop database if exists $database" || true
done
if (( ${#failed[@]} )); then
  echo "Failed walkthroughs: ${failed[*]}" >&2
  exit 1
fi
echo "Walkthroughs passed: ${names[*]}"
