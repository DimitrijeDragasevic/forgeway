#!/usr/bin/env bash
# Offline tests of vm-census.sh, on the host, with stand-ins for ps, lsof, limactl and the clock: no VM is read.
#   bash measurements/lib/test-vm-census.sh
# Each case takes samples of a made-up host and checks the reasons and the report: the pass case, each reject reason
# (a VM that appeared, the other VMs over the limit, a failed sample), the limit's boundary, how the own VM is told
# apart, a host with no VM at all, a VM that ends between the listing and the lsof read, the joining of a short last
# interval, and that the report names no process, path, other instance or user. CPU loads are set as
# shares of the limit that vm-census.sh prints, so a change of the limit needs no change here. Exits 1 if any fails.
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
# lsof -t FILE: the pids that hold FILE open by the "pid file" lines of $SIM/open; like lsof, exit 1 when none does.
# When $SIM/end-at-lsof names a pid, that VM ends just before the read (after the census listed it): it leaves
# $SIM/vms and $SIM/open, and the own machine reads Stopped. When $SIM/start-at-lsof holds "pid start rate rss", the
# own VM starts just before the read (after the census listed the processes without it): it joins $SIM/vms, holds
# LIMA_HOME/mf-x/disk, and the own machine reads Running.
cat > "$W/bin/lsof" <<'EOF'
#!/usr/bin/env bash
[ "$1" = -t ] && [ $# = 2 ] || { echo "lsof stand-in: unexpected $*" >&2; exit 2; }
if [ -e "$SIM/end-at-lsof" ]; then
  p=$(cat "$SIM/end-at-lsof"); rm "$SIM/end-at-lsof"
  for f in vms open; do awk -v p="$p" '$1 != p' "$SIM/$f" > "$SIM/x"; mv "$SIM/x" "$SIM/$f"; done
  sed -i '' "s/^mf-x|[A-Za-z]*|/mf-x|Stopped|/" "$SIM/lima"
fi
if [ -e "$SIM/start-at-lsof" ]; then
  read -r p s r m < "$SIM/start-at-lsof"; rm "$SIM/start-at-lsof"
  echo "$p $s 1000 $r $m" >> "$SIM/vms"; echo "$p $LIMA_HOME/mf-x/disk" >> "$SIM/open"
  sed -i '' "s/^mf-x|[A-Za-z]*|/mf-x|Running|/" "$SIM/lima"
fi
out=$(awk -v f="$2" '$2 == f {print $1}' "$SIM/open")
[ -n "$out" ] || exit 1
echo "$out"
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
fails=0

# The made-up host: the own VM mf-x (pid 500, 4 cores busy) under ~/.lima/mf-x, and three other VMs started days
# before, at 0.7 of the limit together: 701 is another Lima instance whose name extends the own one (mf-x2), so that a
# match on the directory without its "/" would take it; 702 and 703 hold files elsewhere.
fresh() {
  rm -rf "$SIM"; mkdir -p "$SIM"; echo 1800000000 > "$SIM/clock"; : > "$W/samples"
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
state() { sed -i '' "s/^mf-x|[A-Za-z]*|/mf-x|$1|/" "$SIM/lima"; }
# the clock moves N seconds, and each VM spends its rate times N of CPU time
tick() {
  echo $(( $(cat "$SIM/clock") + $1 )) > "$SIM/clock"
  awk -v n="$1" '{ $3 = sprintf("%.2f", $3 + $4 * n) } {print}' "$SIM/vms" > "$SIM/v"; mv "$SIM/v" "$SIM/vms"
}
sample() { bash "$CENSUS" sample mf-x >> "$W/samples"; }
check() { # description, wanted reasons, wanted report exit
  local got rc; got=$(bash "$CENSUS" reasons mf-x "$W/samples"); bash "$CENSUS" report mf-x "$W/samples" > "$W/report"; rc=$?
  if [ "$got" = "$2" ] && [ "$rc" = "$3" ]; then echo "ok: $name: $1"
  else echo "FAILED: $name: $1: reasons \"$got\" exit $rc, wanted \"$2\" exit $3"; sed 's/^/    /' "$W/report"; fails=$((fails + 1)); fi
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

echo "failures: $fails"; exit $((fails > 0))
