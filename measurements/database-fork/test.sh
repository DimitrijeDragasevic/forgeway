#!/bin/bash
# Proofs for run.sh and the guest checks that need no measurement.
#   1. on the host: check.py: every rule fails on its bad case (check.py --selftest); the clock-step repeats and the
#      summary's counts (test-host/guest_units.py)
#   2. the full-run path of run.sh, under /bin/bash (3.2 on macOS), on a committed copy of this directory in a scratch
#      git repository, against stand-ins for limactl and pmset (test-host/): every refusal before the VM is touched,
#      every rejection, and acceptance of all three subjects; then that results/ holds no subjects accepted at
#      different commits or source hashes. No VM; about 8 minutes.
#   3. with the VM: both sizes of --sizes "1gb 10gb" and the dump subject reach the real guest with their arguments
#      intact, and a failed guest run (MF_TEST_GUEST_FAIL=1) leaves the accepted results in place; then a probe of the
#      data disk prints what btrfs filesystem df and compsize each show of a small file written and fsynced, before
#      and after a sync (the reason common.py's alloc_reading syncs before it compares); then the real start of a
#      subject on a cleaned data disk (Bench, the golden copy at pgbench scale 1, the source); then that a dump fork
#      of that source gets no autovacuum or autoanalyze run and a reading after it is accepted at once; then that a
#      removed WAL segment held open is counted as WAL: a reading while it is held equals the reading after its close
#      (data and unaccounted; metadata within the sum of the two readings' bounds), with a snap fork sharing part of
#      its extents, with none, with a segment written under load, and with a snap fork sharing all of a segment
#      written under load; mutants of the count are caught, each on the figure it breaks, and the reading of 18b566b
#      stops the run. Skipped with --no-vm. It first takes this slice's entry in the shared machine lock, in the
#      directory MF_VM_LOCK_DIR names, and does not start without it; at the end, a failure or a signal it stops the
#      VM before it removes the entry, and keeps the entry if the stop fails (test-host/vm-entry.sh; step 1 proves it).
set -u -o pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
NOVM=0; [ "${1:-}" = --no-vm ] && NOVM=1
FAIL=0
ok() { echo "ok   $*"; }
bad() { echo "FAIL $*"; FAIL=1; }

# ---- 1
python3 "$HERE/guest/check.py" --selftest >/dev/null && ok "check.py: every rule fails on its bad case" || bad "check.py --selftest"
GU=$(python3 -B "$HERE/test-host/guest_units.py" "$HERE/guest" 2>/dev/null) || FAIL=1
echo "$GU" | grep -E '^(ok|MISS)'; echo "$GU" | grep -q '^MISS' && FAIL=1
# run.sh's guest-side wait for no apt or dpkg process, taken out of run.sh and run against a stand-in ps (and a sleep
# that returns at once); on a real Ubuntu guest unattended-upgrades.service keeps its shutdown helper running, also
# named unattended-upgr, and a wait that counted it would refuse every run after 15 min
WAIT=$(sed -n "/: wait-apt-quiet/,/' < \/dev\/null/p" "$HERE/run.sh" | sed "1s/.*bash -c '//; \$s/' < \/dev\/null.*//")
WB=$(mktemp -d "${TMPDIR:-/tmp}/mf-dbfork-wait.XXXXXX")
# the stand-in ps prints MF_PS, and MF_PS_BUSY instead on every 20th call (counted in $WB/n)
printf '#!/bin/sh\nn=$(( $(cat "%s/n" 2>/dev/null || echo 0) + 1 )); echo $n > "%s/n"\nif [ -n "$MF_PS_BUSY" ] && [ $((n %% 20)) = 0 ]; then printf "%%b" "$MF_PS_BUSY"; else printf "%%b" "$MF_PS"; fi\n' "$WB" "$WB" > "$WB/ps"
printf '#!/bin/sh\n' > "$WB/sleep"; chmod +x "$WB/ps" "$WB/sleep"
wait_rc() { rm -f "$WB/n"; MF_PS=$1 MF_PS_BUSY=${3:-} PATH="$WB:$PATH" bash -c "${2:-$WAIT}" >/dev/null 2>&1; echo $?; }
HELPER='unattended-upgr  /usr/bin/python3 /usr/share/unattended-upgrades/unattended-upgrade-shutdown --wait-for-signal\nsystemd         /sbin/init\n'
[ -n "$WAIT" ] && [ "$(wait_rc "$HELPER")" = 0 ] &&
  ok "apt wait: the always-running unattended-upgrade-shutdown helper is not waited for" || bad "apt wait: the shutdown helper is waited for, or the wait was not found in run.sh"
[ "$(wait_rc "${HELPER}unattended-upgr  /usr/bin/python3 /usr/bin/unattended-upgrade\n")" = 1 ] &&
  [ "$(wait_rc 'dpkg            /usr/bin/dpkg --configure -a\n')" = 1 ] &&
  ok "apt wait: a running upgrade or dpkg makes it time out" || bad "apt wait: a running upgrade or dpkg did not make it time out"
# an apt-helper (apt's download helper, which an upgrade runs) every 20 s: never 30 s quiet in a row, so it times out;
# a wait that counted quiet seconds without starting again at a busy one would end. The second line proves the stand-in
# catches that wait.
BUSY='apt-helper      /usr/lib/apt/apt-helper download-file\n'
NORESET=$(printf '%s' "$WAIT" | sed 's/then q=0; else/then :; else/')
[ "$(wait_rc "$HELPER" "" "$BUSY")" = 1 ] && ok "apt wait: an apt-helper now and then keeps it waiting until it times out" ||
  bad "apt wait: it ended while an apt-helper ran every 20 s"
[ "$NORESET" != "$WAIT" ] && [ "$(wait_rc "$HELPER" "$NORESET" "$BUSY")" = 0 ] &&
  ok "apt wait: the varying ps catches a wait that does not start its count again at a busy second" || bad "apt wait: the mutant that never resets its count was not caught"
rm -rf "$WB"
# the check in the accept-all case below that no upgrade was stopped or killed: proved here on lines of its own
kills_upgrade() { LC_ALL=C grep -aE '^shell .* (systemctl (stop|kill|restart) [^|]*\.service|p?kill .*(apt|dpkg|unattended|needrestart))' "$1" >/dev/null; }
KU=$(mktemp "${TMPDIR:-/tmp}/mf-dbfork-kills.XXXXXX")
for l in 'shell mf-database-fork -- sudo systemctl stop unattended-upgrades.service' 'shell mf-database-fork -- sudo systemctl kill apt-daily-upgrade.service' \
         'shell mf-database-fork -- sudo pkill -f unattended-upgrade' 'shell mf-database-fork -- sudo kill -TERM dpkg'; do
  echo "$l" > "$KU"; kills_upgrade "$KU" || bad "no-kill check: it misses: $l"; done
printf '%s\n' 'shell mf-database-fork -- sudo systemctl stop apt-daily.timer apt-daily-upgrade.timer' "shell mf-database-fork -- pkill -INT -f mf/bench\\.py" > "$KU"
kills_upgrade "$KU" && bad "no-kill check: it counts the timers' stop or the benchmark's interrupt" || ok "no-kill check: catches systemctl stop or kill of a service and pkill or kill of apt or dpkg, and nothing run.sh does"
rm -f "$KU"
# the private-text checks below read files as text in the C locale: macOS grep in a UTF-8 locale misses a fixed
# string after a byte that is not UTF-8 on the same line (the note says whether this host's plain grep does)
has_text() { LC_ALL=C grep -qaF -- "$1" "$2"; }
PT=$(mktemp "${TMPDIR:-/tmp}/mf-dbfork-text.XXXXXX"); printf '{"e":"caf\351"} %s\n' "$(id -un)" > "$PT"
LC_ALL=en_US.UTF-8 has_text "$(id -un)" "$PT" && ok "private-text check: finds the user name after a byte that is not UTF-8, in a UTF-8 locale" ||
  bad "private-text check: misses the user name after a byte that is not UTF-8"
LC_ALL=en_US.UTF-8 grep -qF -- "$(id -un)" "$PT" && echo "note: this host's grep finds it in a UTF-8 locale too" || echo "note: this host's grep misses it in a UTF-8 locale"
rm -f "$PT"
# step 3's entry in the shared machine lock (test-host/vm-entry.sh), against a scratch lock directory and a stand-in
# limactl: refused while a final holds or waits for the machine, another test of this slice holds the entry, or no
# existing lock directory is named, and removed however the shell holding it ends, after the VM it may have started is
# stopped (or found stopped, or not there at all); kept when that stop fails and the VM may still run
ML=$(mktemp -d "${TMPDIR:-/tmp}/mf-dbfork-lock.XXXXXX")
ENTRY="$ML/mf-vm.tests/database-fork"
LB=$(mktemp -d "${TMPDIR:-/tmp}/mf-dbfork-limactl.XXXXXX")
# the stand-in logs each stop, with whether the entry was still there; with MF_STOP_FAILS set its stop fails, and the
# VM's status listing prints that status, except: missing (the status listing fails with no output, as Lima's does for
# a VM that does not exist, and the names listed are others), status-fails (the status listing fails, but the VM is
# among the names) and unlisted (every listing fails)
cat > "$LB/limactl" <<'EOF'
#!/bin/sh
case $1 in
  stop) if [ -e "$MF_ENTRY/owner" ]; then w=held; else w=gone; fi; echo "stop $2 $w" >> "$MF_LIMACTL_LOG"
    [ -z "${MF_STOP_FAILS:-}" ] || exit 1 ;;
  list) case $3:${MF_STOP_FAILS:-} in
      *:unlisted) exit 1 ;;
      '{{.Name}}:status-fails') printf 'default\nmf-database-fork\n' ;;
      '{{.Name}}:'*) printf 'default\nmf-database-fork-old\n' ;;
      *:missing|*:status-fails) exit 1 ;;
      *) echo "${MF_STOP_FAILS:-Stopped}" ;;
    esac ;;
  *) exit 1 ;;
