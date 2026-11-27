#!/usr/bin/env bash
# Offline tests of vm-census.sh, on the host, with stand-ins for ps, lsof, limactl and the clock: no VM is read.
#   bash measurements/lib/test-vm-census.sh
# Each case takes samples of a made-up host and checks the reasons and the report: the pass case, each reject reason
# (a VM that appeared, the other VMs over the limit, a failed sample), the limit's boundary, how the own VM is told
# apart, a host with no VM at all, a VM that ends between the listing and the lsof read, the joining of a short last
# interval, and that the report names no process, path, other instance or user. Then several own machines (one
# starting between or during samples, seen before it holds its disk, stopped before the end, far over the limit, one
# process holding two of their disks, all read with one lsof call), and the refusal of a malformed own list. With one
# own machine, every check also compares the samples, reasons and report with those of the helper at 24646ee, read from
# git, and so does the refusal of a malformed single name. CPU loads are set as shares of the limit that vm-census.sh
# prints, so a change of the limit needs no change here. Exits 1 if any fails.
set -uo pipefail
CENSUS="$(cd "$(dirname "$0")" && pwd)/vm-census.sh"
W=$(mktemp -d "${TMPDIR:-/tmp}/vm-census-test.XXXXXX")
trap 'rm -rf "$W"' EXIT
LIMIT=$(bash "$CENSUS" limit)
SIM=$W/sim
mkdir -p "$W/bin"
# ps: the census's own call lists launchd and the VMs of $SIM/vms ("pid start-epoch cpu-seconds cpu-rate rss-kib");
# fails when $SIM/psfail exists. Any other call: the real ps.
cat > "$W/bin/ps" <<'EOF'
#!/usr/bin/env bash
[ "$*" = "-A -o pid= -o lstart= -o time= -o rss= -o comm=" ] || exec /bin/ps "$@"
[ ! -e "$SIM/psfail" ] || { echo "ps: stand-in failure" >&2; exit 1; }
echo "    1 Mon Nov 23 09:00:00 2026      1:02.03   1024 /sbin/launchd"
while read -r pid start cpu _ rss; do
  printf '%5d %s %12s %6d %s\n' "$pid" "$(LC_ALL=C /bin/date -j -r "$start" '+%a %b %e %T %Y')" \
    "$(awk -v s="$cpu" 'BEGIN { printf "%d:%05.2f", int(s / 60), s - 60 * int(s / 60) }')" "$rss" "$VMX"
done < "$SIM/vms"
EOF
# lsof -t FILE: the pids that hold FILE open by the "pid file" lines of $SIM/open; like lsof, exit 1 when none does. A
# FILE is matched as lsof matches it, by the file it names, so any spelling of the same path is the same file.
# lsof -F pn FILE...: for each pid holding any FILE, a "pPID" line, then an "fFD" and an "nPATH" line for each FILE it
# holds, the path as lsof prints it (seen on the host): each part that is a symlink resolved, the rest as given, so a
# "./", "//" or relative path stays; exit 1 when some FILE is held by none. Each call is
# logged to $SIM/lsof-calls. When $SIM/end-at-lsof names a pid, that VM ends just before the read (after the census
# listed it): it leaves $SIM/vms and $SIM/open, and the own machine reads Stopped. When $SIM/start-at-lsof holds "pid
# start rate rss [name]", that own machine (mf-x when no name is given) starts just before the first lsof read of the
# sample (after the census listed the processes without it): it joins $SIM/vms, holds LIMA_HOME/name/disk, and reads
# Running.
cat > "$W/bin/lsof" <<'EOF'
#!/usr/bin/env bash
echo "$*" >> "$SIM/lsof-calls"
{ [ "$1" = -t ] && [ $# = 2 ]; } || { [ "$1 $2" = "-F pn" ] && [ $# -ge 3 ]; } || { echo "lsof stand-in: unexpected $*" >&2; exit 2; }
if [ -e "$SIM/end-at-lsof" ]; then
  p=$(cat "$SIM/end-at-lsof"); rm "$SIM/end-at-lsof"
  for f in vms open; do awk -v p="$p" '$1 != p' "$SIM/$f" > "$SIM/x"; mv "$SIM/x" "$SIM/$f"; done
  sed -i '' "s/^mf-x|[A-Za-z]*|/mf-x|Stopped|/" "$SIM/lima"
fi
if [ -e "$SIM/start-at-lsof" ]; then
  read -r p s r m n < "$SIM/start-at-lsof"; rm "$SIM/start-at-lsof"; n=${n:-mf-x}
  echo "$p $s 1000 $r $m" >> "$SIM/vms"; echo "$p $LIMA_HOME/$n/disk" >> "$SIM/open"
  sed -i '' "s/^$n|[A-Za-z]*|/$n|Running|/" "$SIM/lima"
fi
# the file a path names: its directory resolved (the path as given when that does not exist)
named() { printf '%s/%s\n' "$( (cd -P "$(dirname "$1")" 2>/dev/null && pwd -P) || dirname "$1")" "$(basename "$1")"; }
# the path as lsof prints it: each part that is a symlink replaced by where it leads, the rest as given
spelled() {
  local rest=$1 out= c sep
  while [ -n "$rest" ]; do
    case $rest in */*) c=${rest%%/*} rest=${rest#*/} sep=/ ;; *) c=$rest rest= sep= ;; esac
    out+=$c
    if [ -n "$c" ] && [ -L "$out" ]; then out=$(cd -P "$out" && pwd -P); fi
    out+=$sep
  done
  printf '%s\n' "$out"
}
# held [PID] FILE: the pids of $SIM/open that hold FILE (only PID, when given)
held() {
  local q g
  while read -r q g; do
    [ "$g" = "$2" ] || [ "$(named "$g")" = "$(named "$2")" ] || continue
    [ -z "$1" ] || [ "$q" = "$1" ] || continue
    echo "$q"
  done < "$SIM/open"
}
if [ "$1" = -t ]; then
  out=$(held "" "$2")
  [ -n "$out" ] || exit 1
  echo "$out"; exit 0
