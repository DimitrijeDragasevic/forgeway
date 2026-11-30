#!/usr/bin/env bash
# Runs run.sh's host side without a VM (RR_TEST_* variables, see run.sh) to
# prove its rejections, each against a control that differs only in the
# condition:
#   exit 3 when pmset shows a host sleep inside the run, and the output is
#          then kept out of the results directory (control: no sleep -> exit 0);
#   exit 4 when the bench outlives the time limit, with the bench's processes
#          gone and the output kept out of the results directory (control: the
#          same bench inside a longer limit -> exit 0);
#   exit 3, not 4, when the limit is passed and the host also slept;
#   exit 2 when a test variable is set without RR_TEST_VM, before any VM is
#          touched (control: the arms above, which set RR_TEST_VM);
#   exit 2 for a full run with uncommitted changes in this directory or in
#          ../lib/guest-quiet.py, with no bench run (control: the full runs
#          above, from a committed tree, whose host.txt names the commit and
#          the hashes; a quick run with the same change is not refused);
#   exit 11 when the guest's automatic package units cannot be masked, with no
#          bench run (control: every other arm, whose units are masked first);
#   exit 12 when the guest's packages change under the bench, a full or a
#          quick run, with the output kept out of the results directory
#          (control: the guest's state taken before the bench and compared
#          after it, unchanged -> exit 0);
#   exit 13 when the output names the local user, the host, a home path, the
#          host's time zone or a part of it after the region (a three-part
#          zone's middle part too), or the battery's id, in a file, a file's
#          name (an archive member's first component, a name with a newline),
#          a link's target, a gzip file's decompressed bytes or a gzip file
#          inside a tar.gz or the second of two concatenated tars, also after
#          a byte that is not UTF-8, each file listed under its pattern's
#          number; and when a check cannot run: the time zone, the user name
#          or the host name cannot be read, grep fails, a gzip file (at the
#          top or inside a tar.gz) is truncated or has bytes after its end, a
#          *.gz file is not gzip, or a tar does not unpack (control: the same
#          output's near misses, the city inside longer words and the
#          battery's name with its id removed, are listed under no pattern,
#          an empty *.gz is not unread, and every arm above exits without 13). The time zone, user name, host name and
#          the failing grep are stand-ins', never the machine's.
# Each arm's guest is a stand-in (../lib/guest-quiet-standins) in its own
# directory, its units not yet masked. run.sh runs from a committed copy of this
# directory and ../lib in a scratch repository, so the clean-tree check of a
# full run sees only what an arm changes.
# The fake sleep entry is written by the fake bench itself, so it falls inside
# the run however long the host takes. macOS only, like run.sh. About four minutes.
set -uo pipefail
if [ -z "${EXITS_AWAKE:-}" ] && command -v caffeinate >/dev/null; then
  EXITS_AWAKE=1 exec caffeinate -i "$0" "$@"
fi
here=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# The launch uses Linux setsid, which macOS lacks; a stand-in that does the
# same: a new session, so the bench leads its own process group.
mkdir "$tmp/bin"
printf '#!/bin/sh\nexec perl -MPOSIX -e '"'"'POSIX::setsid() or die "setsid: $!"; exec @ARGV or die "exec: $!"'"'"' "$@"\n' > "$tmp/bin/setsid"
chmod +x "$tmp/bin/setsid"
# The host's time zone as run.sh reads it from /etc/localtime: EXITS_ZONE's (Asia/Tokyo by default), never the
# machine's, or unreadable under EXITS_ZONE_UNREADABLE.
cat > "$tmp/bin/readlink" <<'EOF'
#!/bin/sh
if [ "$*" = /etc/localtime ]; then
  [ -z "${EXITS_ZONE_UNREADABLE:-}" ] || exit 1
  echo "/var/db/timezone/zoneinfo/${EXITS_ZONE:-Asia/Tokyo}"; exit 0
