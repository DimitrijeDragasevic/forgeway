#!/usr/bin/env bash
# Reproduce the database-fork measurements. README.md says what is measured and how to read the results.
#
#   run.sh [--quick] [--sizes "1gb 10gb"] [--dump FILE] [--no-dump] [--no-neon]
#
# Subjects, each run and accepted on its own:
#   pgbench-<size>   pgbench data: 1gb (scale 68) and 10gb (scale 680) by default; q1 (scale 5) and q2
#                    (scale 15) for --quick
#   dump             a custom-format pg_dump given with --dump, restored in the VM and used as the golden copy
#   dump-synthetic   --quick without --dump: a small dump made in the VM with the features of an application schema
# A full run writes results/<subject>/ and a quick run results-quick/<subject>/ (not committed). A subject's
# output replaces the accepted one only when the guest run and its checks passed, the host did not sleep, the
# sleep log could be read throughout, the results arrived on the host as the guest wrote them, the guest system did
# not change under it (no reboot, package change or service restart: guest/sysguard.py), and no text file in
# them holds a private pattern (private_hits: user name, host name, home path, time zone name); otherwise it is
# moved to rejected/ (not committed). Any run stops before measuring when the guest code differs from the host's,
# when Ubuntu's automatic upgrades are not masked in the guest, snap refreshes are not held, dpkg reports unfinished
# packages or a benchmark already runs, and before a subject when a benchmark still runs or the guest system is no
# place to start (sysguard.py start: an apt or dpkg process, a postgres server or container left after the clean, or
# a value it could not read).
# A full run refuses to start on battery power, with uncommitted changes in this directory (before the VM is
# touched and again when the code is copied), while another mf-* machine runs, or on a VM made without Lima's
# plain mode, and is rejected when any sample taken during it shows another mf-* machine running, a failed
# listing, or power other than mains.
# Test-only inputs, which can only make a run fail: MF_TEST_GUEST_FAIL=1 (the guest records its arguments and exits
# 1 without measuring); MF_TEST_DEADLINE_S=N (a shorter deadline); MF_TEST_STOP_POLL_S=N (a shorter wait between
# the checks that a stopped benchmark has exited). test.sh runs the full-run path against
# stand-ins for limactl and pmset (test-host/).
set -u -o pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
VM=mf-database-fork
DISK=mf-database-fork-data
QUICK=0; SIZES=; DUMP=; NODUMP=0; NONEON=0
while [ $# -gt 0 ]; do
  case $1 in
    --quick) QUICK=1 ;;
    --sizes) [ $# -ge 2 ] || { echo "--sizes needs a value" >&2; exit 2; }; SIZES=$2; shift ;;
    --dump) [ $# -ge 2 ] && [ -f "$2" ] || { echo "--dump needs an existing file" >&2; exit 2; }; DUMP=$2; shift ;;
    --no-dump) NODUMP=1 ;;
    --no-neon) NONEON=1 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
if [ $QUICK = 1 ]; then RESULTS=$HERE/results-quick; SIZES=${SIZES-}; [ -n "$SIZES" ] || SIZES="q1 q2"; DEADLINE_S=$((4 * 3600))
else RESULTS=$HERE/results; [ -n "$SIZES" ] || SIZES="1gb 10gb"; DEADLINE_S=$((48 * 3600)); fi
case ${MF_TEST_DEADLINE_S:-} in ''|*[!0-9]*) ;; *) [ "$MF_TEST_DEADLINE_S" -lt $DEADLINE_S ] && DEADLINE_S=$MF_TEST_DEADLINE_S ;; esac
REJECTED=$HERE/rejected
STOP_POLL_S=5; case ${MF_TEST_STOP_POLL_S:-} in ''|*[!0-9]*) ;; *) STOP_POLL_S=$MF_TEST_STOP_POLL_S ;; esac

SUBJECTS=()     # name<TAB>guest subject spec (the dump path is filled in after the copy)
for s in $SIZES; do
  case $s in
    q1) SUBJECTS+=("pgbench-q1	pgbench:pgbench-q1:5") ;;
    q2) SUBJECTS+=("pgbench-q2	pgbench:pgbench-q2:15") ;;
    1gb) SUBJECTS+=("pgbench-1gb	pgbench:pgbench-1gb:68") ;;
    10gb) SUBJECTS+=("pgbench-10gb	pgbench:pgbench-10gb:680") ;;
    *) echo "unknown size $s (q1 q2 1gb 10gb)" >&2; exit 2 ;;
  esac
done
if [ $NODUMP = 0 ]; then
  if [ -n "$DUMP" ]; then SUBJECTS+=("dump	dump:dump:DUMPFILE")
  elif [ $QUICK = 1 ]; then SUBJECTS+=("dump-synthetic	synthetic:dump-synthetic:300000")
  else echo "note: no --dump FILE given, the dump subject is not run" >&2; fi