fi
shift 2; rc=0
for f in "$@"; do [ -n "$(held "" "$f")" ] || rc=1; done
for p in $(awk '{print $1}' "$SIM/open" | awk '!s[$0]++'); do
  out=
  for f in "$@"; do
    if [ -n "$(held "$p" "$f")" ]; then out+="f4"$'\n'"n$(spelled "$f")"$'\n'; fi
  done
  [ -z "$out" ] || printf 'p%s\n%s' "$p" "$out"
done
exit $rc
EOF
# limactl list: the "name|status|dir" lines of $SIM/lima; fails when $SIM/limafail exists
cat > "$W/bin/limactl" <<'EOF'
#!/usr/bin/env bash
[ "$*" = "list --format {{.Name}}|{{.Status}}|{{.Dir}}" ] || { echo "limactl stand-in: unexpected $*" >&2; exit 1; }
[ ! -e "$SIM/limafail" ] || exit 1
cat "$SIM/lima"
EOF
# the clock: vm-census.sh reads the time with perl
cat > "$W/bin/perl" <<'EOF'
#!/usr/bin/env bash
case "$*" in *Time::HiRes*) cat "$SIM/clock" ;; *) exec /usr/bin/perl "$@" ;; esac
EOF
chmod +x "$W/bin/"*
D=/Users/someone-private
export PATH="$W/bin:$PATH" SIM LIMA_HOME=$D/.lima
export VMX=/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
fails=0 same=0
# The helper before own machine lists (24646ee): with one own machine, the current one must give its output byte for
# byte. A change meant to alter that output moves this reference to the commit that made it.
OLD=$W/vm-census-24646ee.sh
if ! git -C "$(dirname "$CENSUS")" show 24646ee:measurements/lib/vm-census.sh > "$OLD" 2>/dev/null; then
  echo "FAILED: vm-census.sh at 24646ee cannot be read from git, so the single-machine output is not compared"
  OLD=; fails=$((fails + 1))
fi