fi
exec /usr/bin/readlink "$@"
EOF
# The scan's other inputs, each failing on demand: the user name (EXITS_ID_UNREADABLE), the host name
# (EXITS_HOST_UNREADABLE), and the search for pattern 3 (EXITS_GREP_FAILS: grep exits 2, as on an unreadable file).
cat > "$tmp/bin/id" <<'EOF'
#!/bin/sh
[ -z "${EXITS_ID_UNREADABLE:-}" ] || [ "$*" != -un ] || exit 1
exec /usr/bin/id "$@"
EOF
cat > "$tmp/bin/scutil" <<'EOF'
#!/bin/sh
[ -z "${EXITS_HOST_UNREADABLE:-}" ] || [ "$*" != "--get LocalHostName" ] || exit 1
exec /usr/sbin/scutil "$@"
EOF
cat > "$tmp/bin/grep" <<'EOF'
#!/bin/sh
if [ -n "${EXITS_GREP_FAILS:-}" ] && [ "$1" = -rl ]; then
  case " $* " in *" /Users/ "*) echo "grep: stand-in failure" >&2; exit 2 ;; esac
fi
exec /usr/bin/grep "$@"
EOF
chmod +x "$tmp/bin/readlink" "$tmp/bin/id" "$tmp/bin/scutil" "$tmp/bin/grep"
STANDINS="$here/../lib/guest-quiet-standins"
export PATH="$STANDINS:$tmp/bin:$PATH" RR_AWAKE=1
failed=0
repo="$tmp/repo"; mkdir -p "$repo"
cp -R "$here" "$repo/record-replay"; cp -R "$here/../lib" "$repo/lib"
rm -rf "$repo/record-replay/results-quick" "$repo/record-replay/results.incoming" "$repo/record-replay/results-quick.incoming"
git -C "$repo" init -q && git -C "$repo" add -A && git -C "$repo" -c user.name=t -c user.email=t@t commit -qm x || exit 1
rr="$repo/record-replay"
# guest NAME: makes the arm's stand-in guest and points the guest-quiet steps at it
guest() {
  export MF_GUEST_QUIET_ROOT="$tmp/guest-$1"
  python3 -I "$STANDINS/standin.py" make-guest
}

# No pipeline in the slice's shell ends in a reader that stops early (pipefail would turn a match into 141).
if python3 -I "$here/test/pipe_guard.py" > "$tmp/pipe-guard.out" 2>&1; then echo "ok   $(tail -1 "$tmp/pipe-guard.out")"; else echo "FAIL pipe_guard"; cat "$tmp/pipe-guard.out"; failed=1; fi

expect() { # name, wanted exit, got exit, extra condition (0 = holds)
  if [ "$3" = "$2" ] && [ "$4" = 0 ]; then echo "ok   $1 (exit $3)"; else echo "FAIL $1: exit $3, wanted $2, condition $4"; failed=1; fi
}
# A bench command that appends a pmset-style Sleep entry dated now to $1.
sleep_entry() {
  echo "printf \"%s +0100 Sleep               \\tEntering Sleep state due to test\\n\" \"\$(date \"+%Y-%m-%d %H:%M:%S\")\" >> $1"
}
# True when no process of the bench's process group is left (allowing it 5 s to exit).
group_gone() {
  local pg; pg=$(cat "$1/rr/bench.pid" 2>/dev/null) || return 1
  [ -n "$pg" ] || return 1
  for _ in 1 2 3 4 5 6 7 8 9 10; do kill -0 -- "-$pg" 2>/dev/null || return 0; sleep 0.5; done
  return 1
}

# exit 3, and the control without the sleep entry
for arm in sleep none; do
  vm="$tmp/vm-$arm"; mkdir "$vm"; : > "$tmp/pmset-$arm"; guest "$arm"
  if [ "$arm" = sleep ]; then bench="$(sleep_entry "$tmp/pmset-$arm"); sleep 2; echo fake bench"
  else bench="sleep 2; echo fake bench"; fi
  RR_TEST_VM="$vm" RR_TEST_BENCH="$bench" RR_TEST_PMSET_LOG="$tmp/pmset-$arm" \
    "$rr/run.sh" --quick > "$tmp/out-$arm" 2>&1
  s=$?
  if [ "$arm" = sleep ]; then
    [ ! -e "$vm/results-quick" ] && grep -q "Entering Sleep state due to test" "$vm/results-quick.incoming/host.txt"
    expect "host sleep during the run rejected, output only in staging" 3 "$s" $?
  else
    grep -q "fake bench" "$vm/results-quick/console.log" && [ ! -e "$vm/results-quick.incoming" ]
    expect "control: no sleep, output accepted" 0 "$s" $?
  fi
done

