# Sourced by the hooks in this folder. This repository is PUBLIC, so every
# commit and push passes the household privacy scan first, and the scan never
# skips: no Python or no scanner refuses the commit (fails closed).
#
# The scanner is HomeHub's (scripts/privacy/check_privacy.py), run from a
# HomeHub checkout beside this one or at $HOMEHUB_ROOT, with --root pointing
# here. It checks the secrets floor, the personal-information shapes (emails,
# MAC and private IP addresses, home paths) and the household's identity list,
# which it reads as hashes from that HomeHub checkout, so the private values
# themselves never appear in this repository. docs/privacy-check switches the
# privacy layer on.
#
# Enable once per clone:  git config core.hooksPath .githooks

REPO_ROOT=$(git rev-parse --show-toplevel)

find_python() {
  for cand in python3 python py; do
    if command -v "$cand" >/dev/null 2>&1 && "$cand" -c "import sys; sys.exit(sys.version_info < (3, 8))" >/dev/null 2>&1; then
      echo "$cand"; return 0
    fi
  done
  return 1
}

find_scanner() {
  for home in "${HOMEHUB_ROOT:-}" "$REPO_ROOT/../HomeHub" "$REPO_ROOT/../homehub"; do
    [ -n "$home" ] || continue
    if [ -f "$home/scripts/privacy/check_privacy.py" ]; then
      echo "$home/scripts/privacy/check_privacy.py"; return 0
    fi
  done
  return 1
}

refuse() {
  echo "$HOOK_NAME: $1" >&2
  echo "  This repository is public, so the privacy scan must run. FAILING CLOSED." >&2
  exit 1
}

PY=$(find_python) || refuse "Python 3.8 or later is not on PATH."
SCANNER=$(find_scanner) || refuse "no HomeHub checkout beside this one (or at \$HOMEHUB_ROOT) with scripts/privacy/check_privacy.py."
[ -f "$REPO_ROOT/docs/privacy-check" ] || refuse "docs/privacy-check is missing, so the privacy layer would be off."

scan() {
  "$PY" "$SCANNER" --root "$REPO_ROOT" "$@"
}