esac
EOF
chmod +x "$LB/limactl"
LBENV=(MF_ENTRY="$ENTRY" MF_LIMACTL_LOG="$LB/log" PATH="$LB:$PATH")
hold() { : > "$LB/log"; env "${LBENV[@]}" MF_VM_LOCK_DIR="$1" bash -c '. "$0"; hold_vm_entry "test.sh probe" || exit 9; '"${2:-exit 0}" "$HERE/test-host/vm-entry.sh" 2>"$LB/err"; }
no_dir() { grep -qxF "MF_VM_LOCK_DIR does not name the machine lock's directory: not starting the VM" "$LB/err"; }
hold ""; [ $? = 9 ] && no_dir && ok "vm entry: refused with no lock directory named" || bad "vm entry: taken, or refused for another reason, with no lock directory named"
hold "$ML/missing"; [ $? = 9 ] && no_dir && [ ! -e "$ML/missing" ] && ok "vm entry: refused, and nothing made, when the lock directory named does not exist" ||
  bad "vm entry: taken, refused for another reason, or the directory made, when the lock directory named does not exist"
for m in mf-vm.lock mf-vm.next; do
  mkdir "$ML/$m"; echo "a final" > "$ML/$m/owner"
  hold "$ML"; [ $? = 9 ] && [ ! -e "$ENTRY" ] && [ "$(cat "$ML/$m/owner")" = "a final" ] &&
    ok "vm entry: refused while $m exists, and nothing left" || bad "vm entry: taken, or left behind, while $m exists"
  rm -r "${ML:?}/$m"
done
mkdir -p "$ENTRY"; echo "another test" > "$ENTRY/owner"
hold "$ML"; [ $? = 9 ] && [ "$(cat "$ENTRY/owner")" = "another test" ] && ok "vm entry: refused while this slice's entry is held, which is left as it was" ||
  bad "vm entry: taken over, or removed, while another test held it"
rm -r "$ENTRY"
hold "$ML" 'grep -qx "slice database-fork" "$VM_ENTRY/owner" && grep -q "^time 20" "$VM_ENTRY/owner" && grep -qx "command test.sh probe" "$VM_ENTRY/owner"'
[ $? = 0 ] && [ ! -e "$ENTRY" ] && [ ! -s "$LB/log" ] && ok "vm entry: held with its owner (slice, time, command) and removed at exit, with no VM stopped" ||
  bad "vm entry: owner file wrong, entry left after exit, or a VM stopped that the shell did not start"
hold "$ML" 'exit 3'; [ $? = 3 ] && [ ! -e "$ENTRY" ] && ok "vm entry: removed when the shell fails" || bad "vm entry: left after a failure"
hold "$ML" 'vm_entry_stops mf-database-fork; exit 3'
[ $? = 3 ] && [ ! -e "$ENTRY" ] && [ "$(cat "$LB/log")" = "stop mf-database-fork held" ] &&
  ok "vm entry: after the VM was started, the shell's exit stops it, then removes the entry" || bad "vm entry: at exit after the VM was started: $(cat "$LB/log")"
kept="the VM could not be stopped: the machine lock entry mf-vm.tests/database-fork is kept, so no final starts beside it; stop the VM, then remove the entry"
MF_STOP_FAILS=Running hold "$ML" 'vm_entry_stops mf-database-fork; release_vm_entry; exit $?'
[ $? = 1 ] && [ "$(sed -n 1p "$ENTRY/owner" 2>/dev/null)" = "slice database-fork" ] && [ "$(cat "$LB/err")" = "$kept" ] &&
  [ "$(cat "$LB/log")" = "stop mf-database-fork held" ] && ok "vm entry: a stop that fails keeps the entry, says so once, and fails the release" ||
  bad "vm entry: after a failed stop: entry $( [ -e "$ENTRY" ] && echo kept || echo removed ), stops: $(cat "$LB/log" | tr '\n' ';')"
rm -rf "$ENTRY"
MF_STOP_FAILS=Running hold "$ML" 'vm_entry_stops mf-database-fork; exit 0'
[ -e "$ENTRY/owner" ] && [ "$(cat "$LB/err")" = "$kept" ] && ok "vm entry: a stop that fails at the shell's exit keeps the entry and says so" || bad "vm entry: removed, or not said, after a failed stop at exit"
rm -rf "$ENTRY"
MF_STOP_FAILS=Stopped hold "$ML" 'vm_entry_stops mf-database-fork; release_vm_entry; exit $?'
[ $? = 0 ] && [ ! -e "$ENTRY" ] && ok "vm entry: a stop that fails on a VM listed as Stopped removes the entry" || bad "vm entry: kept, or the release failed, for a VM already stopped"
rm -rf "$ENTRY"
MF_STOP_FAILS=missing hold "$ML" 'vm_entry_stops mf-database-fork; release_vm_entry; exit $?'
[ $? = 0 ] && [ ! -e "$ENTRY" ] && [ ! -s "$LB/err" ] && ok "vm entry: a stop that fails on a VM that does not exist (its status listing fails, the names listed are others) removes the entry" ||
  bad "vm entry: kept, or the release failed, for a VM that does not exist"
rm -rf "$ENTRY"
# a VM whose status is neither Stopped nor readable as absent may still run: kept
for st in Broken Starting status-fails unlisted; do
  MF_STOP_FAILS=$st hold "$ML" 'vm_entry_stops mf-database-fork; release_vm_entry; exit $?'
  [ $? = 1 ] && [ -e "$ENTRY/owner" ] && [ "$(cat "$LB/err")" = "$kept" ] && ok "vm entry: a stop that fails with the VM's listing $st keeps the entry" ||
    bad "vm entry: removed, or not said, after a failed stop with the VM's listing $st"
  rm -rf "$ENTRY"