# exit 4, its control with a limit the bench fits in, and exit 3 when a sleep
# accompanies the passed limit
for arm in over within over-slept; do
  vm="$tmp/vm-$arm"; mkdir "$vm"; : > "$tmp/pmset-$arm"; guest "$arm"
  bench="sleep 20"; limit=3
  [ "$arm" = within ] && limit=3600
  [ "$arm" = over-slept ] && bench="$(sleep_entry "$tmp/pmset-$arm"); sleep 20"
  RR_TEST_VM="$vm" RR_TEST_BENCH="$bench" RR_TEST_LIMIT_S=$limit RR_TEST_PMSET_LOG="$tmp/pmset-$arm" \
    "$rr/run.sh" --quick > "$tmp/out-$arm" 2>&1
  s=$?
  case $arm in
    over)
      [ ! -e "$vm/results-quick" ] && [ -e "$vm/results-quick.incoming/host.txt" ] &&
        grep -q "did not finish within 3s" "$tmp/out-$arm" && group_gone "$vm"
      expect "bench past the time limit stopped, its processes gone, output only in staging" 4 "$s" $? ;;
    within)
      grep -q . "$vm/results-quick/exit-status"
      expect "control: bench within the limit accepted" 0 "$s" $? ;;
    over-slept)
      [ ! -e "$vm/results-quick" ] && grep -q "the host slept" "$tmp/out-$arm" && group_gone "$vm"
      expect "limit passed during a host sleep reported as the sleep" 3 "$s" $? ;;
  esac
done

# control: the units masked first, the guest's state taken before the bench and compared after it; one event log
# holds the guest's calls and the bench's line, in order
guest order; events="$tmp/events-order"; vm="$tmp/vm-order"; mkdir "$vm"
GQ_STANDIN_EVENTS="$events" RR_TEST_VM="$vm" RR_TEST_BENCH="echo bench >> $events; echo fake bench" RR_TEST_PMSET_LOG=/dev/null \
  "$rr/run.sh" > "$tmp/out-order" 2>&1
s=$?
mask=$(grep -n -x "systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service" "$events" | cut -d: -f1)
bench_at=$(grep -n -x bench "$events" | cut -d: -f1)
[ -n "$mask" ] && [ -n "$bench_at" ] && [ "$mask" -lt "$bench_at" ] && [ "$(wc -l < "$events")" -gt "$bench_at" ] &&
  grep -q "^guest package state from the measurement.s start to its end (.*): unchanged$" "$vm/results/host.txt" &&
  grep -qx "source commit: $(git -C "$repo" rev-parse HEAD)" "$vm/results/host.txt" &&
  grep -q "^uncommitted changes under measurements/record-replay and in .*guest-quiet.py at start: 0$" "$vm/results/host.txt" &&
  grep -q "^source hash (.*): [0-9a-f]\{64\}$" "$vm/results/host.txt" &&
  grep -qx "guest-quiet helper .* (not in the source hash): SHA-256 $(shasum -a 256 "$repo/lib/guest-quiet.sh" | cut -c1-64), SHA-256 $(shasum -a 256 "$repo/lib/guest-quiet.py" | cut -c1-64)" "$vm/results/host.txt"
expect "control: units masked before the bench, the guest's state compared after it, unchanged" 0 "$s" $?
# exit 11: the units cannot be masked; nothing runs
guest unmaskable; vm="$tmp/vm-unmaskable"; mkdir "$vm"
GQ_STANDIN_MASK_FAILS=1 RR_TEST_VM="$vm" RR_TEST_BENCH="touch $vm/bench-ran" RR_TEST_PMSET_LOG=/dev/null \
  "$rr/run.sh" --quick > "$tmp/out-unmaskable" 2>&1
s=$?
[ ! -e "$vm/bench-ran" ] && [ ! -e "$vm/results-quick" ] && grep -qx "not_masked apt-daily.timer" "$tmp/out-unmaskable"
expect "guest whose package units cannot be masked runs no bench" 11 "$s" $?
# exit 12: the guest's packages change under a full run, and an unattended upgrade under a quick one
for arm in dpkg unattended; do
  guest "changed-$arm"; vm="$tmp/vm-changed-$arm"; mkdir "$vm"; q=; [ $arm = unattended ] && q=--quick
  RR_TEST_VM="$vm" RR_TEST_BENCH="python3 -I $STANDINS/standin.py change $arm; echo fake bench" RR_TEST_PMSET_LOG=/dev/null \
    "$rr/run.sh" $q > "$tmp/out-changed-$arm" 2>&1
  s=$?
  d=results; [ $arm = unattended ] && d=results-quick
  [ ! -e "$vm/$d" ] && grep -q "changed or not read: " "$vm/$d.incoming/host.txt" && grep -q "package state changed during the bench" "$tmp/out-changed-$arm"
  expect "guest packages changed under the bench ($arm${q:+, quick}) rejected, output only in staging" 12 "$s" $?
