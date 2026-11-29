#!/usr/bin/env bash
# vm/provision.sh's masking of the guest's upgrade units, run on the host with
# stand-ins for sudo, systemctl, dpkg and apt-get (nothing is installed):
#   - a unit systemctl does not know fails provisioning under its own name,
#     not the name of the unit after it (systemctl is-enabled of several units
#     prints no state line for one it does not know);
#   - a mask that fails stops provisioning and shows systemctl's own error;
#   - control: every unit masked passes the check and provisioning goes on to
#     the package install (where the apt-get stand-in stops it).
set -uo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/home/rc/code/vm" "$tmp/bin"
cp "$here/vm/analysis.py" "$tmp/home/rc/code/vm/"
# sudo: runs the command as it is, environment assignments included.
printf '#!/bin/sh\nexec env "$@"\n' > "$tmp/bin/sudo"
# systemctl: stop succeeds; mask fails when MASK_FAILS is set; is-enabled
# prints "masked" for each unit but $MISSING, for which, as systemctl does, it
# prints only an error.
cat > "$tmp/bin/systemctl" <<'EOF'
#!/usr/bin/env bash
case $1 in
  stop) exit 0 ;;
  mask) [ -z "${MASK_FAILS:-}" ] || { echo "Failed to mask unit: Access denied" >&2; exit 1; }; exit 0 ;;
  is-enabled)
    shift
    for u in "$@"; do
      if [ "$u" = "${MISSING:-}" ]; then echo "Failed to get unit file state for $u: No such file or directory" >&2
      else echo masked; fi
    done
    exit 1 ;;
esac
echo "stand-in systemctl: unexpected $*" >&2; exit 1
EOF
printf '#!/bin/sh\nexit 0\n' > "$tmp/bin/dpkg"
printf '#!/bin/sh\necho "apt-get reached"\nexit 1\n' > "$tmp/bin/apt-get"
chmod +x "$tmp/bin/"*
failed=0
prov() { HOME="$tmp/home" PATH="$tmp/bin:$PATH" bash "$here/vm/provision.sh" > "$tmp/out" 2>&1; }
check() { if [ "$2" = 0 ]; then echo "ok   $1"; else echo "FAIL $1"; sed 's/^/     /' "$tmp/out"; failed=1; fi; }

MISSING=apt-daily-upgrade.timer prov
s=$?
[ "$s" != 0 ] && grep -qx "not masked: apt-daily-upgrade.timer (no state)" "$tmp/out" && ! grep -q "apt-get reached" "$tmp/out"
check "a unit systemctl does not know fails provisioning under its own name" $?

MASK_FAILS=1 prov
s=$?
[ "$s" != 0 ] && grep -qx "Failed to mask unit: Access denied" "$tmp/out" && ! grep -q "apt-get reached" "$tmp/out"
check "a failed mask stops provisioning and shows systemctl's error" $?

prov
grep -qx "apt-get reached" "$tmp/out" && ! grep -q "not masked" "$tmp/out"
check "control: every unit masked passes the check" $?
exit $failed