fi
[ ${#SUBJECTS[@]} -gt 0 ] || { echo "nothing to run" >&2; exit 2; }

others_running() { # other mf-* machines that are Running, on one line; exit 1 when the listing failed
  local l; l=$(limactl list --format '{{.Name}} {{.Status}}') || return 1
  printf '%s\n' "$l" | awk -v me="$VM" '$1 ~ /^mf-/ && $1 != me && $2 == "Running" {printf "%s%s", sep, $1; sep = " "}'
}
power_line() { pmset -g batt | sed -n 2p | sed -e 's/ *(id=[0-9]*)//' -e 's/^[[:space:]]*//'; }
power_source() {
  pmset -g batt | head -1 | sed -n "s/.*'\(.*\)'.*/\1/p"
}
if [ $QUICK = 0 ]; then
  P=$(power_source)
  [ "$P" = "AC Power" ] || { echo "refusing a full run: the host draws from '$P', not 'AC Power'" >&2; exit 4; }
  N=$(git -C "$HERE" status --porcelain -- . | wc -l | tr -d ' ') || { echo "refusing a full run: git status failed" >&2; exit 4; }
  [ "$N" = 0 ] || { echo "refusing a full run: $N uncommitted change(s) in measurements/database-fork" >&2; exit 4; }
  O=$(others_running) || { echo "refusing a full run: limactl list failed, so other machines cannot be ruled out" >&2; exit 4; }
  [ -z "$O" ] || { echo "refusing a full run: other machines are running: $O" >&2; exit 4; }
fi
command -v limactl >/dev/null || { echo "limactl not found (brew install lima)" >&2; exit 1; }
vm_stopped() { # 0 when the VM is listed as Stopped, or is not there at all (its status listing fails and the listing
  # of all names, which succeeds, does not hold it)
  local status names
  if status=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null); then [ "$status" = Stopped ]; return; fi
  names=$(limactl list --format '{{.Name}}' 2>/dev/null) || return 1
  case $'\n'"$names"$'\n' in *$'\n'"$VM"$'\n'*) return 1 ;; esac
}
stop_vm() { # 0 once the VM is stopped (or found stopped, or absent); otherwise 1, saying the VM may still run
  limactl stop "$VM" >/dev/null 2>&1 || vm_stopped && return 0
  echo "the VM $VM could not be stopped and may still run: stop it with limactl stop $VM" >&2
  return 1
}
# A signal before the run begins (from here until the trap below takes over: the VM's create, start and the checks
# before the guest is changed) stops the VM again, unless it was found running, and touches no benchmark, which may be
# another run's. FOUND is the status found, or Running until it is read (nothing is started before). A trap runs inside
# the call it interrupted, with that call's redirections (sh_vm ... 2>/dev/null), so both traps first take back
# run.sh's own stderr, kept on fd 9.
exec 9>&2
FOUND=Running
on_early_signal() {
  exec 2>&9
  echo "interrupted before the run began" >&2
  [ "$FOUND" = Running ] || stop_vm || exit 1
  exit 130
}
trap on_early_signal HUP INT QUIT TERM

# ---- VM: Ubuntu 24.04 arm64, vz, 4 CPUs, 4 GiB, 20 GiB root disk, a 110 GiB sparse raw data disk, no host mounts
limactl disk ls 2>/dev/null | awk 'NR>1{print $1}' | grep -qx "$DISK" || limactl disk create "$DISK" --size 110GiB --format raw -y || exit 1
STATUS=$(limactl list --format '{{.Status}}' "$VM" 2>/dev/null); FOUND=$STATUS
LIMALOG=${TMPDIR:-/tmp}/mf-database-fork-lima.log   # emptied only after the benchmark check below
# Plain mode runs no Lima guest agent, so nothing steps the guest clock to the host's (the agent does so whenever
# the two differ by more than 100 ms). The guest is reached over ssh only; it needs no mounts or port forwards.
if [ -z "$STATUS" ]; then
  limactl create -y --name="$VM" --vm-type=vz --cpus=4 --memory=4 --disk=20 --mount-none --containerd=none --plain \
    --set ".additionalDisks=[{\"name\":\"$DISK\",\"format\":false}]" template:ubuntu-24.04 >>"$LIMALOG" 2>&1 || { echo "limactl create failed: $LIMALOG" >&2; exit 1; }
  STATUS=Stopped