# The made-up host: the own VM mf-x (pid 500, 4 cores busy) under ~/.lima/mf-x, and three other VMs started days
# before, at 0.7 of the limit together: 701 is another Lima instance whose name extends the own one (mf-x2), so that a
# match on the directory without its "/" would take it; 702 and 703 hold files elsewhere.
fresh() {
  OWNS=mf-x
  rm -rf "$SIM"; mkdir -p "$SIM"; echo 1800000000 > "$SIM/clock"; : > "$W/samples"; : > "$W/samples.old"
  printf '%s\n' "mf-x|Running|$D/.lima/mf-x" "mf-x2|Running|$D/.lima/mf-x2" "privatebox|Running|$D/.colima/_lima/privatebox" > "$SIM/lima"
  : > "$SIM/vms"; vm 500 1799990000 4 4194304; vm 701 1799200000 "$(share 0.2)" 307200; vm 702 1799000000 "$(share 0.3)" 1843200
  vm 703 1799100000 "$(share 0.2)" 204800
  printf '%s\n' "500 $D/.lima/mf-x/disk" "701 $D/.lima/mf-x2/disk" \
    "702 $D/Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw" "703 $D/.colima/_lima/privatebox/disk" > "$SIM/open"
}
share() { awk -v f="$1" -v l="$LIMIT" 'BEGIN { printf "%.6f", f * l }'; }  # a share of the limit, as a CPU rate
vm() { echo "$1 $2 1000 $3 $4" >> "$SIM/vms"; }                             # pid start rate rss
gone() { awk -v p="$1" '$1 != p' "$SIM/vms" > "$SIM/v"; mv "$SIM/v" "$SIM/vms"; }
rate() { awk -v p="$1" -v r="$2" '$1 == p {$4 = r} {print}' "$SIM/vms" > "$SIM/v"; mv "$SIM/v" "$SIM/vms"; }
unheld() { awk -v p="$1" '$1 != p' "$SIM/open" > "$SIM/o"; mv "$SIM/o" "$SIM/open"; }
state() { sed -i '' "s/^${2:-mf-x}|[A-Za-z]*|/${2:-mf-x}|$1|/" "$SIM/lima"; }  # state [machine, mf-x by default]
# the clock moves N seconds, and each VM spends its rate times N of CPU time
tick() {
  echo $(( $(cat "$SIM/clock") + $1 )) > "$SIM/clock"
  awk -v n="$1" '{ $3 = sprintf("%.2f", $3 + $4 * n) } {print}' "$SIM/vms" > "$SIM/v"; mv "$SIM/v" "$SIM/vms"
}
# One sample of the made-up host, with the own machines $OWNS. With a single own machine, the helper as it was before
# it took a list of them (at 24646ee) samples the same host state too, into samples.old, and check() compares the two.
sample() {
  if [ -n "$OLD" ] && [ "$OWNS" = mf-x ]; then
    rm -rf "$SIM.0"; cp -Rp "$SIM" "$SIM.0"
    bash "$OLD" sample mf-x >> "$W/samples.old"
    rm -rf "$SIM"; mv "$SIM.0" "$SIM"
  fi
  bash "$CENSUS" sample "$OWNS" >> "$W/samples"
}
# a single own machine: the samples, the reasons, the report and its exit as at 24646ee, byte for byte
same_as_before() { # reasons, report exit
  local got rc
  [ -n "$OLD" ] && [ "$OWNS" = mf-x ] || return 0
  got=$(bash "$OLD" reasons mf-x "$W/samples"); bash "$OLD" report mf-x "$W/samples" > "$W/report.old"; rc=$?
  if cmp -s "$W/samples.old" "$W/samples" && [ "$got" = "$1" ] && [ "$rc" = "$2" ] && cmp -s "$W/report.old" "$W/report"; then
    same=$((same + 1))
  else
    echo "FAILED: $name: a single own machine gives other output than at 24646ee"
    diff "$W/samples.old" "$W/samples" | sed 's/^/    /'; diff "$W/report.old" "$W/report" | sed 's/^/    /'; fails=$((fails + 1))
  fi
}
check() { # description, wanted reasons, wanted report exit
  local got rc; got=$(bash "$CENSUS" reasons "$OWNS" "$W/samples"); bash "$CENSUS" report "$OWNS" "$W/samples" > "$W/report"; rc=$?
  if [ "$got" = "$2" ] && [ "$rc" = "$3" ]; then echo "ok: $name: $1"
  else echo "FAILED: $name: $1: reasons \"$got\" exit $rc, wanted \"$2\" exit $3"; sed 's/^/    /' "$W/report"; fails=$((fails + 1)); fi
  same_as_before "$got" "$rc"
}
expect() { if eval "$1"; then :; else echo "  FAILED: $name: $1"; sed 's/^/    /' "$W/report" "$W/samples"; fails=$((fails + 1)); fi; }

name=pass; fresh; sample; tick 30; sample; tick 30; sample
check "the other VMs together at 0.7 of the limit, the own VM busy" "" 0
expect 'grep -q "^  census verdict: pass$" $W/report && [ "$(grep -c "others together $(share 0.7 | cut -c1-5) core;" $W/report)" = 2 ]'
expect 'grep -q "limit for the other VMs together: $LIMIT core" $W/report'
# numbered by start time, not by pid: 702 started first
expect 'grep -q "at the start: mf-x (own) started 2027-[0-9-]* [0-9:]*, other VM 1 started [^,]*, other VM 2 started [^,]*, other VM 3 started " $W/report'
expect 'grep -q "other VM 1 $(share 0.3 | cut -c1-5) core 1800 MiB; other VM 2 $(share 0.2 | cut -c1-5) core 200 MiB; other VM 3 $(share 0.2 | cut -c1-5) core 300 MiB; mf-x 4.000 core 4096 MiB$" $W/report'
# the report names no pid, path, other instance or user
expect '! grep -Eq "(^|[^0-9])(500|701|702|703)([^0-9]|$)|/|privatebox|mf-x2|someone|ocker|olima" $W/report'