done
# exit 2: a full run with an uncommitted change in this directory, or in the guest-quiet helper, runs no bench; the
# same change does not stop a quick run
for arm in slice helper quick; do
  f="$rr/vm/bench.py"; [ $arm = helper ] && f="$repo/lib/guest-quiet.py"
  cp "$f" "$tmp/keep"; echo "# changed" >> "$f"
  guest "dirty-$arm"; vm="$tmp/vm-dirty-$arm"; mkdir "$vm"; q=; [ $arm = quick ] && q=--quick
  RR_TEST_VM="$vm" RR_TEST_BENCH="touch $vm/bench-ran; echo fake bench" RR_TEST_PMSET_LOG=/dev/null \
    "$rr/run.sh" $q > "$tmp/out-dirty-$arm" 2>&1
  s=$?
  cp "$tmp/keep" "$f"
  case $arm in
    slice) [ ! -e "$vm/bench-ran" ] && grep -q "needs a clean tree" "$tmp/out-dirty-$arm" && grep -q " M vm/bench.py" "$tmp/out-dirty-$arm"
      expect "full run with an uncommitted change in the slice refused, no bench" 2 "$s" $? ;;
    helper) [ ! -e "$vm/bench-ran" ] && grep -q "needs a clean tree" "$tmp/out-dirty-$arm" && grep -q " M ../lib/guest-quiet.py" "$tmp/out-dirty-$arm"
      expect "full run with an uncommitted change in lib/guest-quiet.py refused, no bench" 2 "$s" $? ;;
    quick) [ -e "$vm/bench-ran" ] && grep -q "at start: 1$" "$vm/results-quick/host.txt"
      expect "control: a quick run with the same change runs, and records it" 0 "$s" $? ;;
  esac
done

# exit 13: output that names the host, its user or its place. The bench copies one file per case into the output;
# listed N OUT gives the files run.sh listed under pattern N, sorted, on one line.
listed() {
  awk -v n="$1" '/^the output contains pattern / { on = ($5 == n); next } /^  / && on { sub(/^  /, ""); print; next } { on = 0 }' "$2" |
    sort | tr '\n' ' '
}
user=$(id -un); host=$(scutil --get LocalHostName)
mkdir "$tmp/leaks"
printf '/x/%s/y\n' "$(tr '[:lower:]' '[:upper:]' <<<"$user")" > "$tmp/leaks/u.txt"
printf 'caf\351 %s\n' "$user" > "$tmp/leaks/utf8.txt"          # after a byte that is not UTF-8, in a UTF-8 locale
printf '%s.local\n' "$(tr '[:upper:]' '[:lower:]' <<<"$host")" > "$tmp/leaks/h.txt"
echo "see /Users/x/y" > "$tmp/leaks/users.txt"
echo "see /home/x/y" > "$tmp/leaks/home.txt"
echo "tz asia/tokyo" > "$tmp/leaks/zone.txt"
echo "in tokyo." > "$tmp/leaks/city.txt"
echo "Tokyo, then nothing" > "$tmp/leaks/start.txt"                # the city first on its line
echo '{"place":"Tokyo"}' > "$tmp/leaks/quoted.txt"
echo " -InternalBattery-0 (id=4242)" > "$tmp/leaks/batt.txt"
# not leaks: the city inside longer words, the battery's name with its id removed, a zone as a UTC offset
echo "Tokyoites x Tokyo2 Tokyos -InternalBattery-0 (id removed) at +0900 UTC" > "$tmp/leaks/near.txt"
printf 'owner %s\n' "$user" | gzip -c > "$tmp/arch.gz"             # a name only in the decompressed bytes
guest leaks; vm="$tmp/vm-leaks"; mkdir "$vm"
LC_ALL=en_US.UTF-8 RR_TEST_VM="$vm" RR_TEST_PMSET_LOG=/dev/null \
  RR_TEST_BENCH="mkdir -p ~/rr/out/leaks && cp $tmp/leaks/*.txt $tmp/arch.gz ~/rr/out/leaks/" \
  "$rr/run.sh" --quick > "$tmp/out-leaks" 2>&1