fi
PLAIN=$(limactl list --format '{{.Config.Plain}}' "$VM" 2>/dev/null)
# A quick run is the rehearsal of the full run, so it refuses the same machine.
[ "$PLAIN" = true ] || { echo "refusing to run: $VM was made without Lima's plain mode, whose guest agent steps the guest clock; delete it (limactl delete $VM; the data disk is kept) and run.sh makes it again" >&2; exit 4; }
[ "$STATUS" = Running ] || limactl start "$VM" >>"$LIMALOG" 2>&1 || { echo "limactl start failed: $LIMALOG" >&2; exit 1; }
sh_vm() { limactl shell "$VM" -- "$@"; }
bench_alive() { # 0 when a bench.py runs in the guest, 1 when none does, 2 when that could not be read
  sh_vm pgrep -f 'mf/bench\.py' < /dev/null >/dev/null 2>&1
  case $? in 0) return 0 ;; 1) return 1 ;; *) return 2 ;; esac
}
stop_bench() { # INT (bench.py's cleanup runs), then TERM, then KILL, each followed by a wait for bench.py to exit;
  # 0 once none runs, 1 when one still runs (or that could not be read) after KILL
  local sig n
  for sig in INT:24 TERM:6 KILL:3; do
    bench_alive; [ $? = 1 ] && return 0
    sh_vm pkill -"${sig%:*}" -f 'mf/bench\.py' < /dev/null >/dev/null 2>&1
    n=${sig#*:}
    for _ in $(seq "$n"); do sleep "$STOP_POLL_S"; bench_alive; [ $? = 1 ] && return 0; done
  done
  return 1
}
# no change to the guest while a benchmark may run in it (one that cannot be ruled out counts as running): nothing
# below is done, and the VM is left as it was found (stopped again only when this run started it)
bench_alive; [ $? = 1 ] || { echo "refusing to run: a benchmark is already running in $VM, or that could not be read; the VM is left as it was" >&2; [ "$STATUS" = Running ] || stop_vm; exit 4; }
: > "$LIMALOG"   # not before: a refused run keeps the log it found (with this run's create or start output appended)
# from here a signal stops the guest run and the VM (exit 130; 1 when the VM may still run)
on_signal() {
  exec 2>&9
  echo "interrupted: stopping the guest run" >&2
  sh_vm pkill -INT -f 'mf/bench\.py' >/dev/null 2>&1
  rm -f "${SAMPLES:-}"; stop_vm || exit 1; exit 130
}
trap on_signal HUP INT QUIT TERM

# ---- every run: no package change under a run (README.md "Guest system"). Ubuntu's apt-daily-upgrade.timer runs
# unattended-upgrade, which upgrades packages and, through needrestart, restarts services such as postgres and docker
# in the middle of a measurement. The timers and the upgrade service are masked and the timers stopped before
# anything is installed, and each is checked masked. No upgrade is stopped: a timer that missed its time while the VM
# was off starts a catch-up upgrade soon after boot, and one stopped in the middle leaves packages half-configured.
# So the run waits, killing nothing, until no apt or dpkg process has run for 30 s, and refuses after 15 min. The
# unattended-upgrade-shutdown helper, which unattended-upgrades.service started and which runs until the first VM stop
# after the masking, is not counted. snapd refreshes snaps on its own schedule, not by a timer: every refresh is held.
APT_UNITS="apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service"
sh_vm sudo systemctl mask $APT_UNITS >/dev/null 2>&1 || { echo "could not mask the automatic upgrades in the VM" >&2; stop_vm; exit 1; }
sh_vm sudo systemctl stop apt-daily.timer apt-daily-upgrade.timer >/dev/null 2>&1 || { echo "could not stop the upgrade timers in the VM" >&2; stop_vm; exit 1; }
for u in $APT_UNITS; do
  US=$(sh_vm systemctl show -p UnitFileState --value "$u" < /dev/null 2>/dev/null)
  [ "$US" = masked ] || { echo "refusing to run: $u is '${US:-unreadable}' in the VM, not masked" >&2; stop_vm; exit 4; }
done
sh_vm bash -c ': wait-apt-quiet; q=0; t=0
  while [ $q -lt 30 ]; do
    if ps -eo comm=,args= | grep -E "^(apt|apt-get|aptitude|apt-helper|dpkg|dpkg-deb|unattended-upgr|apt.systemd.dai|needrestart) " |
      grep -vq unattended-upgrade-shutdown; then q=0; else q=$((q + 1)); fi
    t=$((t + 1)); [ $t -lt 900 ] || exit 1; sleep 1
  done' < /dev/null || { echo "refusing to run: an apt or dpkg process still ran in the VM after 15 min" >&2; stop_vm; exit 4; }
# The hold is read back as root (snapd answers "access denied" otherwise): "forever", or the time it ends, which must
# be at least 10 years (of 365.25 days) ahead of the guest clock; its answer goes to the Lima log
sh_vm bash -c 'command -v snap >/dev/null || exit 0
  sudo snap set system refresh.hold=forever || exit 1
  h=$(sudo snap get system refresh.hold) || exit 1; echo "snap refresh.hold: $h"
  [ "$h" = forever ] && exit 0
  case $h in [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T*) ;; *) exit 1 ;; esac
  t=$(date -d "$h" +%s) || exit 1
  [ "$t" -ge $(( $(date +%s) + 315576000 )) ]' < /dev/null >>"$LIMALOG" 2>&1 ||
  { echo "refusing to run: snap refreshes could not be held in the VM (snap set system refresh.hold=forever, then sudo snap get system refresh.hold: forever, or a time at least 10 years ahead)" >&2; stop_vm; exit 4; }

