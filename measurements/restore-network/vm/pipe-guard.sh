#!/usr/bin/env bash
# Static guard: no shell script of the slice pipes a command into grep -q
# (or --quiet, --silent). grep -q exits at its first match, the writer can then
# die of SIGPIPE, and under pipefail the pipeline fails although the match was
# found: setup.sh's Firecracker version check could take the installed
# version for a missing one that way. Read the output whole instead ($(...) or
# a here-string) and match on that.
# First proves it flags the bad forms (on one line and across a line ending in
# "|" or "\") and passes the safe ones, then scans every shell script of the
# slice but this one, whose samples are the bad forms.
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
if [[ ! -x /usr/local/bin/firecracker ]] || ! /usr/local/bin/firecracker --version | grep -q "$FC_VERSION"; then :; fi
ip netns list |
  grep -E -q '^mf1( |$)'
ss -HMl | grep --quiet ":$NATIVE_PORT"
criu check 2>&1 | \
  grep -q 'Looks good'
EOF
cat > "$tmp/good.sh" <<'EOF'
[[ $fc_have == *"$FC_VERSION"* ]]
grep -q "$FC_VERSION" <<<"$fc_have"
journalctl -k -b -o cat --no-pager | grep -E 'kvm \['
true || grep -q x "$f"
ip netns list | awk '$1 ~ /^mf[0-9]+$/ {print $1}'
EOF
if [ "$(hits "$tmp/bad.sh" | wc -l | tr -d ' ')" != 4 ] || [ -n "$(hits "$tmp/good.sh")" ]; then
  echo "FAIL pipe-guard self-test: bad forms flagged: $(hits "$tmp/bad.sh" | tr '\n' ' '); safe forms flagged: $(hits "$tmp/good.sh" | tr '\n' ' ')"
  failed=1
fi
files=()
while IFS= read -r -d '' f; do [ "$f" = "$here/vm/pipe-guard.sh" ] || files+=("$f"); done \
  < <(find "$here" -name '*.sh' -not -path '*/results*' -not -path '*/quick-results*' -print0)
lines=$(cat "${files[@]}" | wc -l | tr -d ' ')
if [ "${#files[@]}" -lt 6 ] || [ "$lines" -lt 800 ]; then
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