s=$?
o="$tmp/out-leaks"
c=1
if [ ! -e "$vm/results-quick" ] && [ -e "$vm/results-quick.incoming/leaks/u.txt" ] &&
  [ "$(listed 1 "$o")" = "leaks/arch.gz (decompressed) leaks/u.txt leaks/utf8.txt " ] &&
  [ "$(listed 2 "$o")" = "leaks/h.txt " ] && [ "$(listed 3 "$o")" = "leaks/users.txt " ] &&
  [ "$(listed 4 "$o")" = "leaks/home.txt " ] && [ "$(listed 5 "$o")" = "leaks/zone.txt " ] &&
  [ "$(listed 6 "$o")" = "leaks/city.txt leaks/quoted.txt leaks/start.txt leaks/zone.txt " ] &&
  [ "$(listed 7 "$o")" = "leaks/batt.txt " ] && grep -q "the output names the host, its user or its place" "$o"; then c=0; fi
expect "output naming the user, the host, a home path, the time zone or its city, or the battery's id rejected, each file listed under its pattern only" 13 "$s" "$c"
# a city with an underscore, written with a space or with the underscore; not inside a longer word
mkdir "$tmp/leaks-ny"
echo "in new york at noon" > "$tmp/leaks-ny/space.txt"
echo "tz_new_york.log" > "$tmp/leaks-ny/underscore.txt"
echo "New Yorkers x New_Yorky" > "$tmp/leaks-ny/near.txt"
guest leaks-ny; vm="$tmp/vm-leaks-ny"; mkdir "$vm"
EXITS_ZONE=America/New_York RR_TEST_VM="$vm" RR_TEST_PMSET_LOG=/dev/null \
  RR_TEST_BENCH="mkdir -p ~/rr/out/leaks && cp $tmp/leaks-ny/*.txt ~/rr/out/leaks/" \
  "$rr/run.sh" --quick > "$tmp/out-leaks-ny" 2>&1
s=$?
c=1
if [ ! -e "$vm/results-quick" ] && [ "$(listed 6 "$tmp/out-leaks-ny")" = "leaks/space.txt leaks/underscore.txt " ] &&
  [ "$(listed 5 "$tmp/out-leaks-ny")" = "" ]; then c=0; fi
expect "a time zone city with an underscore found written with a space or the underscore, not inside a longer word" 13 "$s" "$c"
# a time zone that cannot be read: the check did not run, so the run is not accepted
guest zone-unread; vm="$tmp/vm-zone-unread"; mkdir "$vm"
EXITS_ZONE_UNREADABLE=1 RR_TEST_VM="$vm" RR_TEST_PMSET_LOG=/dev/null RR_TEST_BENCH="echo fake bench" \
  "$rr/run.sh" --quick > "$tmp/out-zone-unread" 2>&1
s=$?
c=1
if [ ! -e "$vm/results-quick" ] && grep -q "could not be checked for patterns 5 and 6" "$tmp/out-zone-unread"; then c=0; fi
expect "a time zone that cannot be read rejects the run" 13 "$s" "$c"
# a user name or a host name that cannot be read, and a search that fails: each check did not run
for arm in id host grep; do
  guest "unread-$arm"; vm="$tmp/vm-unread-$arm"; mkdir "$vm"
  case $arm in
    id) export EXITS_ID_UNREADABLE=1; want="could not be checked for pattern 1 (the local user name): it could not be read" ;;
    host) export EXITS_HOST_UNREADABLE=1; want="could not be checked for pattern 2 (the host name): it could not be read" ;;
    grep) export EXITS_GREP_FAILS=1; want="could not be checked for pattern 3 (a path under /Users/): grep exited 2" ;;
  esac
  RR_TEST_VM="$vm" RR_TEST_PMSET_LOG=/dev/null RR_TEST_BENCH="echo fake bench" \
    "$rr/run.sh" --quick > "$tmp/out-unread-$arm" 2>&1
  s=$?
  unset EXITS_ID_UNREADABLE EXITS_HOST_UNREADABLE EXITS_GREP_FAILS
  c=1
  if [ ! -e "$vm/results-quick" ] && grep -qF "$want" "$tmp/out-unread-$arm"; then c=0; fi
  expect "a scan check that cannot run ($arm) rejects the run" 13 "$s" "$c"
