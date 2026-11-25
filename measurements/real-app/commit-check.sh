#!/usr/bin/env bash
# The gate before every commit of this slice: the leak check over every commit of
# BASE..HEAD (messages and diffs) and over the slice's working tree, results/ included.
#
#   commit-check.sh NAMES_DIR [BASE]     BASE defaults to main
#
# NAMES_DIR is the names folder of a real profile's latest run (in its private notes,
# <notes_dir>/<run>/vm/names); run.sh prints this command with it after such a run. A
# folder without the run's manifest is refused. A range with no commit fails: after the
# merge, on main, name the base.
# Prints the two checks' counts, the number of commits read among them; their hits go
# to stderr as leak-check.sh prints them, places masked, never a name. Exits 1 when
# either finds anything or cannot run.
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
NAMES=${1:?usage: commit-check.sh NAMES_DIR [BASE]}
BASE=${2:-main}
rc=0
echo "commits $BASE..HEAD:"
"$HERE/leak-check.sh" "$NAMES" range "$BASE..HEAD" | sed 's/^/  /'
((PIPESTATUS[0] == 0)) || rc=1
echo "working tree, results included:"
"$HERE/leak-check.sh" "$NAMES" tree | sed 's/^/  /'
((PIPESTATUS[0] == 0)) || rc=1
echo "commit check: $([[ $rc == 0 ]] && echo passed || echo FAILED)"
exit $rc