# ---- once per VM: PostgreSQL 18 (PGDG), btrfs tools, psycopg, docker
sh_vm bash -c 'test -x /usr/lib/postgresql/18/bin/postgres && command -v mkfs.btrfs && command -v compsize && python3 -c "import psycopg" && command -v docker && docker compose version' >/dev/null 2>&1 ||
  sh_vm bash -c 'set -e
    sudo apt-get update -qq
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq postgresql-common btrfs-progs btrfs-compsize curl ca-certificates python3-psycopg docker.io docker-compose-v2
    sudo /usr/share/postgresql-common/pgdg/apt.postgresql.org.sh -y
    grep -q "^create_main_cluster = false" /etc/postgresql-common/createcluster.conf || echo "create_main_cluster = false" | sudo tee -a /etc/postgresql-common/createcluster.conf >/dev/null
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq postgresql-18 postgresql-client-18
    sudo systemctl disable --now postgresql || true' >/dev/null || { echo "VM provisioning failed" >&2; stop_vm; exit 1; }
# a dpkg run an upgrade left unfinished is finished, and dpkg must then report nothing to finish; the guest writes
# versions.txt after this, at its start, so the versions are those of the packages the run measures with
sh_vm sudo dpkg --configure -a < /dev/null >/dev/null 2>&1 || { echo "refusing to run: dpkg --configure -a failed in the VM (an apt or dpkg process may hold its lock)" >&2; stop_vm; exit 4; }
# judged by its exit status and what it prints on stdout; its stderr (and limactl's, such as an ssh warning) goes to
# the Lima log, so a warning there cannot refuse a run
AUDIT=$(sh_vm dpkg --audit < /dev/null 2>>"$LIMALOG"); ARC=$?
[ $ARC = 0 ] && [ -z "$AUDIT" ] || { echo "refusing to run: dpkg --audit in the VM reports unfinished packages (exit $ARC, $(printf '%s' "$AUDIT" | grep -c .) line(s) on stdout; stderr in $LIMALOG)" >&2; stop_vm; exit 4; }
# NTP off as well, so that nothing in the guest steps or slews its clock (the guest records any step it sees anyway:
# clock-steps.csv, README.md "Clock").
sh_vm sudo timedatectl set-ntp false || { echo "could not turn off NTP in the VM" >&2; stop_vm; exit 1; }
sh_vm bash -c 'sudo systemctl start docker &&sudo chmod 666 /var/run/docker.sock && { [ ! -d ~/.docker ] || sudo chown -R "$(id -u):$(id -g)" ~/.docker; }' || { echo "docker did not start in the VM" >&2; stop_vm; exit 1; }

# ---- copy the guest code in and hash it as synced
src_hash() { (cd "$1" && find . -type f ! -name '.DS_Store' ! -path '*/__pycache__/*' | LC_ALL=C sort | while IFS= read -r f; do shasum -a 256 "$f"; done | shasum -a 256 | cut -c1-64); }
COPYFILE_DISABLE=1 tar --no-xattrs --exclude __pycache__ --exclude .DS_Store -C "$HERE/guest" -cf - . |
  sh_vm bash -c 'rm -rf ~/mf && mkdir ~/mf && tar -xf - -C ~/mf' || { stop_vm; exit 1; }
HOST_HASH=$(src_hash "$HERE/guest")
GUEST_HASH=$(sh_vm bash -c 'cd ~/mf && find . -type f ! -path "*/__pycache__/*" | LC_ALL=C sort | while IFS= read -r f; do sha256sum "$f"; done | sha256sum | cut -c1-64')
[ "$HOST_HASH" = "$GUEST_HASH" ] || { echo "REJECTED: the code in the VM differs from the host's (source hash host ${HOST_HASH:-none}, guest ${GUEST_HASH:-none}); nothing was measured" >&2; stop_vm; exit 3; }
COMMIT=$(git -C "$HERE" rev-parse HEAD)
DIRTY=$(git -C "$HERE" status --porcelain -- . | wc -l | tr -d ' ')
[ $QUICK = 1 ] || [ "$DIRTY" = 0 ] || { echo "REJECTED: $DIRTY uncommitted change(s) in measurements/database-fork when the code was copied into the VM; nothing was measured" >&2; stop_vm; exit 3; }