done
# a gzip file that does not decompress in full: truncated after the name (named .gz), or with bytes after its end (found
# by its magic bytes, not its name). Neither is searched as plain bytes and passed.
mkdir "$tmp/leaks-gz"
{ printf 'owner %s\n' "$user"; head -c 65536 /dev/zero; } | gzip -c > "$tmp/whole.gz"
head -c "$(($(wc -c < "$tmp/whole.gz") - 12))" "$tmp/whole.gz" > "$tmp/leaks-gz/trunc.gz"
{ printf 'owner %s\n' "$user" | gzip -c; printf 'XY'; } > "$tmp/leaks-gz/trail.bin"
guest leaks-gz; vm="$tmp/vm-leaks-gz"; mkdir "$vm"
RR_TEST_VM="$vm" RR_TEST_PMSET_LOG=/dev/null RR_TEST_BENCH="mkdir -p ~/rr/out/leaks && cp $tmp/leaks-gz/* ~/rr/out/leaks/" \
  "$rr/run.sh" --quick > "$tmp/out-leaks-gz" 2>&1
s=$?
c=1
if [ ! -e "$vm/results-quick" ] && grep -qxF "the output could not be checked: leaks/trunc.gz could not be read in full" "$tmp/out-leaks-gz" &&
  grep -qxF "the output could not be checked: leaks/trail.bin could not be read in full" "$tmp/out-leaks-gz"; then c=0; fi
expect "a truncated gzip file and one with bytes after its end reject the run, each named" 13 "$s" "$c"
# what the output's files do not hold: a link's target, a file's name, a gzip file inside a tar.gz, and one inside it
# that does not decompress in full
mkdir -p "$tmp/leaks-in/deep/inner" "$tmp/leaks-in/bad/inner" "$tmp/leaks-in/out"
ln -s /Users/x/y "$tmp/leaks-in/out/link"
echo x > "$tmp/leaks-in/out/in-Tokyo.txt"
printf 'owner %s\n' "$user" | gzip -c > "$tmp/leaks-in/deep/inner/note.gz"
head -c 12 "$tmp/leaks-in/deep/inner/note.gz" > "$tmp/leaks-in/bad/inner/bad.gz"
for t in deep bad; do
  COPYFILE_DISABLE=1 tar --no-mac-metadata --uid 0 --gid 0 --uname x --gname x -czf "$tmp/leaks-in/out/$t.tar.gz" -C "$tmp/leaks-in/$t" inner
done
guest leaks-in; vm="$tmp/vm-leaks-in"; mkdir "$vm"
RR_TEST_VM="$vm" RR_TEST_PMSET_LOG=/dev/null RR_TEST_BENCH="mkdir -p ~/rr/out/leaks && cp -R $tmp/leaks-in/out/. ~/rr/out/leaks/" \
  "$rr/run.sh" --quick > "$tmp/out-leaks-in" 2>&1
s=$?
o="$tmp/out-leaks-in"
c=1
if [ ! -e "$vm/results-quick" ] && [ -L "$vm/results-quick.incoming/leaks/link" ] &&
  [ "$(listed 3 "$o")" = "the file names and link targets in the output " ] &&
  [ "$(listed 6 "$o")" = "the file names and link targets in the output " ] &&
  [ "$(listed 1 "$o")" = "leaks/deep.tar.gz (decompressed): inner/note.gz (decompressed) " ] &&
  grep -qxF "the output could not be checked: leaks/bad.tar.gz (decompressed): inner/bad.gz could not be read in full" "$o"; then c=0; fi
expect "a link's target, a file's name and a gzip file inside a tar.gz are searched; an unreadable one inside it rejects the run" 13 "$s" "$c"
# a zone of three parts: the part between region and city is searched too, each part as a whole word
mkdir "$tmp/leaks-ar"
echo "from Argentina." > "$tmp/leaks-ar/mid.txt"
echo "in buenos aires" > "$tmp/leaks-ar/last.txt"
echo "Argentinas x Buenos_Airesy" > "$tmp/leaks-ar/near.txt"
guest leaks-ar; vm="$tmp/vm-leaks-ar"; mkdir "$vm"
EXITS_ZONE=America/Argentina/Buenos_Aires RR_TEST_VM="$vm" RR_TEST_PMSET_LOG=/dev/null \
  RR_TEST_BENCH="mkdir -p ~/rr/out/leaks && cp $tmp/leaks-ar/*.txt ~/rr/out/leaks/" \
  "$rr/run.sh" --quick > "$tmp/out-leaks-ar" 2>&1
