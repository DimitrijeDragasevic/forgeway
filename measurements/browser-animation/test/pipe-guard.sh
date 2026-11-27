#!/usr/bin/env bash
# Static guard: no shell script of the slice pipes a command into grep -q
# (or --quiet, --silent). grep -q exits at its first match, the writer can then
# die of SIGPIPE, and under pipefail the pipeline fails although the match was
# found: run.sh could miss a host sleep that way, when many Sleep entries were
# piped into grep -q, and accept the run. Read the output whole instead ($(...)
# or a here-string) and match on that.
# First proves it flags the bad forms (on one line and across a line ending in
# "|" or "\") and passes the safe ones, then scans every shell script of the
# slice but this one, whose samples are the bad forms: run.sh, vm/ and test/
# (the output directories, results/ and the hidden ones, are not scanned).
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# A "|" that is not part of "||", then grep with -q among its options.
export PAT='(^|[^|])\|[[:space:]]*grep([[:space:]]+-[^[:space:]]+)*[[:space:]]+(-[[:alnum:]]*q[[:alnum:]]*|--quiet|--silent)([[:space:]]|$)'
# hits FILE...: file:line of each pipe into grep -q, continued lines joined.
hits() {
  awk 'BEGIN { pat = ENVIRON["PAT"] }
       FNR == 1 { buf = "" }
       { if (buf == "") start = FNR
         buf = buf $0
         if (buf ~ /(\||\\)[[:space:]]*$/) { sub(/\\[[:space:]]*$/, "", buf); buf = buf " "; next }
         if (buf ~ pat) print FILENAME ":" start
         buf = "" }' "$@"
}
failed=0
cat > "$tmp/bad.sh" <<'EOF'
if ! limactl list -q 2>/dev/null | grep -qx "$VM"; then :; fi
find "$d" -mindepth 1 |
  grep -E -q .
ps -o command= | grep --quiet census
psql -tAc "SELECT 1" | \
  grep -q 1
EOF
cat > "$tmp/good.sh" <<'EOF'
grep -qx -- "$VM" <<<"$LIMA_VMS"
grep -vqE '^(list|--version)( |$)' "$log"
gzip -dc "$t" | grep -caiF -- "$user"
true || grep -q x "$f"
limactl list | awk '{print $1}'
EOF
if [ "$(hits "$tmp/bad.sh" | wc -l | tr -d ' ')" != 4 ] || [ -n "$(hits "$tmp/good.sh")" ]; then
  echo "FAIL pipe-guard self-test: bad forms flagged: $(hits "$tmp/bad.sh" | tr '\n' ' '); safe forms flagged: $(hits "$tmp/good.sh" | tr '\n' ' ')"
  failed=1
fi
files=()
while IFS= read -r -d '' f; do [ "$f" = "$here/test/pipe-guard.sh" ] || files+=("$f"); done \
  < <(find "$here" -name '*.sh' -not -path "$here/results/*" -not -path "$here/.*" -print0)
lines=$(cat "${files[@]}" | wc -l | tr -d ' ')
# run.sh, test/offline.sh, test/run-sim.sh and the five scripts of vm/
if [ "${#files[@]}" -lt 8 ] || [ "$lines" -lt 500 ]; then
  echo "FAIL pipe-guard scanned only ${#files[@]} files, $lines lines"
  failed=1
fi
found=$(hits "${files[@]}")
if [ -n "$found" ]; then
  echo "FAIL a pipe into grep -q (read the output whole instead):"; echo "$found"
  failed=1
fi
[ "$failed" = 1 ] || echo "ok   pipe-guard: no pipe into grep -q in ${#files[@]} scripts ($lines lines); self-test flags 4 bad forms, passes 5 safe ones"
exit $failed
