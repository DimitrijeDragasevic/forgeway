#!/usr/bin/env bash
# A guard for one class of fault: Python run as root in the VM writing bytecode
# (__pycache__) into ~/ff/code, which the user's next run on the same VM then
# cannot remove. Every line of the slice's tracked scripts that runs python3
# under sudo must give it -B. The guard is first shown to flag a planted bad
# line and to pass its good form, then run over the slice's tracked .sh and .py
# files (this one aside), which must include the provisioning's own sudo python3 line.
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failed=0

# python3 as a command word (not a package name such as python3-psycopg) on a line that runs sudo
sudo_py='(^|[^[:alnum:]_-])sudo([ "'"'"',]|[ "'"'"',].*[ "'"'"'/])python3(\.[0-9]+)?([ "'"'"',]|$)'
# -B among its options: -B, or a group of short options holding B (-IB, -BI)
has_b='(^|[ "'"'"',])-[[:alpha:]]*B[[:alpha:]]*([ "'"'"',]|$)'
# scan FILE...: prints file:line of every sudo python3 line without -B; exits 1 when there is one
scan() { local f n line bad=0; for f in "$@"; do
  n=0
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    if [[ $line =~ $sudo_py ]] && ! [[ $line =~ $has_b ]]; then echo "$f:$n"; bad=1; fi
  done < "$f"
done; return $bad; }
# count FILE...: the number of sudo python3 lines, with or without -B
count() { cat "$@" | while IFS= read -r line || [ -n "$line" ]; do [[ $line =~ $sudo_py ]] && echo; done | wc -l | tr -d ' '; }

check() { if [ "$2" = 0 ]; then echo "ok   $1"; else echo "FAIL $1"; failed=1; fi; }

printf '%s\n' 'sudo python3 -I "$CODE/vm/filesystems.py"' 'run(["sudo", "-n", "python3", "-I", "x.py"])' \
  'sudo -n python3 x.py' > "$tmp/bad.sh"
printf '%s\n' 'sudo python3 -I -B "$CODE/vm/filesystems.py"' 'run(["sudo", "-n", "python3", "-I", "-B", "x.py"])' \
  'sudo -n python3 -IB x.py' 'sudo apt-get install -y python3-psycopg' 'python3 -I bench.py' > "$tmp/good.sh"
got=$(scan "$tmp/bad.sh"); s=$?
want=$(printf '%s\n' "$tmp/bad.sh:1" "$tmp/bad.sh:2" "$tmp/bad.sh:3")
if [ "$s" = 1 ] && [ "$got" = "$want" ]; then s=0; else s=1; fi
check "planted sudo python3 lines without -B are each flagged" "$s"
scan "$tmp/good.sh" >/dev/null
check "control: -B in either form, a python3 package name and python3 without sudo pass" $?

files=()
while IFS= read -r f; do  # this file's own planted lines aside
  [ "$f" = test/root-bytecode.sh ] || files+=("$here/$f")
done < <(git -C "$here" ls-files -- '*.sh' '*.py')
[ "${#files[@]}" -ge 10 ] && printf '%s\n' "${files[@]}" | grep -qx "$here/vm/provision.sh" &&
  [ "$(count "$here/vm/provision.sh")" -ge 1 ]
check "the scan covers the slice's ${#files[@]} tracked scripts, the provisioning's sudo python3 line among them" $?
got=$(scan "${files[@]}"); s=$?
check "no sudo python3 without -B in the slice's scripts${got:+: $(echo "$got" | sed "s|$here/||" | tr '\n' ' ')}" "$s"

echo "failures: $failed"
exit $failed