s=$?
c=1
if [ ! -e "$vm/results-quick" ] && [ "$(listed 6 "$tmp/out-leaks-ar")" = "leaks/last.txt leaks/mid.txt " ] &&
  [ "$(listed 5 "$tmp/out-leaks-ar")" = "" ]; then c=0; fi
expect "each part of a three-part time zone after its region found as a whole word" 13 "$s" "$c"
# archives and names the scan must not miss or misread: a tar that does not unpack and a *.gz file that is not gzip
# (each unread, so the run is rejected), an empty *.gz (nothing to read, so not unread), archive members whose first
# component is home or Users (paths under /home/ and /Users/), a gzip file in the second of two concatenated tars, and a
# gzip file whose name holds a newline
d="$tmp/leaks-more"; mkdir -p "$d/out" "$d/h/home/a" "$d/h/Users/a" "$d/c1" "$d/c2" "$d/t"
head -c 4096 /dev/zero > "$d/t/f"
mtar() { COPYFILE_DISABLE=1 tar --no-mac-metadata --uid 0 --gid 0 --uname x --gname x "$@"; }
mtar -cf "$d/full.tar" -C "$d/t" f
head -c 700 "$d/full.tar" > "$d/out/bad.tar"
echo "not compressed" > "$d/out/plain.gz"
: > "$d/out/empty.gz"
echo x > "$d/h/home/a/f"; echo x > "$d/h/Users/a/f"
mtar -czf "$d/out/home.tar.gz" -C "$d/h" home Users
echo x > "$d/c1/a.txt"; printf 'owner %s\n' "$user" | gzip -c > "$d/c2/note.gz"
mtar -cf "$d/c1.tar" -C "$d/c1" a.txt; mtar -cf "$d/c2.tar" -C "$d/c2" note.gz
cat "$d/c1.tar" "$d/c2.tar" > "$d/out/cat.tar"
printf 'owner %s\n' "$user" | gzip -c > "$d/out/nl"$'\n'"x.gz"
guest leaks-more; vm="$tmp/vm-leaks-more"; mkdir "$vm"
RR_TEST_VM="$vm" RR_TEST_PMSET_LOG=/dev/null RR_TEST_BENCH="mkdir -p ~/rr/out/leaks && cp -R $d/out/. ~/rr/out/leaks/" \
  "$rr/run.sh" --quick > "$tmp/out-leaks-more" 2>&1
s=$?
o="$tmp/out-leaks-more"
c=1
# the newline name's label is listed over two lines, which ends what listed reads of its pattern: both pattern 1 files
# are matched by line (only the user name is in them)
if [ ! -e "$vm/results-quick" ] &&
  grep -qxF "the output could not be checked: leaks/bad.tar could not be read in full" "$o" &&
  grep -qxF "the output could not be checked: leaks/plain.gz could not be read in full" "$o" &&
  ! grep -qF "leaks/empty.gz" "$o" &&
  [ "$(listed 3 "$o")" = "the file names and link targets in leaks/home.tar.gz (decompressed) " ] &&
  [ "$(listed 4 "$o")" = "the file names and link targets in leaks/home.tar.gz (decompressed) " ] &&
  grep -qxF "the output contains pattern 1 (the local user name), in:" "$o" &&
  grep -qxF "  leaks/cat.tar: note.gz (decompressed)" "$o" && grep -qxF "  leaks/nl" "$o"; then c=0; fi
expect "a tar that does not unpack and a *.gz that is not gzip reject the run, an empty *.gz does not; a member under home/ or Users/, a gzip file in a second concatenated tar and one with a newline in its name are found" 13 "$s" "$c"
unset MF_GUEST_QUIET_ROOT

# exit 2: a test variable without RR_TEST_VM. limactl is replaced by a stand-in
# that leaves a mark, which proves the refusal comes before any VM is touched.
printf '#!/bin/sh\ntouch "%s/limactl-called"\nexit 1\n' "$tmp" > "$tmp/bin/limactl"
chmod +x "$tmp/bin/limactl"
RR_TEST_PMSET_LOG=/dev/null "$rr/run.sh" --quick > "$tmp/out-stray" 2>&1
s=$?
grep -q "refusing to run: RR_TEST_PMSET_LOG set without RR_TEST_VM" "$tmp/out-stray" && [ ! -e "$tmp/limactl-called" ]
expect "test variable without RR_TEST_VM refused before the VM" 2 "$s" $?
exit $failed