name=over-the-limit; fresh; rate 702 "$(share 0.7)"; sample; tick 30; sample
check "the other VMs together at 1.1 of the limit" "other-vm-cpu" 1
expect 'grep -q "(over the limit)" $W/report && grep -q "census verdict: reject (other-vm-cpu)" $W/report'
# the boundary: the others together at the limit over a 100 s interval are accepted, 0.001 core over it rejected
name=at-the-limit; fresh; rate 701 0; rate 702 0; rate 703 "$LIMIT"; sample; tick 100; sample
check "the other VMs together at the limit, $LIMIT core" "" 0
expect 'grep -q "others together $LIMIT[0-9]* core;" $W/report'
name=just-over-the-limit; fresh; rate 701 0; rate 702 0; rate 703 "$(awk -v l="$LIMIT" 'BEGIN { print l + 0.001 }')"; sample; tick 100; sample
check "the other VMs together 0.001 core over the limit" "other-vm-cpu" 1
name=one-interval-over; fresh; sample; tick 30; sample; rate 703 "$(share 1)"; tick 30; sample; rate 703 "$(share 0.2)"; tick 30; sample
check "one interval of three at 1.5 of the limit" "other-vm-cpu" 1
expect '[ "$(grep -c "(over the limit)" $W/report)" = 1 ]'
name=own-load-not-counted; fresh; rate 500 14; sample; tick 30; sample
check "the own VM on every core" "" 0

name=new-vm; fresh; sample; tick 30; vm 704 1800000020 0 102400; echo "704 $D/elsewhere/disk" >> "$SIM/open"; sample; tick 30; sample
check "an idle VM that was not there at the start" "new-vm" 1
expect 'grep -q "new since the start (not the own VM): other VM 4 started 2027-[0-9-]* [0-9:]*, first seen 2027-" $W/report'
name=new-vm-gone-again; fresh; sample; tick 30; vm 704 1800000020 0 102400; sample; gone 704; tick 30; sample
check "a VM that appeared and was gone by the end" "new-vm" 1
name=pid-reused; fresh; sample; tick 30; gone 703; vm 703 1800000025 0 102400; sample
check "a pid of the start reused by a VM started since" "new-vm" 1