done
# A signal: the trap's exit status 128+N, after the VM is stopped and the entry removed. (Started in the background,
# the shell would begin with INT and QUIT ignored, which it then cannot trap; perl restores the defaults a shell started
# from a terminal has, runs the shell as its child, and exits 200+N when signal N ended it: a signal without its trap
# ends bash by the signal, which the status tells from the trap's exit.)
for sig in HUP INT QUIT TERM; do
  : > "$LB/log"; rm -f "$LB/sh.pid"
  env "${LBENV[@]}" MF_VM_LOCK_DIR="$ML" perl -e '$SIG{$_} = "DEFAULT" for qw(HUP INT QUIT TERM); my $p = fork() // die;
    if (!$p) { exec @ARGV; die } waitpid($p, 0); exit($? & 127 ? 200 + ($? & 127) : $? >> 8)' bash -c \
    '. "$0"; hold_vm_entry probe || exit 9; vm_entry_stops mf-database-fork; echo $$ > "$1"; while :; do sleep 0.1; done' \
    "$HERE/test-host/vm-entry.sh" "$LB/sh.pid" 2>/dev/null & pid=$!
  seen=0; for _ in $(seq 50); do [ -e "$ENTRY/owner" ] && [ -s "$LB/sh.pid" ] && { seen=1; break; }; sleep 0.1; done
  sh=$(cat "$LB/sh.pid" 2>/dev/null)
  [ -n "$sh" ] && kill -"$sig" "$sh"
  for _ in $(seq 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
  kill -0 "$pid" 2>/dev/null && { [ -n "$sh" ] && kill -KILL "$sh"; kill -KILL "$pid"; }
  wait "$pid" 2>/dev/null; st=$?
  want=$((128 + $(kill -l "$sig")))
  [ $seen = 1 ] && [ $st = $want ] && [ ! -e "$ENTRY" ] && [ "$(cat "$LB/log")" = "stop mf-database-fork held" ] &&
    ok "vm entry: on $sig, the VM stopped, then the entry removed (exit $want)" ||
    bad "vm entry: on $sig: held $seen, exit $st (wanted $want), entry $( [ -e "$ENTRY" ] && echo left || echo removed ), stops: $(cat "$LB/log" | tr '\n' ';')"
  rm -rf "$ENTRY"
done
rm -r "$ML" "$LB"
# and step 3 holds it before it touches the VM: an uncommented call, which exits on refusal, comes before the first line
# of step 3 that runs limactl or run.sh; and the VM is handed to the release before anything that starts it (limactl
# start, or run.sh). The guards are shown to catch a step 3 that calls run.sh first, never takes the entry, takes it in
# a comment or without exiting on refusal, or hands the VM over only after limactl start or after run.sh.
entry_first() { awk '/^# ---- 3/ { s = 1; next } !s || /^[[:space:]]*#/ { next }
    /^hold_vm_entry .*\|\| \{.*; exit [1-9][0-9]*; \}$/ { ok = 1; exit } /limactl|run\.sh|hold_vm_entry/ { exit } END { exit !ok }' "$1" &&
  grep -q '^\. "\$HERE/test-host/vm-entry.sh"' "$1"; }
stop_first() { awk '/^# ---- 3/ { s = 1; next } !s || /^[[:space:]]*#/ { next }
    /^vm_entry_stops mf-database-fork$/ { ok = 1; exit } /limactl start|run\.sh/ { exit } END { exit !ok }' "$1"; }
EF=$(mktemp "${TMPDIR:-/tmp}/mf-dbfork-step3.XXXXXX")
mut() { sed "$1" "$HERE/test.sh" > "$EF"; "$2" "$EF"; echo $?; }
early=$(mut '/^# ---- 3/a\
"$HERE/run.sh" --quick' entry_first)
never=$(mut '/hold_vm_entry/d' entry_first)
commented=$(mut 's/^hold_vm_entry /# hold_vm_entry /' entry_first)
noexit=$(mut 's/^\(hold_vm_entry "[^"]*"\).*/\1 || bad "no entry"/' entry_first)
late=$(mut '/^vm_entry_stops mf-database-fork$/d
/^limactl start mf-database-fork/a\
vm_entry_stops mf-database-fork' stop_first)
afterrun=$(mut '/^vm_entry_stops mf-database-fork$/d
/^MF_TEST_GUEST_FAIL=1 "\$HERE\/run.sh"/a\
vm_entry_stops mf-database-fork' stop_first)
rm -f "$EF"
entry_first "$HERE/test.sh" && stop_first "$HERE/test.sh" && [ "$early $never $commented $noexit $late $afterrun" = "1 1 1 1 1 1" ] &&
  ok "step 3 takes its vm entry before it runs limactl or run.sh, and hands the VM to its release before run.sh or limactl start (and the guards catch each mistake)" ||
  bad "step 3 can touch the VM without its vm entry, or start it before its release would stop it (mutants caught, 1 each: early $early, never $never, commented $commented, no exit $noexit, late $late, after run.sh $afterrun)"

# ---- 2
FP=$(mktemp -d "${TMPDIR:-/tmp}/mf-dbfork-fullpath.XXXXXX")
REPO=$FP/repo/measurements/database-fork
mkdir -p "$REPO/results/pgbench-1gb" "$FP/tmp"
cp "$HERE/run.sh" "$HERE/.gitignore" "$REPO/"
(cd "$HERE" && COPYFILE_DISABLE=1 tar --exclude __pycache__ -cf - guest) | tar -xf - -C "$REPO"
echo "accepted before the test" > "$REPO/results/pgbench-1gb/sentinel"
git -C "$FP/repo" init -q && git -C "$FP/repo" add -A &&
  git -C "$FP/repo" -c user.name=test -c user.email=test@invalid commit -qm base || bad "scratch repository"
printf 'not a real dump\n' > "$FP/a dump.dump"
CASE=
results_consistent() { # DIR: every subject in it was accepted at one commit with one source hash; prints the mismatch.
  # Returns 2 when DIR holds no accepted subject, which is not a pass
  local c h
  ls "$1"/*/run-info.txt >/dev/null 2>&1 || return 2
  c=$(sed -n 's/^commit: //p' "$1"/*/run-info.txt 2>/dev/null | sort -u)
  h=$(sed -n 's/^source hash[^:]*: //p' "$1"/*/run-info.txt 2>/dev/null | sort -u)
  [ "$(printf '%s' "$c" | grep -c .)" -le 1 ] && [ "$(printf '%s' "$h" | grep -c .)" -le 1 ] && return 0
  echo "commits: $(echo $c); source hashes: $(echo $h)"; return 1
}
# full NAME WANT_RC [VAR=value...] -- [run.sh args...]: one full run under /bin/bash against the stand-ins
full() {
  CASE=$1; local want=$2; shift 2
  local vars=(); while [ "$1" != -- ]; do vars+=("$1"); shift; done; shift
  rm -rf "$FP/stub" "$FP/tmp"/mf-database-fork-samples.*; mkdir -p "$FP/stub"
  env MF_STUB_DIR="$FP/stub" TMPDIR="$FP/tmp" PATH="$HERE/test-host/bin:$PATH" ${vars[@]+"${vars[@]}"} \
    /bin/bash "$REPO/run.sh" "$@" > "$FP/$CASE.out" 2>&1
  RC=$?
  # each case starts from the committed copy: an accepted subject leaves results/ changed, which refuses the next full run
  RES=$FP/results-$CASE; cp -R "$REPO/results" "$RES" 2>/dev/null
  git -C "$FP/repo" checkout -q -- . && git -C "$FP/repo" clean -fdq || bad "$CASE: could not reset the scratch repository"
  [ "$RC" = "$want" ] || { bad "$CASE: exit $RC, expected $want: $(tail -2 "$FP/$CASE.out" | tr '\n' ' ')"; return 1; }
}
has() { grep -q -- "$1" "$FP/$CASE.out" && ok "$CASE${2:+: $2}" || bad "$CASE: no '$1' in: $(tail -2 "$FP/$CASE.out" | tr '\n' ' ')"; }
vm_untouched() { ! grep -qE '^(create|start|shell)' "$FP/stub/limactl-calls.txt" 2>/dev/null && ok "$CASE: refused before the VM was created, started or used" || bad "$CASE: the VM was touched"; }
last_rejected() { ls -d "$REPO"/rejected/*-"$1" 2>/dev/null | tail -1; }
sentinel() { [ "$(cat "$RES/pgbench-1gb/sentinel" 2>/dev/null)" = "accepted before the test" ] && ok "$CASE: accepted results left in place" || bad "$CASE: accepted results changed"; }
# a VM found running, as a benchmark in it needs: only read in (the listings and pgrep), never started, stopped or
# changed (no sudo, mask, snap, apt, dpkg, ntp or docker command, no copy)
only_read() { local w; w=$(grep -vE '^(--version|disk ls|list |shell mf-database-fork -- pgrep -f mf/bench)' "$FP/stub/limactl-calls.txt")
  [ -z "$w" ] && ok "$CASE: the VM was only read, not started, stopped or changed" || bad "$CASE: calls that change or stop the VM: $(printf '%s' "$w" | tr '\n' ';')"; }
no_samples_left() { ls "$FP/tmp"/mf-database-fork-samples.* >/dev/null 2>&1 && bad "$CASE: a samples file was left in TMPDIR" || ok "$CASE: no samples file left in TMPDIR"; }

full refuse-battery 4 "MF_STUB_POWER=Battery Power" -- --sizes 1gb --no-dump && { has "refusing a full run: the host draws from 'Battery Power'"; vm_untouched; }
touch "$REPO/guest/uncommitted.py"
full refuse-uncommitted 4 -- --sizes 1gb --no-dump && { has "refusing a full run: 1 uncommitted change"; vm_untouched; }
full refuse-running-at-start 4 MF_STUB_RUNNING_AT=1 -- --sizes 1gb --no-dump && { has "refusing a full run: other machines are running: mf-other$"; vm_untouched; }
full refuse-listing-failed-at-start 4 MF_STUB_LIST_FAIL_AT=1 -- --sizes 1gb --no-dump && { has "refusing a full run: limactl list failed"; vm_untouched; }
full refuse-vm-not-plain 4 MF_STUB_PLAIN=false -- --sizes 1gb --no-dump && { has "refusing to run: mf-database-fork was made without Lima's plain mode"; vm_untouched; }
full refuse-quick-vm-not-plain 4 MF_STUB_PLAIN=false -- --quick --sizes 1gb --no-dump && { has "refusing to run: mf-database-fork was made without Lima's plain mode" "a quick run refuses it too"; vm_untouched; }
nothing_measured() { [ ! -e "$FP/stub/home/mf-out" ] && ok "$CASE: nothing was measured" || bad "$CASE: the guest run was started"; }
# Ubuntu's automatic upgrades (README.md "Guest system"): refused before any subject when a unit is not masked or dpkg
# reports unfinished packages, and before a subject when an apt or dpkg process runs; a changed guest system rejects
full refuse-upgrades-not-masked 4 MF_STUB_UNMASKED=apt-daily-upgrade.timer -- --sizes 1gb --no-dump &&
  { has "refusing to run: apt-daily-upgrade.timer is 'static' in the VM, not masked"; nothing_measured; sentinel; }
full refuse-apt-busy 4 MF_STUB_APT_BUSY=1 -- --sizes 1gb --no-dump &&
  { has "refusing to run: an apt or dpkg process still ran in the VM after 15 min"; nothing_measured; sentinel; }
full refuse-dpkg-unfinished 4 "MF_STUB_DPKG_AUDIT=a package is only half configured" -- --sizes 1gb --no-dump &&
  { has "refusing to run: dpkg --audit in the VM reports unfinished packages (exit 0, 1 line(s) on stdout"; nothing_measured; sentinel; }
full refuse-dpkg-audit-failed 4 MF_STUB_DPKG_AUDIT_RC=1 -- --sizes 1gb --no-dump &&
  { has "refusing to run: dpkg --audit in the VM reports unfinished packages (exit 1, 0 line(s) on stdout" "a failed audit refuses with nothing on stdout"; nothing_measured; }
full refuse-dpkg-configure-failed 4 "MF_STUB_SUDO_FAIL=dpkg --configure -a" -- --sizes 1gb --no-dump &&
  { has "refusing to run: dpkg --configure -a failed in the VM"; nothing_measured; }
full refuse-mask-failed 1 "MF_STUB_SUDO_FAIL=systemctl mask" -- --sizes 1gb --no-dump &&
  { has "could not mask the automatic upgrades in the VM"; nothing_measured; }
full refuse-timer-stop-failed 1 "MF_STUB_SUDO_FAIL=systemctl stop" -- --sizes 1gb --no-dump &&
  { has "could not stop the upgrade timers in the VM"; nothing_measured; }
full refuse-snap-not-held 4 MF_STUB_SNAP_HOLD= -- --sizes 1gb --no-dump &&
  { has "refusing to run: snap refreshes could not be held in the VM"; nothing_measured; sentinel; }
full refuse-snap-set-failed 4 "MF_STUB_SUDO_FAIL=snap set" -- --sizes 1gb --no-dump &&
  { has "refusing to run: snap refreshes could not be held in the VM"; nothing_measured; }
# the hold may be answered as the time it ends (RFC 3339): accepted 11 years ahead, refused 1 year ahead
full refuse-snap-hold-near 4 "MF_STUB_SNAP_HOLD=$(date -u -v+1y +%Y-%m-%dT%H:%M:%SZ)" -- --sizes 1gb --no-dump &&
  { has "refusing to run: snap refreshes could not be held in the VM" "a hold that ends within 10 years refuses"; nothing_measured; }
full accept-snap-hold-far 0 "MF_STUB_SNAP_HOLD=$(date -v+11y +%Y-%m-%dT%H:%M:%S.123456789%z | sed -E 's/([0-9]{2})$/:\1/')" -- --sizes 1gb --no-dump &&
  has "accepted: " "a hold that ends 11 years ahead (with fractions and an offset) is accepted"
full refuse-bench-running-at-start 4 MF_STUB_VM_RUNNING=1 MF_STUB_BENCH_ALIVE_AT_START=1 -- --sizes 1gb --no-dump &&
  { has "refusing to run: a benchmark is already running in mf-database-fork"; nothing_measured; sentinel; only_read; }
# pgrep's answer lost (exit 255, as from ssh): a benchmark that cannot be ruled out counts as running
full refuse-bench-unreadable-at-start 4 MF_STUB_VM_RUNNING=1 MF_STUB_BENCH_UNREADABLE_FROM=1 -- --sizes 1gb --no-dump &&
  { has "refusing to run: a benchmark is already running in mf-database-fork, or that could not be read"; nothing_measured; only_read; }
# a refused run leaves the Lima log of the run it found as it was
printf 'the log of a running run\n' > "$FP/tmp/mf-database-fork-lima.log"
full refuse-bench-running-keeps-lima-log 4 MF_STUB_VM_RUNNING=1 MF_STUB_BENCH_ALIVE_AT_START=1 -- --sizes 1gb --no-dump &&
  { [ "$(cat "$FP/tmp/mf-database-fork-lima.log")" = "the log of a running run" ] && ok "$CASE: the Lima log is left as it was" ||
      bad "$CASE: the Lima log was changed ($(wc -c < "$FP/tmp/mf-database-fork-lima.log") bytes)"; }
# pgrep's second answer (the check before the first subject) lost, no benchmark running: the subject is refused
full refuse-bench-unreadable-before-subject 4 MF_STUB_BENCH_UNREADABLE_FROM=2 -- --sizes "1gb 10gb" --no-dump &&
  { has "refusing to run pgbench-1gb: a benchmark is still running in mf-database-fork, or that could not be read"; nothing_measured; sentinel
    ! grep -qE '^stop ' "$FP/stub/limactl-calls.txt" && [ "$(tail -1 "$FP/stub/limactl-calls.txt")" = "shell mf-database-fork -- pgrep -f mf/bench\.py" ] &&
      ok "$CASE: the VM is left running, nothing done after the refusal" || bad "$CASE: after the refusal: $(tail -2 "$FP/stub/limactl-calls.txt" | tr '\n' ';')"; }
# a VM this run started is stopped again after the refusal, as it was found
full refuse-bench-unreadable-vm-was-stopped 4 MF_STUB_BENCH_UNREADABLE_FROM=1 -- --sizes 1gb --no-dump &&
  { has "the VM is left as it was"; nothing_measured
    [ "$(grep -cE '^(start|stop) ' "$FP/stub/limactl-calls.txt")" = 2 ] && ! grep -q 'sudo' "$FP/stub/limactl-calls.txt" &&
      ok "$CASE: started and stopped again, nothing changed in it" || bad "$CASE: $(grep -E '^(start|stop) |sudo' "$FP/stub/limactl-calls.txt" | tr '\n' ';')"; }
full refuse-left-after-clean 4 "MF_STUB_LEFT=1 container(s)" -- --sizes "1gb 10gb" --no-dump &&
  { has "refusing to run pgbench-1gb: still there after the clean: 1 container(s)"; sentinel; no_samples_left
    [ ! -e "$FP/stub/home/mf-out/pgbench-1gb" ] && ! grep -q "== pgbench-10gb" "$FP/$CASE.out" &&
      ok "$CASE: nothing was measured and no further subject ran" || bad "$CASE: a guest run was started"; }
full refuse-apt-running-at-start 4 MF_STUB_PKG_PROC=unattended-upgr -- --sizes "1gb 10gb" --no-dump &&
  { has "refusing to run pgbench-1gb: an apt or dpkg process is running at the start: unattended-upgr"; sentinel; no_samples_left
    [ ! -e "$FP/stub/home/mf-out/pgbench-1gb" ] && ! grep -q "== pgbench-10gb" "$FP/$CASE.out" &&
      ok "$CASE: nothing was measured and no further subject ran" || bad "$CASE: a guest run was started"; }
full reject-guest-system-changed 3 "MF_STUB_SYS_CHANGE=the guest rebooted during the run (boot id changed)" -- --sizes 1gb --no-dump &&
  { has "REJECTED (the guest system changed during the run: the guest rebooted during the run (boot id changed))"; sentinel
    grep -qx 'guest system between start and end (sysguard.py; sys-start.json, sys-end.json): the guest rebooted during the run (boot id changed)' "$(last_rejected pgbench-1gb)/run-info.txt" &&
      ok "$CASE: the change is named in run-info.txt" || bad "$CASE: $(grep 'guest system' "$(last_rejected pgbench-1gb)/run-info.txt")"; }
full reject-guest-code-differs 3 MF_STUB_HASH_MISMATCH=1 -- --sizes 1gb --no-dump &&
  { has "REJECTED: the code in the VM differs from the host's"; nothing_measured; sentinel; }
full reject-edited-while-copying 3 "MF_STUB_EDIT_AT_COPY=$REPO/late.txt" -- --sizes 1gb --no-dump &&
  { has "REJECTED: 1 uncommitted change(s) in measurements/database-fork when the code was copied"; nothing_measured; sentinel; }

# listing calls: 1 at the start, then one sample about every 30 s during the run, then one at the end
full reject-running-at-sample 3 MF_STUB_GUEST_S=40 MF_STUB_RUNNING_AT=2 -- --sizes 1gb --no-dump &&
  { has "REJECTED (other machines ran during the run: mf-other)"; sentinel
    grep -qE '^[0-9:]+ mf-other; AC Power$' "$(last_rejected pgbench-1gb)/vm-samples.txt" && ok "$CASE: the sample during the run is in vm-samples.txt" || bad "$CASE: vm-samples.txt"; }
full reject-running-at-end 3 MF_STUB_RUNNING_AT=2 -- --sizes 1gb --no-dump &&
  { has "REJECTED (other machines ran during the run: mf-other)"; sentinel
    grep -qE '^[0-9:]+ mf-other; AC Power \(end\)$' "$(last_rejected pgbench-1gb)/vm-samples.txt" && ok "$CASE: the end sample is in vm-samples.txt" || bad "$CASE: vm-samples.txt"; }
full reject-listing-failed 3 MF_STUB_LIST_FAIL_AT=2 -- --sizes 1gb --no-dump &&
  { has "REJECTED (a machine listing failed during the run)"; sentinel; }
# pmset -g batt calls: 1 for the refusal, 2 for the power line at the start, then one with each machine sample
full reject-battery-at-sample 3 MF_STUB_GUEST_S=40 MF_STUB_BATTERY_FROM=4 -- --sizes 1gb --no-dump &&
  { has "REJECTED (the host drew from 'Battery Power' during the run)"; sentinel
    grep -qE '^[0-9:]+ none; Battery Power$' "$(last_rejected pgbench-1gb)/vm-samples.txt" && ok "$CASE: the power source is in each sample" || bad "$CASE: vm-samples.txt"; }
full reject-deadline-passed 3 MF_TEST_DEADLINE_S=1 MF_STUB_GUEST_S=40 -- --sizes 1gb --no-dump && { has "REJECTED (the deadline of 1 s passed)"; sentinel; }
# the benchmark is stopped before the guest system is recorded at the end: INT, then TERM, then KILL (README.md, Run)
bench_sigs() { grep -oE -- 'pkill -[A-Z]+ -f mf/bench' "$FP/stub/limactl-calls.txt" | awk '{print $2}' | sort -u | paste -sd ' ' -; }
full reject-deadline-bench-ignores-int 3 MF_TEST_DEADLINE_S=1 MF_STUB_GUEST_S=300 MF_STUB_BENCH=ignores-int MF_TEST_STOP_POLL_S=0 -- --sizes 1gb --no-dump &&
  { has "REJECTED (the deadline of 1 s passed)"; [ "$(bench_sigs)" = "-INT -TERM" ] && [ -s "$(last_rejected pgbench-1gb)/sys-end.json" ] &&
      ok "$CASE: a benchmark that ignores INT is ended by TERM, then the guest system is recorded" || bad "$CASE: signals sent: $(bench_sigs)"; }
full reject-deadline-bench-needs-kill 3 MF_TEST_DEADLINE_S=1 MF_STUB_GUEST_S=300 MF_STUB_BENCH=needs-kill MF_TEST_STOP_POLL_S=0 -- --sizes 1gb --no-dump &&
  { has "REJECTED (the deadline of 1 s passed)"; [ "$(bench_sigs)" = "-INT -KILL -TERM" ] && [ -s "$(last_rejected pgbench-1gb)/sys-end.json" ] &&
      ok "$CASE: a benchmark that survives TERM is ended by KILL, then the guest system is recorded" || bad "$CASE: signals sent: $(bench_sigs)"; }
full reject-deadline-bench-immortal 4 MF_TEST_DEADLINE_S=1 MF_STUB_GUEST_S=300 MF_STUB_BENCH=immortal MF_TEST_STOP_POLL_S=0 -- --sizes "1gb 10gb" --no-dump &&
  { has "REJECTED (the deadline of 1 s passed; a benchmark process still ran in the guest after INT, TERM and KILL, or that could not be read)"
    has "refusing to run pgbench-10gb: a benchmark is still running in mf-database-fork" "the next subject is refused while a benchmark runs"
    [ ! -e "$FP/stub/home/mf-out/pgbench-10gb" ] && [ ! -e "$(last_rejected pgbench-1gb)/sys-end.json" ] &&
      ok "$CASE: no end snapshot taken and the next subject not started" || bad "$CASE: an end snapshot or the next subject"; sentinel
    ! grep -qE '^stop ' "$FP/stub/limactl-calls.txt" && [ "$(tail -1 "$FP/stub/limactl-calls.txt")" = "shell mf-database-fork -- pgrep -f mf/bench\.py" ] &&
      ok "$CASE: the VM is left running under the benchmark, nothing done after the refusal" || bad "$CASE: after the refusal: $(tail -2 "$FP/stub/limactl-calls.txt" | tr '\n' ';')"
    no_samples_left; }
# the same benchmark in the only subject: the run exits as before a next subject, and the VM is not stopped
full reject-deadline-bench-immortal-only 4 MF_TEST_DEADLINE_S=1 MF_STUB_GUEST_S=300 MF_STUB_BENCH=immortal MF_TEST_STOP_POLL_S=0 -- --sizes 1gb --no-dump &&
  { has "a benchmark is still running in mf-database-fork after the last subject, or that could not be read; the VM is left running$"
    ! grep -qE '^stop |sudo rm' "$FP/stub/limactl-calls.txt" && ok "$CASE: the VM is left running" || bad "$CASE: $(grep -E '^stop |sudo rm' "$FP/stub/limactl-calls.txt" | tr '\n' ';')"; }
# the same benchmark in the last subject (the dump, after pgbench-1gb): no sudo (the dump's copy stays), no stop
full reject-deadline-bench-immortal-last 4 MF_TEST_DEADLINE_S=1 MF_STUB_GUEST_S=300 MF_STUB_BENCH=immortal MF_STUB_BENCH_IN=dump MF_TEST_STOP_POLL_S=0 -- --sizes 1gb --dump "$FP/a dump.dump" &&
  { has "a benchmark is still running in mf-database-fork after the last subject, or that could not be read; the VM is left running, with the copy of the dump in /var/tmp/mf-dump"
    [ -n "$(sed -n '/pkill -KILL -f mf\/bench/,$p' "$FP/stub/limactl-calls.txt")" ] &&
    ! sed -n '/pkill -KILL -f mf\/bench/,$p' "$FP/stub/limactl-calls.txt" | grep -qE '^stop |sudo' &&
      ok "$CASE: no sudo and no stop after the benchmark survived KILL" || bad "$CASE: after KILL: $(sed -n '/pkill -KILL -f mf\/bench/,$p' "$FP/stub/limactl-calls.txt" | grep -E '^stop |sudo' | tr '\n' ';')"
    no_samples_left; }
# subject 1's benchmark survives KILL but has exited by subject 2's check; subject 2 is then refused at its start:
# the run ends as a refusal (the dump's copy removed, the VM stopped), not as a benchmark still running
full refuse-after-bench-left-exited 4 MF_TEST_DEADLINE_S=1 MF_STUB_GUEST_S=300 MF_STUB_BENCH=outlives-kill MF_STUB_BENCH_IN=pgbench-1gb MF_STUB_PKG_PROC=apt MF_STUB_PKG_PROC_IN=dump MF_TEST_STOP_POLL_S=0 -- --sizes 1gb --dump "$FP/a dump.dump" &&
  { has "refusing to run dump: an apt or dpkg process is running at the start: apt"
    ! grep -q "a benchmark is still running in mf-database-fork after the last subject" "$FP/$CASE.out" && ok "$CASE: no stale report of a benchmark still running" || bad "$CASE: reported the benchmark that had exited"
    sed -n '/sysguard.py start ~\/mf-out\/dump/,$p' "$FP/stub/limactl-calls.txt" | grep -q 'sudo rm -rf /var/tmp/mf-dump' &&
      [ "$(tail -n 1 "$FP/stub/limactl-calls.txt" | cut -d' ' -f1)" = stop ] && ok "$CASE: the dump's copy is removed and the VM stopped" || bad "$CASE: after the refusal: $(sed -n '/sysguard.py start/,$p' "$FP/stub/limactl-calls.txt" | tail -n 3 | tr '\n' ';')"; }
full reject-copy-out-failed 3 MF_STUB_COPY=fail -- --sizes 1gb --no-dump && { has "REJECTED (the copy out of the VM failed (exit 1))"; sentinel; }
full reject-copy-out-partial 3 MF_STUB_COPY=partial -- --sizes 1gb --no-dump &&
  { has "REJECTED (the files that arrived differ from the guest's (6 written, 5 arrived, 1 differ))"; sentinel; }
full reject-no-clock-record 3 MF_STUB_NO_CLOCK=1 -- --sizes 1gb --no-dump && { has "REJECTED (the guest's clock-step record is missing)"; sentinel; }
full reject-sleep 3 MF_STUB_SLEEP=1 -- --sizes "1gb 10gb" --no-dump &&
  { has "REJECTED (the host slept during the run)"; sentinel
    ! grep -q "== pgbench-10gb" "$FP/$CASE.out" && ok "$CASE: no further subject runs after a sleep" || bad "$CASE: ran on after a sleep"; }
full reject-sleep-log-unreadable 3 MF_STUB_LOG_FAIL=1 -- --sizes 1gb --no-dump && { has "REJECTED (the sleep log could not be read)"; sentinel; }
# in a UTF-8 locale, as on a Mac, where grep misses a pattern after a byte that is not UTF-8 (p4.txt has two)
full reject-private-patterns-and-battery-id 3 MF_STUB_PLANT=1 LC_ALL=en_US.UTF-8 -- --sizes 1gb --no-dump && {
  Z=$(readlink /etc/localtime); Z=${Z##*/}
  case $Z in UTC|UCT|GMT*|Universal|Zulu) P5= ;; *) P5=", p5-city.txt: 5, p5-zone.txt: 5" ;; esac   # a UTC host has no zone name to plant
  has "REJECTED (the private-pattern scan found (p1-guest.txt: 1, p1.txt: 1, p2.txt: 2, p3.txt: 3, p4.txt: 4$P5); a result file contains the battery id)"
  ! has_text "$(id -un)" "$FP/$CASE.out" && ! has_text "$(scutil --get LocalHostName)" "$FP/$CASE.out" &&
    ok "$CASE: matches are named by file and pattern, not by their text" || bad "$CASE: a match's text is in the output"
  sentinel; }
full reject-guest-failed-and-sleep 3 MF_STUB_GUEST_RC=1 MF_STUB_SLEEP=1 -- --sizes 1gb --no-dump &&
  { has "REJECTED (guest exit status 1 (checks: 1 failures); the host slept during the run)" "every reason is kept"; sentinel; }

full accept-all-subjects 0 MF_STUB_STEPS=2 MF_STUB_OOM_KILLS=1 MF_STUB_NO_VM=1 "MF_STUB_DPKG_AUDIT_STDERR=a transport warning" -- --dump "$FP/a dump.dump" && {
  [ "$(grep -c '^accepted: ' "$FP/$CASE.out")" = 3 ] && ok "$CASE: pgbench-1gb, pgbench-10gb and dump accepted" || bad "$CASE: $(grep -E 'accepted|REJECTED' "$FP/$CASE.out" | tr '\n' ' ')"
  [ ! -e "$RES/pgbench-1gb/sentinel" ] && ok "$CASE: the accepted subject replaced the earlier one" || bad "$CASE: results/pgbench-1gb not replaced"
  for want in "pgbench-1gb pgbench:pgbench-1gb:68" "pgbench-10gb pgbench:pgbench-10gb:680" "dump dump:dump:/var/tmp/mf-dump/subject.dump"; do
    d=$RES/${want%% *}
    grep -qxF -- "${want#* }" "$d/argv.txt" && ! grep -q -- --quick "$d/argv.txt" && ok "$CASE: guest received ${want#* } without --quick" || bad "$CASE: argv of ${want%% *}: $(tr '\n' ' ' < "$d/argv.txt")"
  done
  I=$RES/pgbench-1gb/run-info.txt
  grep -q '^power source at start: AC Power; .*%' "$I" && ! grep -q 'id=' "$I" && ok "$CASE: power line recorded without the battery id" || bad "$CASE: power line: $(grep power "$I")"
  grep -qE '^[0-9:]+ none; AC Power \(end\)$' "$RES/pgbench-1gb/vm-samples.txt" && ok "$CASE: vm-samples.txt recorded" || bad "$CASE: vm-samples.txt"
  grep -q '^dump file: 16 bytes, sha256 ' "$RES/dump/run-info.txt" && ok "$CASE: dump size and hash recorded" || bad "$CASE: dump line"
  grep -qx 'guest clock steps recorded in the guest during the run (clock-steps.csv): 2' "$I" && ok "$CASE: guest clock steps counted" || bad "$CASE: $(grep 'clock steps' "$I")"
  grep -qx 'copy out of the VM: every file arrived with the hash the guest computed' "$I" && ok "$CASE: copy out checked" || bad "$CASE: $(grep 'copy out' "$I")"
  grep -q '^guest system between start and end (sysguard.py; sys-start.json, sys-end.json): unchanged ' "$I" && [ -s "$RES/pgbench-1gb/sys-start.json" ] && [ -s "$RES/pgbench-1gb/sys-end.json" ] &&
    ok "$CASE: the guest system checked unchanged, both snapshots in the results" || bad "$CASE: $(grep 'guest system' "$I")"
  grep -qx 'shell mf-database-fork -- sudo systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service' "$FP/stub/limactl-calls.txt" &&
    ok "$CASE: the automatic upgrades masked in the guest" || bad "$CASE: no mask call for the three units"
  ! kills_upgrade "$FP/stub/limactl-calls.txt" && grep -q 'wait-apt-quiet' "$FP/stub/limactl-calls.txt" &&
    ok "$CASE: no upgrade stopped or killed; the run waited for apt and dpkg to be quiet" || bad "$CASE: a service stopped or killed, or no wait for apt"
  grep -q 'sudo snap set system refresh.hold=forever' "$FP/stub/limactl-calls.txt" && ok "$CASE: snap refreshes held" || bad "$CASE: no snap refresh hold"
  [ "$(grep -c 'sysguard.py clean && python3 ~/mf/sysguard.py snap' "$FP/stub/limactl-calls.txt")" = 3 ] &&
    ok "$CASE: each subject's start cleaned before the guest system was recorded" || bad "$CASE: no clean before a start snapshot"
  grep -qx 'shell mf-database-fork -- sudo dpkg --configure -a' "$FP/stub/limactl-calls.txt" && ok "$CASE: an interrupted dpkg finished" || bad "$CASE: no dpkg --configure -a call"
  grep -qE '^start: [0-9-]+ [0-9:]+ [+-][0-9]{4}$' "$I" && grep -qE '^end: [0-9-]+ [0-9:]+ [+-][0-9]{4}$' "$I" && ok "$CASE: start and end carry their UTC offset" || bad "$CASE: $(grep -E '^(start|end):' "$I" | tr '\n' ' ')"
  [ "$(grep -c 'private-pattern scan of .*: no match$' "$FP/$CASE.out")" = 3 ] && ok "$CASE: each subject scanned for private patterns" || bad "$CASE: $(grep 'private-pattern' "$FP/$CASE.out" | tr '\n' ' ')"
  grep -qx 'kernel oom-kills in the guest during the run (raw.csv, oom_kills; each one is a note in checks.txt): 1' "$I" && ok "$CASE: the guest's count of oom-kills recorded" || bad "$CASE: $(grep 'oom-kills' "$I")"
  grep -qx 'shell mf-database-fork -- sudo timedatectl set-ntp false' "$FP/stub/limactl-calls.txt" && ok "$CASE: NTP turned off in the guest" || bad "$CASE: no set-ntp false call"
  grep -E '^create ' "$FP/stub/limactl-calls.txt" | grep -q -- ' --plain ' && ok "$CASE: a missing VM is made in plain mode" || bad "$CASE: create call: $(grep -E '^create ' "$FP/stub/limactl-calls.txt")"
  grep -qx "Lima plain mode (no guest agent to step the guest clock): true" "$I" && ok "$CASE: plain mode recorded" || bad "$CASE: $(grep -i 'plain' "$I")"
  results_consistent "$RES" && ok "$CASE: subjects accepted in one run pass the consistency check" || bad "$CASE: consistency check rejects one run's subjects"
  cp -R "$RES" "$FP/mixed" && sed -i '' 's/^commit: .*/commit: 0000000/' "$FP/mixed/dump/run-info.txt"
  ! results_consistent "$FP/mixed" >/dev/null && ok "consistency check: a subject accepted at another commit is caught" || bad "consistency check missed a commit mismatch"
  rm -rf "$FP/mixed"; cp -R "$RES" "$FP/mixed" && sed -i '' 's/^\(source hash[^:]*\): .*/\1: 0000/' "$FP/mixed/dump/run-info.txt"
  ! results_consistent "$FP/mixed" >/dev/null && ok "consistency check: a subject accepted with another source hash is caught" || bad "consistency check missed a source hash mismatch"
}
# a stop that fails at the end of a run that passed: said, and the run fails (exit 1)
full stop-fails-at-end 1 MF_STUB_STOP_FAILS=Running -- --sizes 1gb --no-dump &&
  has "^the VM mf-database-fork could not be stopped and may still run: stop it with limactl stop mf-database-fork$" "said, and exit 1"
# A signal to run.sh (HUP, INT, QUIT or TERM, sent to run.sh alone while a limactl call hangs; run.sh runs its trap once
# that call returns): before the run begins (during the create of a missing VM, the start, or the benchmark check of a
# VM found running) and once it has (the first change to the guest). The VM it created or started is stopped (exit 130);
# one found running is left running; no benchmark is touched before the run begins (it may be another run's); a stop
# that fails, the VM still listed as Running, is said and exits 1. run.sh runs with the signals' defaults restored, as
# in step 1, so a signal it does not trap ends it (exit 200+N).
sig_run() { # NAME SIG WANT_RC [VAR=value...]
  CASE=$1; local sig=$2 want=$3 pid='' w; shift 3
  rm -rf "$FP/stub"; mkdir -p "$FP/stub"
  env MF_STUB_DIR="$FP/stub" TMPDIR="$FP/tmp" PATH="$HERE/test-host/bin:$PATH" "$@" perl -e '$SIG{$_} = "DEFAULT" for qw(HUP INT QUIT TERM);
    my $pf = shift; my $p = fork() // die; if (!$p) { exec @ARGV; die }
    open(my $f, ">", $pf) or die; print $f "$p\n"; close $f;
    waitpid($p, 0); exit($? & 127 ? 200 + ($? & 127) : $? >> 8)' "$FP/stub/run.pid" /bin/bash "$REPO/run.sh" --sizes 1gb --no-dump > "$FP/$CASE.out" 2>&1 &
  w=$!
  for _ in $(seq 100); do [ -e "$FP/stub/hung" ] && [ -s "$FP/stub/run.pid" ] && { pid=$(cat "$FP/stub/run.pid"); break; }; sleep 0.1; done
  [ -n "$pid" ] && kill -"$sig" "$pid"
  touch "$FP/stub/release"
  wait "$w"; RC=$?
  git -C "$FP/repo" checkout -q -- . && git -C "$FP/repo" clean -fdq || bad "$CASE: could not reset the scratch repository"
  [ -n "$pid" ] && [ "$RC" = "$want" ] || { bad "$CASE: hung ${pid:-never}, exit $RC, expected $want: $(tail -2 "$FP/$CASE.out" | tr '\n' ' ')"; return 1; }
}
said() { grep -qxF -- "$1" "$FP/$CASE.out"; }
stopped_after() { # CALL: the VM stopped after the call starting with CALL
  awk -v c="$1" 's && $0 == "stop mf-database-fork" { f = 1 } index($0, c) == 1 { s = 1 } END { exit !f }' "$FP/stub/limactl-calls.txt"; }
said_early="interrupted before the run began"; said_late="interrupted: stopping the guest run"
stuck="the VM mf-database-fork could not be stopped and may still run: stop it with limactl stop mf-database-fork"
mask="shell mf-database-fork -- sudo systemctl mask"
for sig in HUP INT QUIT TERM; do
  sig_run "$sig-at-create" "$sig" 130 MF_STUB_NO_VM=1 'MF_STUB_HANG_ON=create *' &&
    { said "$said_early" && stopped_after "create " && ! grep -q pkill "$FP/stub/limactl-calls.txt" &&
      ok "$CASE: the VM created stopped again, no benchmark touched" || bad "$CASE: $(tail -2 "$FP/$CASE.out" | tr '\n' ' '); calls: $(tail -3 "$FP/stub/limactl-calls.txt" | tr '\n' ';')"; }
  sig_run "$sig-at-start" "$sig" 130 'MF_STUB_HANG_ON=start *' &&
    { said "$said_early" && stopped_after "start " && ! grep -q pkill "$FP/stub/limactl-calls.txt" &&
      ok "$CASE: the VM started stopped again, no benchmark touched" || bad "$CASE: $(tail -2 "$FP/$CASE.out" | tr '\n' ' '); calls: $(tail -3 "$FP/stub/limactl-calls.txt" | tr '\n' ';')"; }
  sig_run "$sig-found-running" "$sig" 130 MF_STUB_VM_RUNNING=1 'MF_STUB_HANG_ON=shell * pgrep *' &&
    { said "$said_early" && ! grep -qE '^(start|stop) |pkill' "$FP/stub/limactl-calls.txt" &&
      ok "$CASE: the VM found running left running, no benchmark touched" || bad "$CASE: $(tail -2 "$FP/$CASE.out" | tr '\n' ' '); calls: $(tail -3 "$FP/stub/limactl-calls.txt" | tr '\n' ';')"; }
  sig_run "$sig-in-run" "$sig" 130 "MF_STUB_HANG_ON=$mask *" &&
    { said "$said_late" && stopped_after "$mask" && grep -q 'pkill -INT -f mf/bench' "$FP/stub/limactl-calls.txt" &&
      ok "$CASE: the guest run and the VM stopped" || bad "$CASE: $(tail -2 "$FP/$CASE.out" | tr '\n' ' '); calls: $(tail -3 "$FP/stub/limactl-calls.txt" | tr '\n' ';')"; }
done
sig_run stop-fails-before-run INT 1 MF_STUB_STOP_FAILS=Running 'MF_STUB_HANG_ON=start *' &&
  { said "$said_early" && said "$stuck" && ok "$CASE: said, exit 1" || bad "$CASE: $(tail -2 "$FP/$CASE.out" | tr '\n' ' ')"; }
sig_run stop-fails-in-run HUP 1 MF_STUB_STOP_FAILS=Running "MF_STUB_HANG_ON=$mask *" &&
  { said "$said_late" && said "$stuck" && ok "$CASE: said, exit 1" || bad "$CASE: $(tail -2 "$FP/$CASE.out" | tr '\n' ' ')"; }
mkdir -p "$FP/none/pgbench-1gb"; results_consistent "$FP/none"
[ $? = 2 ] && ok "consistency check: a results/ with no accepted subject is not a pass" || bad "consistency check passed a results/ with no accepted subject"
rm -rf "$FP"
results_consistent "$HERE/results"; RC=$?
case $RC in
  0) ok "results/: every subject accepted at one commit with one source hash" ;;
  2) echo "skip results/: no accepted subject yet" ;;
  *) bad "results/ holds subjects accepted at different commits or source hashes (README.md, Run)" ;;