if [ -n "$DUMP" ]; then
  DUMP_SHA=$(shasum -a 256 "$DUMP" | cut -c1-64); DUMP_BYTES=$(stat -f %z "$DUMP")
  GUEST_DUMP=/var/tmp/mf-dump/subject.dump    # outside the home directory, so that no user name is in its path
  sh_vm bash -c 'sudo rm -rf /var/tmp/mf-dump && sudo install -d -m 700 -o "$(id -u)" /var/tmp/mf-dump' &&
    limactl copy "$DUMP" "$VM:$GUEST_DUMP" >/dev/null || { echo "could not copy the dump into the VM" >&2; stop_vm; exit 1; }
fi

sleep_entries() { # since "YYYY-MM-DD HH:MM:SS": prints Sleep entries; exit 1 when the log could not be read
  local out; out=$(pmset -g log 2>/dev/null) || return 1
  [ -n "$out" ] || return 1
  printf '%s\n' "$out" | awk -v s="$1" '($1" "$2) >= s && $4 == "Sleep"'
}
sample() { # one line in $SAMPLES: the other mf-* machines running now (or that the listing failed) and the power source ($1: a suffix)
  local o p
  if o=$(others_running); then [ -n "$o" ] && NOT_ALONE="${NOT_ALONE:-$o}"; else o="listing failed"; LIST_FAILED=1; fi
  p=$(power_source); [ "$p" = "AC Power" ] || NOT_MAINS="${NOT_MAINS:-${p:-unreadable}}"
  echo "$(date '+%H:%M:%S') ${o:-none}; ${p:-power source unreadable}$1" >> "$SAMPLES"
}
private_hits() { # $1: a directory; prints "<file>: <pattern number>" for each private pattern in each file in it,
  # "<file>: unreadable" for a file it cannot read, and "pattern N: could not be read" for a pattern it could not learn.
  # 1 the user name (host and guest), 2 the host's LocalHostName, 3 "/Users/", 4 "/home/", 5 the host's time zone name,
  # whole or its city part alone (a zone is recorded only as a UTC offset; a UTC zone names no place and is not scanned).
  # Every file is read as text (grep -a), without regard to case, and in the C locale: in a UTF-8 one, macOS grep
  # misses a pattern after a byte that is not UTF-8 on the same line. The patterns are read once, before the file list:
  # sh_vm (limactl shell) passes its stdin into the VM, so inside the loop it would take the rest of the list.
  local hu gu hn zone city f n p
  hu=$(id -un); gu=$(sh_vm id -un < /dev/null 2>/dev/null); hn=$(scutil --get LocalHostName 2>/dev/null)
  zone=$(readlink /etc/localtime 2>/dev/null)
  { [ -n "$hu" ] && [ -n "$gu" ]; } || echo "pattern 1: could not be read"
  [ -n "$hn" ] || echo "pattern 2: could not be read"
  [ -n "$zone" ] || echo "pattern 5: could not be read"
  zone=${zone##*zoneinfo/}; city=${zone##*/}
  case $city in UTC|UCT|GMT*|Universal|Zulu) zone=; city= ;; esac
  while IFS= read -r f <&3; do
    f=${f#./}
    [ -r "$1/$f" ] || { echo "$f: unreadable"; continue; }
    n=1
    for p in "$hu|$gu" "$hn" "/Users/" "/home/" "$zone|$city"; do
      printf '%s\n' "$p" | tr '|' '\n' | grep . | LC_ALL=C grep -qaiFf - "$1/$f" && echo "$f: $n"
      n=$((n + 1))
    done
  done 3< <(cd "$1" && find . -type f | LC_ALL=C sort)
}
vm_list() { limactl list --format '{{.Name}} {{.Status}} cpus={{.CPUs}} memory={{.Memory}}'; }

mkdir -p "$RESULTS" "$REJECTED"
RC=0
for entry in ${SUBJECTS[@]+"${SUBJECTS[@]}"}; do
  NAME=${entry%%	*}; SPEC=${entry#*	}; SPEC=${SPEC/DUMPFILE/${GUEST_DUMP:-}}
  echo "== $NAME"
  START=$(date '+%Y-%m-%d %H:%M:%S'); START_Z=$(date +%z); START_S=$(date +%s)   # local time and its UTC offset
  POWER_START="$(power_source); $(power_line)"; LIST_START=$(vm_list)
  NOT_ALONE=; LIST_FAILED=0; NOT_MAINS=; NEXT_SAMPLE=0
  # shellcheck disable=SC2088  # the tilde stays quoted: the guest's shell expands it, not this one
  ARGS=(python3 "~/mf/bench.py" "~/mf-out/$NAME" "$SPEC")
  [ $QUICK = 1 ] && ARGS+=(--quick)
  [ $NONEON = 1 ] && ARGS+=(--no-neon)
  [ "${MF_TEST_GUEST_FAIL:-0}" = 1 ] && ARGS+=(--test-fail)
  CMD=$(printf '%q ' ${ARGS[@]+"${ARGS[@]}"} | sed 's/\\~/~/g')
  # no subject starts while a benchmark runs (one that cannot be ruled out counts as running); the VM is then left as
  # it is, running, with nothing more done in it
  bench_alive; [ $? = 1 ] || { echo "refusing to run $NAME: a benchmark is still running in $VM, or that could not be read; the VM is left running" >&2; exit 4; }
  BENCH_LEFT=   # none runs now: one an earlier subject left has exited, and a refusal below must not report it
  # the guest system at the start (sysguard.py), compared with the one at the end below. What an interrupted run left
  # (servers, a Neon stack whose services restart on their own) is stopped first, as bench.py's clean would stop it
  # later, so that the start records only what the run will find at its end; then every value must have been read, and
  # no apt or dpkg process, postgres server or container may run
  GS=$(sh_vm bash -c 'rm -f ~/mf-out/'"$NAME"'.sys-*.json; mkdir -p ~/mf-out && python3 ~/mf/sysguard.py clean && python3 ~/mf/sysguard.py snap ~/mf-out/'"$NAME"'.sys-start.json && python3 ~/mf/sysguard.py start ~/mf-out/'"$NAME"'.sys-start.json' < /dev/null 2>&1) ||
    { echo "refusing to run $NAME: $(printf '%s\n' "${GS:-the guest system could not be recorded}" | grep . | paste -sd ';' - | sed 's/;/; /g')" >&2; RC=4; break; }
  SAMPLES=$(mktemp "${TMPDIR:-/tmp}/mf-database-fork-samples.XXXXXX")
  # the launcher is written into the VM through stdin, so no argument passes through a second shell unquoted
  printf 'rm -rf ~/mf-out/%s; mkdir -p ~/mf-out/%s\n(%s > ~/mf-out/%s/run.log 2>&1; echo $? > ~/mf-out/%s.status) </dev/null >/dev/null 2>&1 &\n' \
    "$NAME" "$NAME" "$CMD" "$NAME" "$NAME" | sh_vm bash -c 'rm -f ~/mf-out/'"$NAME"'.status; cat > ~/mf-launch.sh || exit 1; nohup setsid bash ~/mf-launch.sh >/dev/null 2>&1 &' ||
    { echo "could not start the guest run" >&2; rm -f "$SAMPLES"; RC=1; break; }
  for _ in $(seq 12); do sh_vm test -e "mf-out/$NAME/run.log" && break; sleep 5; done
  sh_vm test -e "mf-out/$NAME/run.log" || { echo "the guest run did not start" >&2; rm -f "$SAMPLES"; RC=1; break; }
  echo "running in $VM; follow with: limactl shell $VM -- tail -f mf-out/$NAME/run.log"
  GUEST_RC=; SLEPT=; READS=0; READ_FAIL=0; LAST=; NEXT_READ=0
  while :; do
    sleep 15
    GUEST_RC=$(sh_vm cat "mf-out/$NAME.status" 2>/dev/null)
    [ -n "$GUEST_RC" ] && break
    L=$(sh_vm tail -n 1 "mf-out/$NAME/run.log" 2>/dev/null); [ "$L" != "$LAST" ] && { echo "$L"; LAST=$L; }
    NOW=$(date +%s)
    if [ "$NOW" -ge "$NEXT_SAMPLE" ]; then
      NEXT_SAMPLE=$((NOW + 30)); sample ""
    fi
    if [ "$NOW" -ge "$NEXT_READ" ]; then
      NEXT_READ=$((NOW + 60))
      if E=$(sleep_entries "$START"); then READS=$((READS + 1)); [ -n "$E" ] && { SLEPT=$E; break; }
      else READ_FAIL=1; break; fi
    fi
    [ $((NOW - START_S)) -gt $DEADLINE_S ] && { GUEST_RC=deadline; break; }
  done
  # bench.py must have exited before the guest system is recorded at the end (the next subject checks it again)
  BENCH_LEFT=
  if stop_bench; then
    for _ in $(seq 12); do sh_vm test -f "mf-out/$NAME.status" && break; sleep "$STOP_POLL_S"; done
  else BENCH_LEFT="a benchmark process still ran in the guest after INT, TERM and KILL, or that could not be read"; fi
  END="$(date '+%Y-%m-%d %H:%M:%S %z')"
  # the guest system at the end; both snapshots go into the results (sys-start.json, sys-end.json)
  SYS_BAD=
  if [ -n "$BENCH_LEFT" ]; then SYS_BAD="not compared: $BENCH_LEFT"   # in WHY as BENCH_LEFT
  else
    GS=$(sh_vm bash -c 'cd ~/mf-out && python3 ~/mf/sysguard.py snap '"$NAME"'.sys-end.json; cp '"$NAME"'.sys-start.json '"$NAME"'/sys-start.json; cp '"$NAME"'.sys-end.json '"$NAME"'/sys-end.json; python3 ~/mf/sysguard.py compare '"$NAME"'.sys-start.json '"$NAME"'.sys-end.json' < /dev/null 2>&1); GRC=$?
    [ $GRC = 0 ] || SYS_BAD=$(printf '%s\n' "$GS" | grep . | paste -sd ';' - | sed 's/;/; /g')
    [ $GRC = 0 ] || [ -n "$SYS_BAD" ] || SYS_BAD="sysguard.py failed (exit $GRC)"
  fi
  sample " (end)"
  if E=$(sleep_entries "$START"); then READS=$((READS + 1)); [ -n "$E" ] && SLEPT=$E; else READ_FAIL=1; fi
  # the copy out is accepted only when both ends of the pipe succeeded and every file arrived with the guest's hash
  STAGE=$(mktemp -d "${TMPDIR:-/tmp}/mf-database-fork.XXXXXX")
  MANIFEST=$(sh_vm bash -c 'cd mf-out/'"$NAME"' && find . -type f | LC_ALL=C sort | while IFS= read -r f; do sha256sum "$f"; done'); MRC=$?
  sh_vm tar -C "mf-out/$NAME" -cf - . | tar -xf - -C "$STAGE"; CRC=$?
  ARRIVED=$(cd "$STAGE" && find . -type f | LC_ALL=C sort | while IFS= read -r f; do shasum -a 256 "$f"; done)
  COPY_BAD=
  if [ $MRC != 0 ] || [ -z "$MANIFEST" ]; then COPY_BAD="the guest's file list could not be read (exit $MRC)"
  elif [ $CRC != 0 ]; then COPY_BAD="the copy out of the VM failed (exit $CRC)"
  elif [ "$MANIFEST" != "$ARRIVED" ]; then COPY_BAD="the files that arrived differ from the guest's ($(printf '%s\n' "$MANIFEST" | wc -l | tr -d ' ') written, $(printf '%s\n' "$ARRIVED" | grep -c .) arrived, $(printf '%s\n' "$MANIFEST" "$ARRIVED" | sort | uniq -u | awk '{print $2}' | sort -u | wc -l | tr -d ' ') differ)"; fi
  if [ -f "$STAGE/clock-steps.csv" ]; then STEPS=$(($(wc -l < "$STAGE/clock-steps.csv") - 1)); else STEPS=; fi
  # the run's own count (bench.py's record_oom_kills); its check fails a run without one, so this line only reports it
  OOMS=$(awk -F, '$3 == "run" && $6 == "oom_kills" { print $7 }' "$STAGE/raw.csv" 2>/dev/null)
  {
    echo "subject: $NAME"
    echo "start: $START $START_Z"
    echo "end: $END"
    echo "commit: $COMMIT"
    echo "uncommitted changes in measurements/database-fork: $DIRTY"
    echo "source hash (sha256 over sha256 of every synced guest file): $HOST_HASH"
    echo "guest command: bench.py $([ $QUICK = 1 ] && echo '--quick ')$([ $NONEON = 1 ] && echo '--no-neon ')${SPEC%%:*}:$NAME"
    [ -n "$DUMP" ] && [ "$NAME" = dump ] && echo "dump file: $DUMP_BYTES bytes, sha256 $DUMP_SHA"
    echo "host: $(sw_vers -productName) $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string), $(limactl --version)"
    echo "power source at start: $POWER_START"
    echo "power source at end: $(power_source); $(power_line)"
    echo "power source sampled with each machine sample (vm-samples.txt): $([ -n "$NOT_MAINS" ] && echo "not mains at least once ($NOT_MAINS)" || echo 'AC Power throughout')"
    echo "Lima plain mode (no guest agent to step the guest clock): $PLAIN"
    echo "limactl list at start:"; printf '%s\n' "$LIST_START" | sed 's/^/  /'
    echo "limactl list at end:"; vm_list | sed 's/^/  /'
    echo "other mf-* machines running, sampled about every 30 s and at the end ($(wc -l < "$SAMPLES" | tr -d ' ') samples, vm-samples.txt): ${NOT_ALONE:-none}$([ $LIST_FAILED = 1 ] && echo '; the listing failed at least once')"
    if [ $READ_FAIL = 1 ]; then echo "sleep log: could not be read; the run is not accepted"
    elif [ -n "$SLEPT" ]; then echo "sleep log: read $READS time(s); a Sleep entry was found after the start"
    else echo "sleep log (pmset -g log): read $READS time(s) during and after the run; no Sleep entry between start and end"; fi
    if [ -n "$STEPS" ]; then echo "guest clock steps recorded in the guest during the run (clock-steps.csv): $STEPS"
    else echo "guest clock steps: no record (clock-steps.csv missing); the run is not accepted"; fi
    echo "kernel oom-kills in the guest during the run (raw.csv, oom_kills; each one is a note in checks.txt): ${OOMS:-no record}"
    echo "copy out of the VM: ${COPY_BAD:-every file arrived with the hash the guest computed}"
    echo "guest system between start and end (sysguard.py; sys-start.json, sys-end.json): ${SYS_BAD:-unchanged (boot id, dpkg status hash, systemd units, apt and dpkg logs and stamps, snaps, no apt service journal line), no apt or dpkg process at either end}"
    echo "guest exit status: ${GUEST_RC:-none}"
  } > "$STAGE/run-info.txt"
  mv "$SAMPLES" "$STAGE/vm-samples.txt"
  WHY=
  if [ "$GUEST_RC" = deadline ]; then WHY="the deadline of $DEADLINE_S s passed"
  else [ "$GUEST_RC" = 0 ] || WHY="guest exit status ${GUEST_RC:-none} (checks: $(grep -c 'FAILED' "$STAGE/checks.txt" 2>/dev/null || echo 'not run') failures)"; fi
  [ -n "$COPY_BAD" ] && WHY="${WHY:+$WHY; }$COPY_BAD"
  [ -n "$BENCH_LEFT" ] && WHY="${WHY:+$WHY; }$BENCH_LEFT"
  [ -n "$SYS_BAD" ] && [ -z "$BENCH_LEFT" ] && WHY="${WHY:+$WHY; }the guest system changed during the run: $SYS_BAD"
  [ -n "$STEPS" ] || [ -n "$COPY_BAD" ] || WHY="${WHY:+$WHY; }the guest's clock-step record is missing"
  [ -n "$SLEPT" ] && WHY="${WHY:+$WHY; }the host slept during the run"
  [ $READ_FAIL = 1 ] && WHY="${WHY:+$WHY; }the sleep log could not be read"
  if [ $QUICK = 0 ]; then   # a full run is made alone
    [ -n "$NOT_ALONE" ] && WHY="${WHY:+$WHY; }other machines ran during the run: $NOT_ALONE"
    [ $LIST_FAILED = 1 ] && WHY="${WHY:+$WHY; }a machine listing failed during the run"
    [ -n "$NOT_MAINS" ] && WHY="${WHY:+$WHY; }the host drew from '$NOT_MAINS' during the run"
  fi
  # no private pattern or battery id may leave this script in a result; matches are named by file and pattern only
  HITS=$(private_hits "$STAGE" | paste -sd ',' - | sed 's/,/, /g')
  echo "private-pattern scan of $NAME (1 user name, 2 host name, 3 /Users/, 4 /home/, 5 time zone name): ${HITS:-no match}"
  [ -n "$HITS" ] && WHY="${WHY:+$WHY; }the private-pattern scan found ($HITS)"
  BID=$(pmset -g batt | sed -n 's/.*(id=\([0-9]*\)).*/\1/p')
  [ -n "$BID" ] && LC_ALL=C grep -rqaF -- "id=$BID" "$STAGE" && WHY="${WHY:+$WHY; }a result file contains the battery id"
  if [ -z "$WHY" ]; then
    rm -rf "${RESULTS:?}/$NAME.new"; mv "$STAGE" "$RESULTS/$NAME.new"
    rm -rf "${RESULTS:?}/$NAME"; mv "$RESULTS/$NAME.new" "$RESULTS/$NAME"; chmod 755 "$RESULTS/$NAME"
    echo "accepted: $RESULTS/$NAME"
  else
    R="$REJECTED/$(date +%Y%m%d-%H%M%S)-$NAME"; mv "$STAGE" "$R"
    echo "REJECTED ($WHY): output in $R; $RESULTS/$NAME left as it was" >&2
    RC=3
  fi
  [ -n "$SLEPT" ] || [ $READ_FAIL = 1 ] && break
done
# a benchmark that outlived INT, TERM and KILL in the last subject: as before a next subject, nothing more is done
# in the VM (no sudo, no stop), so the dump's copy stays in it
[ -z "${BENCH_LEFT:-}" ] || { echo "a benchmark is still running in $VM after the last subject, or that could not be read; the VM is left running${DUMP:+, with the copy of the dump in /var/tmp/mf-dump}" >&2; exit 4; }
[ -n "$DUMP" ] && sh_vm sudo rm -rf /var/tmp/mf-dump
stop_vm || [ "$RC" != 0 ] || RC=1
exit $RC