# the own VM: the slice starts it after the first sample, and it is not a new VM
name=own-started-during-run; fresh; gone 500; unheld 500; state Stopped; sample; tick 30
vm 500 1800000010 4 4194304; printf '%s\n' "500 $D/.lima/mf-x/disk" >> "$SIM/open"; state Running; sample; tick 30; sample
check "the own VM started after the first sample" "" 0
expect 'grep -q "at the start: other VM 1" $W/report && grep -q "; mf-x 4.000 core 4096 MiB$" $W/report'
# seen once before it held its disk, the own VM is still the own VM
name=own-seen-before-its-disk; fresh; gone 500; unheld 500; state Stopped; sample; tick 30
vm 500 1800000010 4 4194304; sample; printf '%s\n' "500 $D/.lima/mf-x/disk" >> "$SIM/open"; state Running; tick 30; sample
check "the own VM called other in one sample, own in a later one" "" 0
expect 'grep -q "^vm 500 .* other$" $W/samples'
# and one that releases its disk while it stops, still listed, is still the own VM: its CPU is not counted
name=own-releasing-its-disk; fresh; sample; tick 30; sample; unheld 500; state Stopping; tick 30; sample
check "the own VM own in earlier samples, other in the last" "" 0
# identification: the process holding mf-x's disk, not mf-x2's, whose path starts the same
name=own-not-taken-by-prefix; fresh; sample
expect '[ "$(grep " own$" $W/samples | cut -d" " -f2)" = 500 ] && grep -q "^vm 701 .* other$" $W/samples'
echo "ok: $name: the own VM is the one holding mf-x/disk, not mf-x2/disk"
# a process that is not a VM (a backup tool, say) also holding the disk is not counted as a holder
name=disk-also-held-by-non-vm; fresh; echo "900 $D/.lima/mf-x/disk" >> "$SIM/open"; sample; tick 30; sample
check "the own disk also held by a process that is not a VM" "" 0
# the own VM ends after the census listed it and before lsof read its disk: lsof finds no holder and exits 1, limactl
# then reads it Stopped; the sample stands, and the VM, own in the sample before, is still the own VM
name=own-ended-before-lsof; fresh; sample; tick 30; echo 500 > "$SIM/end-at-lsof"; sample; tick 30; sample
check "the own VM ended between the listing and the lsof read" "" 0
expect '[ "$(grep -c "^census .* ok$" $W/samples)" = 3 ] && grep -q "^vm 500 .* other$" $W/samples'
# the own VM starts during a sample: ps listed the processes without it, then lsof and limactl see it holding its disk
# and Running. The sample is taken again, finds it listed and holding its disk, and stands.
name=own-started-during-sample; fresh; gone 500; unheld 500; state Stopped; sample; tick 30
echo "500 1800000025 4 4194304" > "$SIM/start-at-lsof"; sample; tick 30; sample
check "the own VM started between the listing and the lsof read" "" 0
expect '[ "$(grep -c "^census .* ok$" $W/samples)" = 3 ] && [ "$(grep -c "^vm 500 .* own$" $W/samples)" = 2 ]'
# a symlinked LIMA_HOME: Lima reports the machine's directory resolved, the census is given it through the link
name=lima-home-symlinked; fresh; mkdir -p "$W/real/.lima/mf-x"; ln -sfn "$W/real" "$W/link"
sed -i '' "s#^mf-x|Running|.*#mf-x|Running|$(cd -P "$W/real/.lima/mf-x" && pwd -P)#" "$SIM/lima"
sed -i '' "s#^500 .*#500 $W/link/.lima/mf-x/disk#" "$SIM/open"
LIMA_HOME=$W/link/.lima sample; tick 30; LIMA_HOME=$W/link/.lima sample
check "LIMA_HOME reached through a symlink" "" 0
expect '[ "$(grep -c "^vm 500 .* own$" $W/samples)" = 2 ]'
# another VM that ends between two samples: reported with the interval its load is missing from, not a reject
name=other-ended; fresh; sample; tick 30; gone 703; sample; tick 30; sample
check "another VM ended between the first and the second sample" "" 0
expect '[ "$(grep -c "^  other VM 2 ended between [0-9:]* and [0-9:]*; its load in that interval was not recorded$" $W/report)" = 1 ]'
# no VM process at all, the own machine stopped: every sample stands, and nothing ran beside it
name=no-vm-at-all; fresh; : > "$SIM/vms"; : > "$SIM/open"; state Stopped; sample; tick 30; sample
check "no VM process at all" "" 0
expect 'grep -q "^  at the start: none$" $W/report && ! grep -q "^vm " $W/samples'
# no VM process while the own machine is Running: its process is missing, the sample fails
name=no-vm-own-running; fresh; : > "$SIM/vms"; : > "$SIM/open"; sample; tick 30; sample
check "no VM process, the own machine Running" "census-failed" 1
# limactl places the own machine outside LIMA_HOME: the disk read would not be its own, the sample fails
name=own-not-in-lima-home; fresh; sed -i '' "s#^mf-x|Running|.*#mf-x|Running|$D/other/mf-x#" "$SIM/lima"; sample; tick 30; sample
check "limactl lists the own machine outside LIMA_HOME" "census-failed" 1
expect 'grep -q "failed own VM not in LIMA_HOME$" $W/samples'
# the own VM Running and held by no VM process, or by two: the sample fails
name=own-not-held; fresh; unheld 500; sample; tick 30; sample
check "the own VM Running, held by no VM process" "census-failed" 1
expect 'grep -q "failed own VM Running but held by no VM process" $W/samples'
name=own-held-twice; fresh; echo "702 $D/.lima/mf-x/disk" >> "$SIM/open"; sample; tick 30; sample
check "the own VM held by two VM processes" "census-failed" 1
expect 'grep -q "failed own VM held by 2 VM processes$" $W/samples'
name=own-stopped; fresh; gone 500; unheld 500; state Stopped; sample; tick 30; sample
check "the own VM stopped, held by none" "" 0

