# Sourced by the hooks in this folder. This repository is PUBLIC, so every
# commit and push passes the household privacy scan first, and the scan never
# skips: no Python, no scanner or a switch that is not `true` refuses the
# commit or push (fails closed).
#
# The scanner is HomeHub's (scripts/privacy/check_privacy.py), run from a
# HomeHub checkout beside this one or at $HOMEHUB_ROOT, with --root pointing
# here. It checks the secrets floor, the personal-information shapes (emails,
# MAC and private IP addresses, home paths) and the household's identity list,
# which it reads as hashes from that HomeHub checkout, so the private values
# themselves never appear in this repository. docs/privacy-check switches the
# privacy layer on and must say `true`.
#
# Enable once per clone:  git config core.hooksPath .githooks
#
# The canonical copy of these hooks is HomeHub's scripts/privacy/public-repo-hooks/.
# A fork whose branches do not all carry a .githooks folder (sure) keeps a copy
# in .git/privacy-hooks with core.hooksPath pointing there, and docs/privacy-check
# as an untracked file listed in .git/info/exclude, so every branch is covered.
# See that folder's README.md.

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
switch=$(grep -v '^[[:space:]]*#' "$REPO_ROOT/docs/privacy-check" | grep -v '^[[:space:]]*$' | head -n 1 | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' || true)
[ "$switch" = "true" ] || refuse "docs/privacy-check must say true (it says '${switch:-nothing}'), or the privacy layer is off."

scan() {
  "$PY" "$SCANNER" --root "$REPO_ROOT" "$@"
}

# A no-reply address only, for the author (checked by the scanner's --author)
# and the committer (checked here): both are published with the commit.
check_committer() {
  ident=$(git var GIT_COMMITTER_IDENT) || refuse "cannot read the committer identity."
  email=$(printf '%s\n' "$ident" | sed -n 's/.*<\([^>]*\)>.*/\1/p' | tr '[:upper:]' '[:lower:]')
  case "$email" in
    *noreply*) ;;
    *) echo "$HOOK_NAME: committer email '$email' is not a no-reply address. Set one for this repo:" >&2
       echo "  git config user.email noreply@users.noreply.github.com" >&2
       exit 1 ;;
  esac
}
