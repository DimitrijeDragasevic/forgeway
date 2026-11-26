#!/usr/bin/env bash
# Static guard: no code of the slice pipes a command into a reader that stops early:
# grep -q (--quiet, --silent), grep -m (--max-count), grep -l or -L (--files-with-matches,
# --files-without-match), or head. Such a reader exits at its first match or line, the
# writer can then die of SIGPIPE, and under pipefail the pipeline fails although the
# answer was found: run.sh once took an existing data disk for a missing one that way.
# Read the output whole instead ($(...), a here-string, or sed -n 1p, which reads to the
# end) and match on that.
#
#   tests/pipe-guard.sh
#
# First proves it flags the bad forms (on one line and across a line ending in "|" or
# "\") and passes the safe ones, then scans every shell, Python and JavaScript file of
# the slice but this one (whose samples are the bad forms): the Python and JavaScript
# files hold shell commands too. Prints one "PASS|FAIL" line per check; exits 1 if any
# failed.
set -uo pipefail
SLICE=$(cd "$(dirname "$0")/.." && pwd -P)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# A "|" that is not part of "||", then head, or grep with an early-stop option among its
# options.
export PAT='(^|[^|])\|[[:space:]]*(head([[:space:]]|$)|grep([[:space:]]+-[^[:space:]]+)*[[:space:]]+(-[[:alnum:]]*[qmlL][[:alnum:]]*|--quiet|--silent|--max-count|--files-with(out)?-match(es)?)([[:space:]=]|$))'
# hits FILE...: file:line of each such pipe, continued lines joined.
hits() {
  awk 'BEGIN { pat = ENVIRON["PAT"] }
       FNR == 1 { buf = "" }
       { if (buf == "") start = FNR
         buf = buf $0
         if (buf ~ /(\||\\)[[:space:]]*$/) { sub(/\\[[:space:]]*$/, "", buf); buf = buf " "; next }
         if (buf ~ pat) print FILENAME ":" start
         buf = "" }' "$@"
}
failures=0
result() {  # ok label
  if [[ $1 == 1 ]]; then echo "PASS $2"; else echo "FAIL $2"; failures=$((failures + 1)); fi
}
cat > "$tmp/bad.sh" <<'EOF'
if ! limactl disk list --format '{{.Name}}' 2>/dev/null | grep -qx "$DATA_DISK"; then :; fi
find "$d" -mindepth 1 |
  grep -E -q .
ps -o command= | grep --quiet census
psql -tAc "SELECT 1" | \
  grep -q 1
first=$(git rev-list HEAD | head -n 1)
p=$(pmset -g batt|head -1)
limactl list | grep -m1 Running
ls | grep -il x
ls | grep --max-count=1 x
EOF
cat > "$tmp/good.sh" <<'EOF'
grep -qx -- "$VM" <<<"$LIMA_VMS"
grep -vqE '^(list|--version)( |$)' "$log"
gzip -dc "$t" | grep -caiF -- "$user"
true || grep -q x "$f"
limactl list | awk '{print $1}'
first=$(git rev-list HEAD | sed -n 1p)
tail -f "$log" | grep --line-buffered -E '.'
x=$(ls | grep -oE '[0-9]+' | tr -d ' ')
EOF
bad=$(hits "$tmp/bad.sh" | wc -l | tr -d ' ') good=$(hits "$tmp/good.sh")
result "$([[ $bad == 9 && -z $good ]] && echo 1 || echo 0)" \
  "pipe-guard self-test: flags the 9 bad forms ($bad flagged), passes the 8 safe ones${good:+ (flagged: $good)}"
files=()
while IFS= read -r -d '' f; do [[ $f == "$SLICE/tests/pipe-guard.sh" ]] || files+=("$f"); done \
  < <(find "$SLICE" \( -path "$SLICE/results" -o -path "$SLICE/.runs" -o -name node_modules \) -prune -o \
        \( -name '*.sh' -o -name '*.py' -o -name '*.cjs' -o -name '*.js' \) -print0)
lines=$(cat "${files[@]}" | wc -l | tr -d ' ')
result "$([[ ${#files[@]} -ge 10 && $lines -ge 5000 ]] && echo 1 || echo 0)" \
  "pipe-guard: scans the slice's shell, Python and JavaScript files (${#files[@]} files, $lines lines)"
found=$(hits "${files[@]}")
result "$([[ -z $found ]] && echo 1 || echo 0)" \
  "pipe-guard: no pipe into a reader that stops early (read the output whole instead)${found:+: $(tr '\n' ' ' <<<"$found")}"
echo "pipe-guard: $failures failed"
((failures == 0))