name=ps-failed; fresh; sample; tick 30; touch "$SIM/psfail"; sample; rm "$SIM/psfail"; tick 30; sample
check "ps failed in one sample" "census-failed" 1
expect 'grep -q "failed sample at [0-9:]* (ps failed)" $W/report'
name=limactl-failed; fresh; sample; tick 30; touch "$SIM/limafail"; sample; rm "$SIM/limafail"; tick 30; sample
check "limactl list failed in one sample" "census-failed" 1
name=first-failed; fresh; touch "$SIM/psfail"; sample; rm "$SIM/psfail"; tick 30; sample; tick 30; sample
check "the first sample failed" "census-failed" 1
expect 'grep -q "what ran at the start is unknown" $W/report'
name=one-sample; fresh; sample
check "a single sample" "census-failed" 1
name=sample-exit; fresh; touch "$SIM/psfail"; bash "$CENSUS" sample mf-x > /dev/null; rc=$?
if [ "$rc" = 1 ]; then echo "ok: $name: a failed sample exits 1"; else echo "FAILED: $name: exit $rc, wanted 1"; fails=$((fails + 1)); fi

# a short last interval (a run's end, 2 s after the last periodic sample) is joined to the one before it: 2 s at 3
# times the limit after 30 s at 0.7 of it average under the limit
name=short-last-joined; fresh; sample; tick 30; sample
rate 701 "$(share 1)"; rate 702 "$(share 1)"; rate 703 "$(share 1)"; tick 2; sample
check "2 s at 3 times the limit joined to 30 s at 0.7" "" 0
expect '[ "$(grep -c "^    [0-9:]*\.\.[0-9:]* " $W/report)" = 1 ]'
# a short first interval (a sample just after the first) waits for the minimum too: 5 s at 1.8 times the limit, then
# 25 s at 0.7 of it, average under the limit
name=short-first-joined; fresh; rate 701 "$(share 0.6)"; rate 702 "$(share 0.6)"; rate 703 "$(share 0.6)"; sample; tick 5; sample
rate 701 "$(share 0.2)"; rate 702 "$(share 0.3)"; rate 703 "$(share 0.2)"; tick 25; sample
check "5 s at 1.8 times the limit joined to 25 s at 0.7" "" 0
# an interval of the minimum length is judged on its own
name=min-interval-judged; fresh; sample; tick 30; sample
rate 701 "$(share 1)"; rate 702 "$(share 1)"; rate 703 "$(share 1)"; tick 10; sample
check "10 s at 3 times the limit" "other-vm-cpu" 1

# usage: the own VM must be a measurement machine
name=not-mf; fresh; bash "$CENSUS" sample privatebox > /dev/null 2>&1; rc=$?
if [ "$rc" = 2 ]; then echo "ok: $name: a VM not named mf-* is refused"; else echo "FAILED: $name: exit $rc, wanted 2"; fails=$((fails + 1)); fi