esac

# ---- 3
[ $NOVM = 1 ] && { echo "skip step 3 (--no-vm)"; exit $FAIL; }
# Step 3 boots the VM, so it first takes this slice's entry in the shared machine lock (test-host/vm-entry.sh;
# MF_VM_LOCK_DIR names its directory) and keeps it until the script ends, or, when the VM it started cannot be
# stopped, after (a fixed message says so). The VM is handed to the release before run.sh, which starts it, so however
# run.sh or this script ends, the VM is stopped (or found stopped or absent) before the entry is removed.
# shellcheck source=test-host/vm-entry.sh
. "$HERE/test-host/vm-entry.sh"
hold_vm_entry "test.sh $*" || { bad "step 3: no entry in the machine lock, so the VM is not started"; exit 1; }
vm_entry_stops mf-database-fork
T=$(mktemp -d "${TMPDIR:-/tmp}/mf-dbfork-test.XXXXXX")
printf 'not a real dump\n' > "$T/a dump with spaces.dump"
mkdir -p "$HERE/results-quick/pgbench-1gb"
SENT="$HERE/results-quick/pgbench-1gb/test-sentinel"
[ -e "$SENT" ] || echo "accepted before the test" > "$SENT"
BEFORE=$(cat "$SENT")
STAMP=$(date +%Y%m%d-%H%M%S)
MF_TEST_GUEST_FAIL=1 "$HERE/run.sh" --quick --sizes "1gb 10gb" --dump "$T/a dump with spaces.dump" --no-neon > "$T/run.out" 2>&1; RC=$?
[ $RC = 3 ] && ok "a failed guest run exits 3" || bad "failed guest run: exit $RC, expected 3 ($(tail -3 "$T/run.out"))"
[ "$(cat "$SENT" 2>/dev/null)" = "$BEFORE" ] && ok "accepted results-quick/pgbench-1gb left in place" || bad "accepted results changed"
for want in "pgbench:pgbench-1gb:68" "pgbench:pgbench-10gb:680" "dump:dump:/var/tmp/mf-dump/subject.dump"; do
  name=$(cut -d: -f2 <<<"$want")
  d=$(ls -d "$HERE"/rejected/*-"$name" 2>/dev/null | awk -v s="$HERE/rejected/$STAMP" '$0 >= s' | tail -1)
  [ -n "$d" ] && grep -qxF -- "$want" "$d/argv.txt" && grep -qxF -- "--quick" "$d/argv.txt" &&
    ok "guest received $want intact (rejected/$(basename "$d"))" || bad "guest arguments for $name: $(cat "$d/argv.txt" 2>/dev/null | tr '\n' ' ')"
done
rm -f "$SENT"; rmdir "$HERE/results-quick/pgbench-1gb" 2>/dev/null
rm -rf "$T"
# What each tool shows of a write before btrfs has processed it: an 8 KiB file written and fsynced, read by
# btrfs filesystem df (the allocation) and compsize (the walk) before any sync, then after one. A difference before
# the sync is the window alloc_reading's sync closes. Printed for the record; the probe fails only if it cannot run.
limactl start mf-database-fork >/dev/null 2>&1 || bad "sync probe: the VM did not start"
PROBE=$(limactl shell mf-database-fork -- python3 - 2>&1 <<'PY'
import os, sys
sys.path.insert(0, os.path.expanduser("~/mf"))
import bench, common as C
bench.mount_data_disk()
p = os.path.join(C.MNT, "mf-sync-probe")
C.fs_sync()
d0, f0 = C.btrfs_alloc()[0], C.compsize_bytes([C.MNT])
fd = os.open(p, os.O_WRONLY | os.O_CREAT | os.O_TRUNC)
os.write(fd, os.urandom(8192))
os.fsync(fd)
os.close(fd)
d1, f1 = C.btrfs_alloc()[0], C.compsize_bytes([C.MNT])
C.fs_sync()
d2, f2 = C.btrfs_alloc()[0], C.compsize_bytes([C.MNT])
os.remove(p)
C.fs_sync()
print(f"sync probe: before a sync, df {d1 - d0:+d} and compsize {f1 - f0:+d} bytes"
      f" ({'they disagree' if d1 - d0 != f1 - f0 else 'they agree'}); after it, df {d2 - d0:+d} and compsize {f2 - f0:+d}")
PY
)
echo "$PROBE" | grep -q '^sync probe: ' && ok "$(echo "$PROBE" | grep '^sync probe: ')" || bad "sync probe did not run: $(echo "$PROBE" | tail -2 | tr '\n' ' ')"
# The real start of a subject, which the stand-ins above and MF_TEST_GUEST_FAIL never reach: on a cleaned data
# disk, Bench, the golden copy (initdb and pgbench at scale 1) and the source made from it; then the disk is cleaned.
REAL=$(limactl shell mf-database-fork -- python3 - 2>&1 <<'PY'
import os, sys, tempfile, time
sys.path.insert(0, os.path.expanduser("~/mf"))
import bench, common as C
out = tempfile.mkdtemp()
bench.mount_data_disk()
bench.clean_data_disk(out)
t0 = time.monotonic()
b = bench.Bench(out, "mf-path-check", "pgbench", "1", bench.QUICK)
try:
    b.kill_all()
    b.build_golden()
    b.prep()
    print(f"real start: golden copy built and source made on a cleaned data disk in {time.monotonic() - t0:.1f} s")
finally:
    b.kill_all()
    bench.clean_data_disk(out)
PY
)
echo "$REAL" | grep -q '^real start: ' && ok "$(echo "$REAL" | grep '^real start: ')" || bad "real start of a subject on a cleaned data disk: $(echo "$REAL" | tail -2 | tr '\n' ' ')"
# No background maintenance in a cluster made from the golden copy (README.md, Background maintenance): a dump fork of
# a source made from it, whose restored tables are past autovacuum's thresholds, gets no autovacuum or autoanalyze run
# in 15 s with autovacuum's wake-up shortened to 1 s (from 60 s, only to keep the test short), and a reading after
# them is accepted at its first try. The guest code folder under ~ is the argument (the one run.sh copied: mf).
MAINT=$(limactl shell mf-database-fork -- python3 - mf 2>&1 <<'PY'
import os, sys, tempfile, time
sys.path.insert(0, os.path.expanduser("~/" + sys.argv[1]))
import bench, common as C
out = tempfile.mkdtemp()
bench.mount_data_disk()
bench.clean_data_disk(out)
b = bench.Bench(out, "mf-maintenance-check", "pgbench", "1", bench.QUICK)
moved = []
log = C.log
C.log = lambda m: (moved.append(m) if m.startswith("disk reading") and " counted " not in m else None, log(m))
try:
    b.kill_all()
    b.build_golden()
    b.prep()
    b.src.q("postgres", "ALTER SYSTEM SET autovacuum_naptime = 1")
    b.src.q("postgres", "SELECT pg_reload_conf()")
    f, el, err = b.fork("dump", b.srcT, "f_maintenance")
    assert err is None and el is not None, "the dump fork did not answer"
    time.sleep(15)
    runs = b.src.q("f_maintenance", "SELECT sum(autovacuum_count + autoanalyze_count) FROM pg_stat_user_tables")
    setting = b.src.q("postgres", "SHOW autovacuum")
    b.reading("dump", "idle_ckpt", 1, "after the fork")
    print(f"maintenance check: autovacuum {setting}; {runs} autovacuum and autoanalyze runs in a restored fork in 15 s; "
          f"{len(moved)} reading tries moved or waited")
finally:
    b.kill_all()
    bench.clean_data_disk(out)
PY
)
echo "$MAINT" | grep -qx 'maintenance check: autovacuum off; 0 autovacuum and autoanalyze runs in a restored fork in 15 s; 0 reading tries moved or waited' &&
  ok "$(echo "$MAINT" | grep '^maintenance check: ')" || bad "background maintenance in a dump fork: $(echo "$MAINT" | tail -2 | tr '\n' ' ')"
# A removed WAL segment held open is counted as WAL (README.md, Allocation). First the count on files whose sharing is
# known (reflink copies), and its refusal of an fd that is not a removed file. Then a helper process holds the
# source's current segment open through two fds, checkpoints with wal_recycle off remove it, and a reading taken while
# it is held must equal the reading after the helper closes it (data and unaccounted to the byte, metadata within the
# sum of the two readings' bounds), with a snap fork sharing part of the segment's extents, with none, with the
# segment written by pgbench first (many extents, so a bound that grows with them), and with a snap fork made after
# such a segment was complete (it shares all of its extents: nothing counted, yet the segment is recorded with a
# bound from its extents). Mutants of the count must each break the figure they change, by the amount expected:
# counting every extent the files reference (the snap case: data and unaccounted low alike), counting an extent once
# per fd (both cases: low by the held bytes), not counting (both cases: high by the held bytes), and resolving
# references at the extent's first byte only (no IGNORE_OFFSET; the self-test, where one copy's first page was
# rewritten: a count above 0 where 0 is right). A mutant whose reading or count fails is not caught. And the reading
# of 18b566b, the code before this count, stops the run.
OLD=$(mktemp -d "${TMPDIR:-/tmp}/mf-dbfork-18b566b.XXXXXX")
git -C "$HERE" show 18b566b:./guest/common.py > "$OLD/common.py" &&
  limactl copy "$OLD/common.py" mf-database-fork:/tmp/mf-common-18b566b.py || bad "the guest code of 18b566b did not reach the VM"
rm -rf "$OLD"
HELDW=$(limactl shell mf-database-fork -- python3 - mf 2>&1 <<'PY'
import importlib.util, os, subprocess, sys, tempfile, time
sys.path.insert(0, os.path.expanduser("~/" + sys.argv[1]))
import bench, common as C
out = tempfile.mkdtemp()
bench.mount_data_disk()
bench.clean_data_disk(out)
b = bench.Bench(out, "mf-held-wal-check", "pgbench", "1", bench.QUICK)
HOLD = "import sys, time; f, g = open(sys.argv[1], 'rb'), open(sys.argv[1], 'rb'); print('open', flush=True); time.sleep(3600)"
bad, helpers = [], []
def say(m):
    print(f"held wal: {m}", flush=True)
def want(ok, what):
    say(("ok   " if ok else "FAIL ") + what)
    if not ok:
        bad.append(what)
def hold(path):
    h = subprocess.Popen(["python3", "-c", HOLD, path], stdout=subprocess.PIPE, text=True)
    h.stdout.readline()
    helpers.append(h)
    return h
def fds_of(h, removed=True):
    d = f"/proc/{h.pid}/fd"
    return sorted(os.path.join(d, n) for n in os.listdir(d)
                  if os.readlink(os.path.join(d, n)).startswith(C.MNT + "/")
                  and os.readlink(os.path.join(d, n)).endswith(" (deleted)") == removed)
def close(h):
    h.kill()
    h.wait()
    helpers.remove(h)
MUTANTS = {"counted every extent the files reference": ("if r <= held:", "if True:"),
           "counted an extent once per fd": ("if bytenr in seen:", "if False:"),
           "references resolved at the extent's first byte only": ("IGNORE_OFFSET = 1", "IGNORE_OFFSET = 0")}
def mutant(name):
    a, z = MUTANTS[name]
    src = open(C.HELDWAL).read()
    assert src.count(a) == 1, f"mutant {name}: its line is not in heldwal.py once"
    p = os.path.join(out, "heldwal-" + name.replace(" ", "-").replace("'", "") + ".py")
    open(p, "w").write(src.replace(a, z))
    return p
def with_mutant(name, f):
    """f() with heldwal.py replaced by the named mutant, or the count left out ("not counted")."""
    real, count = C.HELDWAL, C.held_wal_bytes
    if name == "not counted":
        C.held_wal_bytes = lambda p: (0, 0, 0, 0)
    else:
        C.HELDWAL = mutant(name)
    try:
        return f()
    finally:
        C.HELDWAL, C.held_wal_bytes = real, count
def count(fds):
    """The bytes the count gives for these fds, or the text of its failure."""
    try:
        return C.held_wal_bytes(fds)[0]
    except C.HeldFailed as e:
        return f"failed: {e}"
def selftest():
    """A 16 MiB file held open after its removal: 0 counted while a reflink copy shares its extents, still 0 once the
    copy's first page is rewritten (the copy references the rest of the first extent, from an offset past its start),
    all of it once the copy is removed too, and that is what the close frees. An fd of a file with a name left, or with
    a second link, is refused."""
    d = os.path.join(C.MNT, "mf-heldwal-selftest")
    C.sudo("mkdir", "-p", d)
    C.sudo("chmod", "777", d)
    with open(f"{d}/a", "wb") as f:
        f.write(os.urandom(16 << 20))
        f.flush()
        os.fsync(f.fileno())
    subprocess.run(["cp", "--reflink=always", f"{d}/a", f"{d}/b"], check=True)
    h = hold(f"{d}/a")
    want(count(fds_of(h, removed=False)) == "failed: counting them failed (a given fd no longer names a removed file)",
         "self-test: an fd of a file that still has its name is refused")
    os.remove(f"{d}/a")
    C.fs_sync()
    n1 = count(fds_of(h))
    with open(f"{d}/b", "r+b") as f:
        f.write(os.urandom(4096))
        f.flush()
        os.fsync(f.fileno())
    C.fs_sync()
    n2 = count(fds_of(h))
    m2 = with_mutant("references resolved at the extent's first byte only", lambda: count(fds_of(h)))
    os.remove(f"{d}/b")
    C.fs_sync()
    n3 = count(fds_of(h))
    a0 = C.btrfs_alloc()[0]
    close(h)
    time.sleep(1)
    C.fs_sync()
    a1 = C.btrfs_alloc()[0]
    want(n1 == 0 and n2 == 0 and n3 == 16 << 20 and a0 - a1 == n3,
         f"self-test: with a reflink copy {n1}, its first page rewritten {n2}, copy removed {n3}, freed on close "
         f"{a0 - a1} bytes")
    want(isinstance(m2, int) and m2 > 0, f"self-test: mutant 'references resolved at the extent's first byte only' is caught: {m2} with the "
                  "copy's first page rewritten")
    with open(f"{d}/c", "wb") as f:
        f.write(os.urandom(1 << 20))
    os.link(f"{d}/c", f"{d}/c2")
    h = hold(f"{d}/c")
    os.remove(f"{d}/c")
    C.fs_sync()
    n4 = count(fds_of(h))
    close(h)
    want(n4 == "failed: counting them failed (a given fd no longer names a removed file)",
         f"self-test: an fd of a removed name whose file has another link is refused ({n4})")
    C.sudo("rm", "-rf", d)
def remove_old_segments():
    """Segment switches and checkpoints with wal_recycle off: the checkpoints remove the old segments, the held one too."""
    b.src.q("postgres", "ALTER SYSTEM SET wal_recycle = off")
    b.src.q("postgres", "SELECT pg_reload_conf()")
    for _ in range(3):
        for _ in range(4):
            b.src.q("postgres", "INSERT INTO mf_held VALUES (1)")
            b.src.q("postgres", "SELECT pg_switch_wal()")
        b.src.checkpoint()
    b.src.q("postgres", "ALTER SYSTEM RESET wal_recycle")
    b.src.q("postgres", "SELECT pg_reload_conf()")
def reading():
    """(data, unaccounted, metadata, held bytes counted, the held segments' extents, the metadata bound, the held
    segments) of a reading; the text of its Stop when no try was accepted."""
    try:
        r = C.alloc_reading(b.servers(), b.datadirs(), b.src_dir)
    except C.Stop as e:
        return f"stopped: {e}"
    return (r["data"], r["unacc"], r["meta"], r["held_wal"], r["held_extents"], r["held_meta_bound"],
            r["held_segments"])
def old_reading():
    """A reading by the code of 18b566b, its wait cut to 2 s: what it does with the removed segment held."""
    spec = importlib.util.spec_from_file_location("common_18b566b", "/tmp/mf-common-18b566b.py")
    old = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(old)
    old.HELD_LIMIT_S = 2
    try:
        old.alloc_reading(b.servers(), b.datadirs(), b.src_dir)
        return "accepted"
    except old.Stop as e:
        return f"stopped: {e}"
def case(label, shared, load=False):
    """Hold the source's current segment, remove it, read while held (real count, then each mutant), close, read.
    shared: None, "part" (a snap fork made while the segment is written: it shares what was written before it) or
    "all" (a snap fork made after the segment is complete: it shares all of it). With load, the segment is first
    written by pgbench, a commit and its fsync at a time, so that it is many extents (the case the metadata bound
    grows with); the mutants and the old code are left to the other cases."""
    seg = b.src.q("postgres", "SELECT pg_walfile_name(pg_current_wal_lsn())")
    h = hold(os.path.join(b.src_dir, "pg_wal", seg))
    snap = None
    if shared == "part":
        snap, el, err = b.fork("snap", b.srcT, "f_held_snap")
        want(err is None, f"{label}: the snap fork answered")
    if load:
        tps, _ = C.pgbench(b.srcT, ["-n", "-c", "4", "-j", "4", "-T", "5"], os.path.join(out, "pgbench-held.txt"))
        want(tps is not None, f"{label}: pgbench wrote the held segment")
    if shared == "all":
        b.src.q("postgres", "SELECT pg_switch_wal()")
        snap, el, err = b.fork("snap", b.srcT, "f_held_snap")
        want(err is None, f"{label}: the snap fork answered")
    remove_old_segments()
    n = len(fds_of(h))
    want(n == 2, f"{label}: the checkpoints removed the held segment ({n} fds of it held)")
    x = reading()
    figs = {} if load else {name: with_mutant(name, reading) for name in list(MUTANTS) + ["not counted"]}
    if not shared and not load:
        o = old_reading()
        want(o.startswith("stopped: ") and "waited 2 s" in o and f"{seg} held by python3" in o,
             f"{label}: the reading of 18b566b stops the run on the held segment ({o[:60]})")
    close(h)
    y = reading()
    if isinstance(x, str) or isinstance(y, str):
        want(False, f"{label}: a reading was not accepted: {x if isinstance(x, str) else y}")
    else:
        bound = x[5] + y[5]     # a metadata figure is a difference of two readings
        want((x[3] == 0 if shared == "all" else x[3] > 0) and x[6] == 1 and x[:2] == y[:2] and abs(x[2] - y[2]) <= bound,
             f"{label}: {x[6]} segment held, {x[4]} extents, {x[3]} bytes counted as WAL; the reading equals the one "
             f"after the close, metadata within the sum of their bounds: data {x[0] - y[0]:+d}, unaccounted "
             f"{x[1] - y[1]:+d}, metadata {x[2] - y[2]:+d} (bound {bound})")
        if load:
            want(x[4] >= 100, f"{label}: the segment written under load is many extents ({x[4]})")
        for name, f in figs.items():
            if isinstance(f, str):
                caught = False
            elif name == "not counted":
                caught = f[0] - y[0] == f[1] - y[1] == x[3] > 0
            elif name == "counted an extent once per fd":
                caught = f[0] - y[0] == f[1] - y[1] == -x[3] < 0
            else:
                caught = f[0] - y[0] == f[1] - y[1] < 0
            fig = f[:60] if isinstance(f, str) else f"data {f[0] - y[0]:+d}, unaccounted {f[1] - y[1]:+d}"
            if name == "counted every extent the files reference" and not shared:
                say(f"{label}: mutant '{name}', not gated here (no other file references the segment's extents): {fig}")
            elif name == "references resolved at the extent's first byte only":
                say(f"{label}: mutant '{name}', not gated here (it depends on which bytes each side rewrote): {fig}")
            else:
                want(caught, f"{label}: mutant '{name}' is caught: {fig}")
    if snap is not None:
        b.drop(snap)
try:
    b.kill_all()
    selftest()          # on the cleaned disk, before any server runs: nothing else changes the allocation
    b.build_golden()
    b.prep()
    b.close_driver()
    b.src.q("postgres", "CREATE TABLE mf_held (x int)")
    case("snap fork sharing part of the extents", "part")
    case("no fork", None)
    case("written under load, no fork", None, load=True)
    case("written under load, a snap fork sharing all of it", "all", load=True)
except Exception as e:
    bad.append(f"raised {type(e).__name__}: {e}")
    say(f"FAIL raised {type(e).__name__}: {e}")
finally:
    for h in list(helpers):
        close(h)
    b.kill_all()
    bench.clean_data_disk(out)
say("passed" if not bad else f"{len(bad)} failed")
PY
)
echo "$HELDW" | grep -E '^held wal: '
echo "$HELDW" | grep -qx 'held wal: passed' && ok "a removed WAL segment held open is counted as WAL" ||
  bad "removed WAL segment held open: $(echo "$HELDW" | grep -v '^held wal: ok' | tail -3 | tr '\n' ' ')"
release_vm_entry || bad "step 3: the VM did not stop, so this slice's entry in the machine lock is kept"
exit $FAIL