# Several own machines (a slice that starts load machines beside its own): mf-x as above, and mf-y, stopped at the
# start, whose process 600 holds LIMA_HOME/mf-y/disk once it runs.
fresh2() { fresh; OWNS=mf-x,mf-y; echo "mf-y|Stopped|$D/.lima/mf-y" >> "$SIM/lima"; }
starty() { vm 600 "$(( $(cat "$SIM/clock") - 5 ))" "$1" 2097152; echo "600 $D/.lima/mf-y/disk" >> "$SIM/open"; state Running mf-y; }
# the second own machine starts between two samples: not new, its own line names it, its CPU is reported, not judged
name=own-list-started-between; fresh2; sample; tick 30; starty 3; sample; tick 30; sample
check "a second own machine started between samples" "" 0
expect '[ "$(grep -c "^vm 600 .* own mf-y$" $W/samples)" = 2 ] && [ "$(grep -c "^vm 500 .* own mf-x$" $W/samples)" = 3 ]'
expect 'grep -q "^  new since the start (not an own VM): none$" $W/report && grep -q "; mf-x 4.000 core 4096 MiB; mf-y 3.000 core 2048 MiB$" $W/report'
expect 'grep -q "^  at the start: mf-x (own) started [^,]*, other VM 1 " $W/report'
expect '! grep -Eq "(^|[^0-9])(500|600|701|702|703)([^0-9]|$)|/|privatebox|mf-x2|someone|ocker|olima" $W/report'
# no own machine's CPU counts toward the limit: both far over it, the other VMs idle
name=own-list-load-not-counted; fresh2; rate 500 14; rate 701 0; rate 702 0; rate 703 0; sample; tick 30; starty 14
sample; tick 30; sample
check "two own machines on every core, the other VMs idle" "" 0
expect '[ "$(grep -c "others together 0.000 core;" $W/report)" = 2 ]'
# the second own machine starts during a sample: listed by no ps, Running and holding its disk by the lsof read; the
# sample is taken again, finds it listed and holding its disk, and stands
name=own-list-started-during-sample; fresh2; sample; tick 30
echo "600 1800000025 3 2097152 mf-y" > "$SIM/start-at-lsof"; sample; tick 30; sample
check "a second own machine started between the listing and the lsof read" "" 0
expect '[ "$(grep -c "^census .* ok$" $W/samples)" = 3 ] && [ "$(grep -c "^vm 600 .* own mf-y$" $W/samples)" = 2 ]'
# listed while it starts, before it holds its disk: other in that sample, own in a later one, so not new
name=own-list-seen-before-its-disk; fresh2; sample; tick 30; vm 600 1800000025 3 2097152; state Starting mf-y; sample
echo "600 $D/.lima/mf-y/disk" >> "$SIM/open"; state Running mf-y; tick 30; sample
check "a second own machine called other in one sample, own in a later one" "" 0
expect 'grep -q "^vm 600 .* other$" $W/samples'
# stopped before the last sample: own in a sample before, so not reported as an ended other VM
name=own-list-stopped; fresh2; sample; tick 30; starty 3; sample; tick 30; gone 600; unheld 600; state Stopped mf-y; sample
check "a second own machine stopped before the last sample" "" 0
expect '! grep -q "ended between" $W/report'
# Running and held by no VM process in every read: the sample fails, as for the first own machine
name=own-list-not-held; fresh2; sample; tick 30; state Running mf-y; sample
check "a second own machine Running, held by no VM process" "census-failed" 1
expect 'grep -q "failed own VM Running but held by no VM process" $W/samples'
name=own-list-held-twice; fresh2; starty 3; echo "702 $D/.lima/mf-y/disk" >> "$SIM/open"; sample; tick 30; sample
check "a second own machine held by two VM processes" "census-failed" 1
# a VM that is not one of the listed machines is still new and still counted
name=own-list-other-new; fresh2; sample; tick 30; vm 704 1800000020 "$(share 2)" 102400; sample; tick 30; sample
check "a VM not in the list started after the first sample, over the limit" "new-vm other-vm-cpu" 1
# one process holding the disks of two listed machines: which machine it is cannot be told, the sample fails
name=own-list-one-process-two-disks; fresh2; state Running mf-y; echo "500 $D/.lima/mf-y/disk" >> "$SIM/open"; sample; tick 30; sample
check "one VM process holding the disks of two listed machines" "census-failed" 1
expect '[ "$(grep -c "failed one VM process holds the disks of mf-x and mf-y$" $W/samples)" = 2 ]'
# limactl places the second listed machine outside LIMA_HOME: the sample fails, as for the first
name=own-list-not-in-lima-home; fresh2; starty 3; sed -i '' "s#^mf-y|Running|.*#mf-y|Running|$D/other/mf-y#" "$SIM/lima"; sample; tick 30; sample
check "limactl lists the second own machine outside LIMA_HOME" "census-failed" 1
expect '[ "$(grep -c "failed own VM not in LIMA_HOME$" $W/samples)" = 2 ]'
# a symlinked LIMA_HOME: lsof -F prints each disk's path resolved, and each machine is still found by its disk
name=own-list-lima-home-symlinked; fresh2; starty 3; mkdir -p "$W/real/.lima/mf-x" "$W/real/.lima/mf-y"; ln -sfn "$W/real" "$W/link"
for m in mf-x mf-y; do sed -i '' "s#^$m|Running|.*#$m|Running|$(cd -P "$W/real/.lima/$m" && pwd -P)#" "$SIM/lima"; done
sed -i '' -e "s#^500 .*#500 $W/link/.lima/mf-x/disk#" -e "s#^600 .*#600 $W/link/.lima/mf-y/disk#" "$SIM/open"
LIMA_HOME=$W/link/.lima sample; tick 30; LIMA_HOME=$W/link/.lima sample
check "LIMA_HOME reached through a symlink, two own machines" "" 0
expect '[ "$(grep -c "^vm 500 .* own mf-x$" $W/samples)" = 2 ] && [ "$(grep -c "^vm 600 .* own mf-y$" $W/samples)" = 2 ]'
# a LIMA_HOME spelled with a trailing "/", with "./" or relative: lsof -F prints a path as given apart from its
# symlinks, and each machine is still found by its disk
mkdir -p "$W/plain/.lima/mf-x" "$W/plain/.lima/mf-y"
for spelling in "trailing-slash $W/plain/.lima/" "dot-slash $W/plain/./.lima" "relative .lima"; do
  home=${spelling#* }; name=own-list-lima-home-${spelling%% *}; fresh2; starty 3
  for m in mf-x mf-y; do sed -i '' "s#^$m|Running|.*#$m|Running|$(cd -P "$W/plain/.lima/$m" && pwd -P)#" "$SIM/lima"; done
  sed -i '' -e "s#^500 .*#500 $W/plain/.lima/mf-x/disk#" -e "s#^600 .*#600 $W/plain/.lima/mf-y/disk#" "$SIM/open"
  (cd "$W/plain" || exit 1; LIMA_HOME=$home sample; tick 30; LIMA_HOME=$home sample)
  check "LIMA_HOME spelled ${spelling%% *}, two own machines" "" 0
  expect '[ "$(grep -c "^vm 500 .* own mf-x$" $W/samples)" = 2 ] && [ "$(grep -c "^vm 600 .* own mf-y$" $W/samples)" = 2 ]'
done
# the listed disks are read with one lsof call per sample, as each call costs about 0.2 s of system CPU
name=own-list-one-lsof-call; fresh2; starty 3; sample
expect '[ "$(grep -c . $SIM/lsof-calls)" = 1 ] && grep -q "^-F pn $D/.lima/mf-x/disk $D/.lima/mf-y/disk$" $SIM/lsof-calls'
echo "ok: $name: two own machines' disks read with one lsof call"
# a process that is not a VM also holding a listed disk is not counted as its holder
name=own-list-disk-also-held-by-non-vm; fresh2; starty 3; echo "900 $D/.lima/mf-y/disk" >> "$SIM/open"; sample; tick 30; sample
check "a second own disk also held by a process that is not a VM" "" 0

# usage: every name in the list a measurement machine, none twice (in any case: the host's volume ignores it), joined by
# single commas
name=own-list-malformed; fresh; sample; tick 30; sample; bad=0
for l in "" "mf-x,,mf-y" "mf-x," ",mf-x" "mf-x,mf-x" "mf-x,mf-X" "mf-x,mf-y,MF-x" "mf-Ab,mf-y,mf-aB" "mf-x,mf-y,mf-x" "mf-x,privatebox" "mf-x mf-y" "mf-x;mf-y" $'mf-x\nmf-y' "mf-x,"$'\n'; do
  for c in "sample" "report" "reasons"; do
    if [ "$c" = sample ]; then bash "$CENSUS" sample "$l" > /dev/null 2>&1; else bash "$CENSUS" "$c" "$l" "$W/samples" > /dev/null 2>&1; fi
    rc=$?; [ "$rc" = 2 ] || { echo "FAILED: $name: $c \"$l\" exit $rc, wanted 2"; bad=1; }
  done
done
if [ "$bad" = 0 ]; then echo "ok: $name: empty, doubled, trailing and leading commas, repeats in any case, non-mf names and other separators are refused"; else fails=$((fails + 1)); fi
expect '[ "$(bash "$CENSUS" sample mf-x,mf-X 2>&1)" = "vm-census.sh: VM names mf-X twice" ]'
# an empty entry is named as such, not taken for a non-mf name
for l in "mf-x,,mf-y" "mf-x," ",mf-x"; do
  expect '[ "$(bash "$CENSUS" sample "$l" 2>&1)" = "vm-census.sh: VM must be mf-* names joined by single commas" ]'
done
# a refused single name (no comma): stdout, stderr and exit as at 24646ee, byte for byte
name=single-refused-as-before; bad=0
if [ -n "$OLD" ]; then
  for l in "" "privatebox" "mf-" "mf-x mf-y" "mf-x;mf-y" $'mf-x\nmf-y' "mf-x/../mf-y"; do
    for c in "sample" "report" "reasons"; do
      for h in "$CENSUS" "$OLD"; do
        if [ "$c" = sample ]; then bash "$h" sample "$l" > "$W/out" 2> "$W/err"; else bash "$h" "$c" "$l" "$W/samples" > "$W/out" 2> "$W/err"; fi
        echo "-- exit $?" >> "$W/err"; { cat "$W/out"; echo "-- stderr"; cat "$W/err"; } > "$W/got.${h##*/}"
      done
      cmp -s "$W/got.${CENSUS##*/}" "$W/got.${OLD##*/}" || { echo "FAILED: $name: $c \"$l\" differs from 24646ee"; diff "$W/got.${OLD##*/}" "$W/got.${CENSUS##*/}" | sed 's/^/    /'; bad=1; }
    done
  done
  if [ "$bad" = 0 ]; then echo "ok: $name: an empty, non-mf or malformed single name is refused as at 24646ee, byte for byte"; else fails=$((fails + 1)); fi
fi

if [ -n "$OLD" ]; then echo "ok: single-machine: samples, reasons and report as at 24646ee, byte for byte, in $same cases"; fi
echo "failures: $fails"; exit $((fails > 0))
