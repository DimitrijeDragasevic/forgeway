#!/bin/bash
# Stand-ins for the host tools run.sh calls, for tests/fullrun.sh: limactl (with a fake
# VM whose files live in a folder), pmset, vm_stat, caffeinate, sleep, and ps, lsof, footprint and
# perl's clock for stage B's census of the host's virtual machines (../lib/vm-census.sh, which
# also reads limactl list). tests/fullrun.sh links
# this file under each tool's name; it acts by the name it was called as. A VM command
# it does not know fails with "not handled", which tests/fullrun.sh looks for.
#
# Read from the environment (set by the test, one scenario at a time):
#   FAKE            the scenario's folder: state/ and calls.log
#   FAKE_VM_DIR     the fake VM's files (default FAKE/vm); shared to model a second run
#   FAKE_VM_NAME    the VM's name in limactl list (default mf-real-app; mf-real-app-cd for
#                   stages C and D)
#   FAKE_SLICE      the slice copy (for the "slice changed during the run" scenario)
#   FAKE_VM         stopped (default), running or absent: the VM before the run
#   FAKE_LIMA       yq_fail, edit_fail or start_fail
#   FAKE_SETUP      done (default), needed, b_needed: only stage B's setup is needed,
#                   fail, or fail_b: stage B's setup fails
#   FAKE_INSTALL    reuse (default): install-needed answers current; needed: it answers
#                   needed; crash: it fails as a crash would; fail: the install fails;
#                   manifest_fail: recording the install's manifest fails
#   FAKE_NET        close_fail: closing the route fails; close_fail_later: every close
#                   after the run's first fails (the first, on a VM the run starts, is the
#                   guard's reload); open: the route check fails;
#                   open_refused: net.sh open refuses (subject data found); left_open: the
#                   route is open until the first close (a run cut off in a window);
#                   state_fail: net.sh state fails; state_odd: it prints neither state
#   FAKE_GUEST      fresh: a guest just made, as every VM limactl create makes is: the guard
#                   never written, so net.sh state answers open until the first close, and
#                   neither user its rule set names there, which close makes (net.sh users);
#                   users_fail: the same, and making them fails, so close fails
#   FAKE_GUARD      the guard an existing VM has (one of FAKE_VM stopped or running, not
#                   FAKE_GUEST): closed (default): as its last close left it, its hash in
#                   /var/lib/mf/guard.sha256; booted: with the rules lima.yaml's boot
#                   provision inserts (a VM booted since its last close). Every limactl
#                   start inserts them too, as that provision does, so every stopped VM a
#                   run starts has them. net.sh state and data are the slice's own
#                   guest/net.sh run on that table and hash (real_net)
#   FAKE_DATA      a data disk an earlier VM left, which Lima kept, not yet mounted on
#                   /data: kept: it holds a database dump; kept_empty: it holds nothing;
#                   mount_fail: mounting it fails. net.sh data, net.sh open and setup.sh
#                   mount it as theirs do, and so does the boot of an existing VM whose
#                   setup has run (setup.sh's fstab line), each recorded in state/mounts; net.sh data while the route is open (no guard
#                   loaded yet, or in a window) fails (exit 98), as does a scrub given a run
#                   (one before a window) while the disk is unmounted, since what it checks
#                   would not see it; net.sh open refuses while /data holds a dump
#                   (appdata.py's dumps)
#   FAKE_BUSY       yes: an earlier stage unit is active; late: none at the run's first
#                   look, one from the second on (another run's stage started meanwhile);
#                   fail: listing the units fails (exit 1, no output); late_fail: none at
#                   the first look, the listing fails from the second on
#   FAKE_LEFT       run_folder: an earlier run's folder is in /var/lib/mf/run (its own
#                   cleanup failed); as appdata.py does, net.sh open refuses while any run's
#                   folder but its own is there, and as mf.py does, the scrub removes them
#   FAKE_STAGE      ok (default), failed, planted, word, no_names, no_exit, foreign_exit, stray,
#                   new_name: the catalog list gains a name the sample's leak-names.txt lacks,
#                   interrupt: the stage keeps running and run.sh gets a TERM while it waits,
#                   or interrupt_twice: the same, and a second TERM during the cleanup's scrub,
#                   or interrupt_hang: the same, and the cleanup's scrub hangs for 60 s
#   FAKE_MEM        plenty (default): vm_stat counts 16384 MB free or inactive and 147 MB
#                   speculative; low: 9830 MB and 147 MB; fail: vm_stat fails;
#                   mb:F:I:S: F MB free, I MB inactive and S MB speculative (1 MB pages)
#   FAKE_VM_MEM     a running VM's memory in bytes in limactl list (default 12 GiB's); a
#                   create or edit sets it (12 GiB's when it sets .memory, else 8 GiB's)
#   FAKE_POWER      ac (default) or battery: power at the start of the run
#   FAKE_POWER_END  battery: power turns to battery while the stage runs
#   FAKE_SLEEP      yes: the power log holds a sleep during the stage
#   FAKE_SAMPLE     failed: machine samples fail; other: another machine runs;
#                   stopped: samples show the VM stopped
#   FAKE_CENSUS     quiet (default): the two other virtual machine processes use no CPU;
#                   busy: they use far more than the limit; new: a third appears once the
#                   stage starts; unfound: no process holds the running VM's disk; failed:
#                   ps fails; ended: one other VM ends once the stage starts; slow: once the
#                   stage starts, each sample's ps takes 10 s (its pid, its sleep's and its
#                   caller's go to state/run-pids, as do the sampler's sleeps; one that
#                   ran its 10 s leaves state/slow-done; on a TERM it takes 1 s more to
#                   end), and the interrupt waits until such a sample is in progress; slow_sleep: the same with the sampler's
#                   sleep between two samples taking 10 s; slow_end: the sample in
#                   progress when run.sh reads the stage's exit file ends 5 s after that
#                   read (run.sh sees the stage end only once that sample has started);
#                   hung_end: the same, 60 s after; deaf_end: the machine sample in
#                   progress then hangs 60 s and ignores TERM, so only a KILL ends it and
#                   the sampler's shell
#   FAKE_CLEANUP    scrub_fail: a scrub after the stage fails; stop_hang: stopping the VM
#                   hangs for 60 s and leaves it running; unit_stop_fail: stopping the
#                   stage unit fails while it still runs (a stage unit that has ended
#                   is gone: its stop exits 5); fault_close_fail: every close after the route
#                   fault (MF_FAULT=route_open, which deletes the guard's table) fails; fetch_fail: the VM cannot say whether a folder exists
#                   (test -d exits 2); rm_fail: removing the run's folder in the VM fails;
#                   window_scrub_fail: the first scrub of the run fails; guard_fail:
#                   net.sh state fails once aptquiet.py quiet has run (with
#                   FAKE_APT=quiet_fail, only the cleanup's)
#   FAKE_SCRUB      fail: every scrub fails
#   FAKE_DISK       none (default): limactl disk list --json lists no data disk; listed: it
#                   lists each stage's data disk, waits, and writes more, so a reader that
#                   stopped at the match would kill it with SIGPIPE; list_fail: the listing
#                   fails. Any flag but --json fails, as with Lima 2.3
#   FAKE_APT        guest/aptquiet.py: quiet_fail (quiet fails, apt_busy), busy_start (an
#                   upgrade runs at the stage's start), or the guard after the stage:
#                   rebooted, packages, postgres (the start's postmaster gone), unreadable
#   FAKE_GQ         ../lib/guest-quiet.py, run for real against its stand-in guest:
#                   unmasked (aptquiet.py quiet leaves the units unmasked), or a change
#                   the stage makes to the guest (dpkg, history, unattended, stamp,
#                   journal or invocation; ../lib/guest-quiet-standins/standin.py change)
#   FAKE_CORE       guest/corequiet.py and the core dumps, the journal's crashes kept in
#                   FAKE/state/core-journal: dump (an apport report of sleep and a
#                   systemd-coredump core of node are in the VM before the run, unreadable;
#                   the scrub, mf.py's own remove_core_dumps run against the fake VM's
#                   folder, removes them, and net.sh open refuses while they are there),
#                   remove_fail (those dumps, which cannot be removed), quiet_fail
#                   (corequiet.py quiet fails, probe_stored), check_start or check_end
#                   (corequiet.py check fails before or after the stage,
#                   pattern_not_handler), crash_install (node crashes in the install
#                   window), crash_neon (chrome crashes in the Neon setup's window),
#                   crash_gap (node crashes between the install's window and the stage),
#                   crash_stage (chrome crashes during the stage), crash_late (chrome's
#                   line is logged after the stage's count), unreadable (the journal
#                   cannot be read once the stage has run), since_fail_run (only the
#                   run's count after the stage cannot read it), since_fail_window (a
#                   window's count cannot), cursor_fail_run, cursor_fail_window or
#                   cursor_fail_stage (the cursor at the run's start, a window's open
#                   or before the stage cannot be read)
#
# Left in FAKE/state for the test: profile-at-install and profile-at-stage, the profile
# folder's entries when the install unit and the stage unit start.
set -uo pipefail
me=$(basename "$0")
st=$FAKE/state
VMD=${FAKE_VM_DIR:-$FAKE/vm}
mkdir -p "$st" "$VMD"
# perl: the census's clock (vm-census.sh reads the time with perl's Time::HiRes) moves
# 30 s per reading from the first, as the sampler's sleep 30 would, so a fake run of a
# second still spans intervals the census can judge; any other perl is the real one.
if [[ $me == perl ]]; then
  [[ $* == *Time::HiRes* ]] || exec /usr/bin/perl "$@"
  t=$(cat "$st/census-clock" 2>/dev/null || /bin/date +%s); echo $((t + 30)) > "$st/census-clock"
  echo "$t.000"; exit 0
fi
echo "$me $*" >> "$FAKE/calls.log"

# The first call of a run (caffeinate) sets the VM up as the scenario says.
if [[ ! -e $st/init ]]; then
  touch "$st/init"
  case ${FAKE_VM:-stopped} in
    stopped) echo Stopped > "$st/vm-status" ;;
    running) echo Running > "$st/vm-status" ;;
  esac
  # The Neon setup's marker is keyed by run.sh (neon_key), so a run sets Neon up once.
  case ${FAKE_SETUP:-done} in
    done) mkdir -p "$VMD/var/lib/mf"; touch "$VMD/var/lib/mf/setup-v2" "$VMD/var/lib/mf/setup-b-v4" ;;
    b_needed) mkdir -p "$VMD/var/lib/mf"; touch "$VMD/var/lib/mf/setup-v2" ;;
  esac
  if [[ ${FAKE_LEFT:-} == run_folder ]]; then
    mkdir -p "$VMD/var/lib/mf/run/an-earlier-run"; echo "phase restore" > "$VMD/var/lib/mf/run/an-earlier-run/stdout"
  fi
  [[ -z ${FAKE_GUEST:-} ]] || touch "$st/no-users"
  if [[ ${FAKE_CORE:-} == dump || ${FAKE_CORE:-} == remove_fail ]]; then
    mkdir -p "$VMD/var/crash" "$VMD/var/lib/systemd/coredump"
    echo memory > "$VMD/var/crash/_usr_bin_sleep.0.crash"
    echo memory > "$VMD/var/lib/systemd/coredump/core.node.1001.0123456789abcdef0123456789abcdef.4242.1764500000000000.zst"
    TZ=UTC touch -t 202511291000 "$VMD/var/crash/_usr_bin_sleep.0.crash"
    TZ=UTC touch -t 202511301130 "$VMD"/var/lib/systemd/coredump/core.node.*
    chmod 000 "$VMD/var/crash/_usr_bin_sleep.0.crash" "$VMD"/var/lib/systemd/coredump/core.node.*
  fi
  if [[ -n ${FAKE_DATA:-} ]]; then
    mkdir -p "$st/disk"; touch "$st/unmounted"
    [[ $FAKE_DATA != kept ]] || { mkdir -p "$st/disk/dumps"; echo dump > "$st/disk/dumps/app.dump"; }
  fi
fi

# A VM path in the fake VM's folder; also maps the paths inside a shell string.
map() { local s=$1 p; for p in /data /opt/mf /var/lib/mf /var/log; do s=${s//$p/$VMD$p}; done; printf '%s' "$s"; }
power() { if [[ -e $st/power-battery ]]; then echo battery; else echo "${FAKE_POWER:-ac}"; fi; }
# The shared helper's stand-in guest in the fake VM's folder, its units not masked until
# aptquiet.py quiet masks them; its systemctl, journalctl and dpkg first on PATH.
gq_env() {
  local s=$FAKE_SLICE/../lib/guest-quiet-standins
  export MF_GUEST_QUIET_ROOT=$VMD/guest-quiet PATH="$s:$PATH"
  [[ -d $MF_GUEST_QUIET_ROOT ]] || python3 -I "$s/standin.py" make-guest
}
status() { cat "$st/vm-status" 2>/dev/null; }
# The guard's table, present while it is loaded, and the hash net.sh close writes of it.
# Its text is a stand-in; only its hash is read.
TABLE=$VMD/nft-mfguard GSUM=$VMD/var/lib/mf/guard.sha256
guard_sum() { grep -v -E 'packets [0-9]+ bytes [0-9]+' "$TABLE" | shasum -a 256 | cut -c1-64; }   # net.sh guard_hash
guard_load() {   # as net.sh close loads it
  mkdir -p "${GSUM%/*}"
  printf 'table inet mfguard {\n\tchain input {\n\t\ttype filter hook input priority 0; policy drop;\n\t}\n}\n' > "$TABLE"
  guard_sum > "$GSUM"
}
guard_boot() {   # lima.yaml's boot provision: each rule it inserts into a loaded guard, read from it
  [[ -e $TABLE ]] || return 0
  local rules
  rules=$(sed -n 's/^ *nft insert rule inet mfguard //p' "$FAKE_SLICE/lima.yaml")
  [[ -n $rules ]] || { echo "fake-host: lima.yaml inserts no rule into the guard" >&2; exit 96; }
  printf '%s\n' "$rules" >> "$TABLE"
}
# real_net ARG...: the slice's guest/net.sh, its hash read from the fake VM, nft listing
# the fake's table, and blkid finding no data disk (the fake mounts it: mount_data).
real_net() {
  local d=$st/net
  if [[ ! -e $d/net.sh ]]; then
    mkdir -p "$d/bin"
    sed "s#^SUM=/var/lib/mf/#SUM=$VMD/var/lib/mf/#" "$FAKE_SLICE/guest/net.sh" > "$d/net.sh"
    grep -q "^SUM=$VMD/" "$d/net.sh" || { echo "fake-host: net.sh's SUM is not handled" >&2; exit 96; }
    printf '#!/bin/bash\n[ "$*" = "list table inet mfguard" ] && [ -e "%s" ] && exec cat "%s"\nexit 1\n' "$TABLE" "$TABLE" > "$d/bin/nft"
    printf '#!/bin/bash\nexec shasum -a 256\n' > "$d/bin/sha256sum"
    printf '#!/bin/bash\nexit 2\n' > "$d/bin/blkid"
    chmod +x "$d"/bin/*
  fi
  PATH="$d/bin:/usr/bin:/bin" /bin/bash "$d/net.sh" "$@"
}
# An existing VM's guard, set up once per run as the scenario says (FAKE_GUARD); a VM a
# run left open (FAKE_NET=left_open) has none loaded, though its last close wrote a hash.
if [[ ! -e $st/guard-init ]]; then
  touch "$st/guard-init"
  if [[ ${FAKE_VM:-stopped} != absent && -z ${FAKE_GUEST:-} && ! -e $GSUM ]]; then
    guard_load
    [[ ${FAKE_NET:-} != left_open ]] || rm -f "$TABLE"
  fi
  [[ ${FAKE_GUARD:-closed} != booted || $(status) != Running ]] || guard_boot
fi
# The kept data disk (FAKE_DATA) mounted on the fake VM's /data, as mount does; each
# mount's caller (boot, or the guest's own) is added to state/mounts.
mount_data() {
  [[ -e $st/unmounted ]] || return 0
  [[ ${FAKE_DATA:-} != mount_fail ]] || { echo "mount: /data: wrong fs type" >&2; return 1; }
  mkdir -p "$VMD/data"; cp -R "$st/disk/." "$VMD/data/"; rm -f "$st/unmounted"
  echo "${1:-guest}" >> "$st/mounts"
}
# The route as the guest has it, the fake's own reading: closed only with the guard loaded
# as close left it. So it is open in a window (from net.sh open, which removes the guard,
# to the next close), after the route fault (MF_FAULT=route_open), before the first close on a guest just made (FAKE_GUEST) or one a
# run left open (FAKE_NET=left_open), and on a VM booted since its last close.
route() {
  if [[ -e $TABLE && $(guard_sum) == "$(cat "$GSUM" 2>/dev/null)" ]]; then echo closed; else echo open; fi
}
# The census's VM processes now: the run's VM (101) while it runs and two others (102, 103);
# once the stage has started, FAKE_CENSUS=new adds a third other (104) and FAKE_CENSUS=ended
# drops 103.
vm_pids() {
  local pids='102 103'
  [[ $(status) != Running ]] || pids="101 $pids"
  if [[ -e $st/stage-time ]]; then
    [[ ${FAKE_CENSUS:-} != new ]] || pids="$pids 104"
    [[ ${FAKE_CENSUS:-} != ended ]] || pids=${pids/ 103/}
  fi
  echo "$pids"
}

case $me in
  caffeinate)
    [[ $1 == -i ]] && shift
    exec /bin/bash "$@" ;;
  sleep)
    # The interrupt scenario: run.sh's own wait for the stage (sleep 10, called from
    # run.sh's shell) sends that shell a TERM, as a Ctrl-C or a kill would.
    if [[ $1 == 10 && -e $st/interrupt ]]; then
      if [[ ${FAKE_CENSUS:-} == slow* ]]; then
        for _ in $(seq 1 100); do [[ -e $st/slow-now ]] && break; /bin/sleep 0.05; done
      fi
      rm -f "$st/interrupt"; kill -TERM "$PPID"
    fi
    # slow_end, hung_end and deaf_end: the stage is seen to end only once a slow sample is in progress.
    if [[ $1 == 10 && ${FAKE_CENSUS:-} == *_end ]]; then
      for _ in $(seq 1 200); do [[ -e $st/slow-now ]] && break; /bin/sleep 0.05; done
    fi
    if [[ $1 == 30 && ${FAKE_CENSUS:-} == slow* ]]; then   # the sampler's sleep
      echo "$$" >> "$st/run-pids"
      if [[ $FAKE_CENSUS == slow_sleep && -e $st/stage-time ]]; then
        touch "$st/slow-now"; /bin/sleep 10; touch "$st/slow-done"; rm -f "$st/slow-now"; exit 0
      fi
    fi
    exec /bin/sleep 0.2 ;;
  pmset)
    case "$*" in
      "-g batt")
        if [[ $(power) == ac ]]; then echo "Now drawing from 'AC Power'"; else echo "Now drawing from 'Battery Power'"; fi ;;
      "-g log")
        if [[ ${FAKE_SLEEP:-} == yes && -e $st/stage-time ]]; then
          printf '%s +0000 Sleep                \tEntering Sleep state\n' "$(cat "$st/stage-time")"
        fi ;;
      *) echo "fake-host: pmset $* is not handled" >&2; exit 97 ;;
    esac
    exit 0 ;;
  vm_stat)
    [[ $# == 0 ]] || { echo "fake-host: vm_stat $* is not handled" >&2; exit 97; }
    page=16384 spec=9000
    case ${FAKE_MEM:-plenty} in
      plenty) free=500000 inactive=500000 ;;
      low) free=300000 inactive=300000 ;;
      fail) exit 1 ;;
      mb:*:*:*) page=1000000; IFS=: read -r _ free inactive spec <<<"$FAKE_MEM" ;;
      *) echo "fake-host: FAKE_MEM=$FAKE_MEM is not handled" >&2; exit 97 ;;
    esac
    echo "Mach Virtual Memory Statistics: (page size of $page bytes)"
    printf '%-41s %10d.\n' "Pages free:" "$free" "Pages active:" 700000 "Pages inactive:" "$inactive" "Pages speculative:" "$spec"
    exit 0 ;;
  lsof)
    # lsof -t DISK: the running VM's process (101) holds its disk open; with
    # FAKE_CENSUS=unfound none does. lsof exits 1 when none does, as the real one does.
    [[ $1 == -t && $# == 2 ]] || { echo "fake-host: lsof $* is not handled" >&2; exit 97; }
    [[ ${FAKE_CENSUS:-} != unfound && $(status) == Running && $2 == */"$(cat "$st/vm-name" 2>/dev/null)"/disk ]] || exit 1
    echo 101; exit 0 ;;
  ps)
    # The census's ps -A: launchd, the run's VM's process (101) while the VM runs, and two
    # others (102, 103). Each call (one per sample, 30 s apart on the census's clock) adds
    # 1 s of CPU time to the run's VM, and with FAKE_CENSUS=busy 6 s to each other one:
    # the two together use 0.4 of a core, over the 0.25 limit. Once the stage has started,
    # FAKE_CENSUS=new adds a third other (104) and FAKE_CENSUS=ended drops 103.
    [[ $* == "-A -o pid= -o lstart= -o time= -o rss= -o comm=" ]] || { echo "fake-host: ps $* is not handled" >&2; exit 97; }
    [[ ${FAKE_CENSUS:-} != failed ]] || exit 1
    if [[ ${FAKE_CENSUS:-} == slow && -e $st/stage-time ]]; then
      # A TERM finds it winding down for 1 s after it has closed its output, as a command
      # may: it outlives the sampler's shell, and only a wait for the whole group sees it.
      /bin/sleep 10 & echo "$$ $! $PPID" >> "$st/run-pids"
      trap 'exec >/dev/null 2>&1; /bin/sleep 1; exit 143' TERM
      touch "$st/slow-now"; wait $!; touch "$st/slow-done"; rm -f "$st/slow-now"
    fi
    # The sample in progress when the stage ends (*_end): it starts before run.sh reads the
    # stage's exit file and ends 5 s (slow_end) or 60 s (hung_end) after, so the end of the
    # run finds it running whatever the host's speed. A TERM ends it as slow's does.
    if [[ ${FAKE_CENSUS:-} == slow_end || ${FAKE_CENSUS:-} == hung_end ]] \
        && [[ -e $st/stage-time && ! -e $st/exit-read ]]; then
      trap 'exec >/dev/null 2>&1; /bin/sleep 1; exit 143' TERM
      touch "$st/slow-now"
      for _ in $(seq 1 600); do
        [[ ! -e $st/exit-read ]] || break
        /bin/sleep 0.1 & wait $!
      done
      if [[ $FAKE_CENSUS == hung_end ]]; then /bin/sleep 60 & else /bin/sleep 5 & fi
      echo "$$ $! $PPID" >> "$st/run-pids"
      wait $!; touch "$st/slow-done"; rm -f "$st/slow-now"
    fi
    n=$(($(cat "$st/ps-calls" 2>/dev/null || echo 0) + 1)); echo "$n" > "$st/ps-calls"
    vmx=/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/com.apple.Virtualization.VirtualMachine
    echo "    1 Fri Nov 13 09:00:00 2026      1:02.03   1024 /sbin/launchd"
    # Each VM's resident memory is 600 MiB, three times its footprint (below), as macOS
    # counts a page once per mapping.
    for p in $(vm_pids); do
      cpu=0
      if [[ $p == 101 ]]; then cpu=$n; elif [[ ${FAKE_CENSUS:-} == busy ]]; then cpu=$((n * 6)); fi
      printf '%5d Fri Nov 13 15:51:%02d 2026 %d:%02d.00 %6d %s\n' "$p" "$((p % 60))" "$((cpu / 60))" "$((cpu % 60))" 614400 "$vmx"
    done
    exit 0 ;;
  footprint)
    # The census's footprint -f bytes --noCategories -p P...: of the VMs ps lists now, a block
    # for each one asked for, as footprint prints it, with a footprint of 200 MiB in bytes.
    [[ "$1 $2 $3" == "-f bytes --noCategories" ]] || { echo "fake-host: footprint $* is not handled" >&2; exit 97; }
    shift 3; want=' '
    while (($# >= 2)) && [[ $1 == -p ]]; do want+="$2 "; shift 2; done
    (($# == 0)) || { echo "fake-host: footprint $* is not handled" >&2; exit 97; }
    for p in $(vm_pids); do
      [[ $want != *" $p "* ]] || printf 'com.apple.Virtualization.VirtualMachine [%s]: 64-bit    Footprint: 209715200 B (16384 bytes per page)\n\nAuxiliary data:\n    phys_footprint: 209715200 B\n\n' "$p"
    done
    exit 0 ;;
  limactl) ;;
  *) echo "fake-host: $me is not handled" >&2; exit 97 ;;
esac

case $1 in
  --version) echo "limactl version 2.3.0"; exit 0 ;;
  list)
    if [[ $3 == '{{.Name}}|{{.Status}}|{{.Dir}}' ]]; then
      # The census's list: the run's VM, in LIMA_HOME, once it exists.
      vm=$(cat "$st/vm-name" 2>/dev/null || echo mf-real-app)
      [[ -z $(status) ]] || echo "$vm|$(status)|${LIMA_HOME:-$HOME/.lima}/$vm"
    elif [[ $3 == *'{{.Name}}'* ]]; then
      # FAKE_CENSUS=deaf_end: the machine sample in progress when run.sh reads the stage's
      # exit file ignores TERM, as its sleep does (it inherits that), and ends 60 s after
      # that read: only end_group's KILL ends it, and the sampler's shell waiting for it.
      if [[ ${FAKE_CENSUS:-} == deaf_end && $3 == '{{.Name}}={{.Status}}' ]] \
          && [[ -e $st/stage-time && ! -e $st/exit-read ]]; then
        trap '' TERM
        touch "$st/slow-now"
        for _ in $(seq 1 600); do
          [[ ! -e $st/exit-read ]] || break
          /bin/sleep 0.1 & wait $!
        done
        /bin/sleep 60 & echo "$$ $! $PPID" >> "$st/run-pids"
        wait $!; touch "$st/slow-done"; rm -f "$st/slow-now"
      fi
      [[ ${FAKE_SAMPLE:-} != failed ]] || exit 1
      vm=${FAKE_VM_NAME:-$(cat "$st/vm-name" 2>/dev/null || echo mf-real-app)}
      if [[ ${FAKE_SAMPLE:-} == stopped ]]; then echo "$vm=Stopped"; else echo "$vm=$(status)"; fi
      [[ ${FAKE_SAMPLE:-} != other ]] || echo "mf-database-fork=Running"
    elif [[ $3 == '{{.Memory}}' ]]; then
      cat "$st/vm-memory" 2>/dev/null || echo "${FAKE_VM_MEM:-12884901888}"
    else
      echo "$4" > "$st/vm-name"   # list --format '{{.Status}}' VM: the run's VM
      status
    fi
    exit 0 ;;
  disk)
    [[ $2 == list ]] || exit 0   # disk create
    # as Lima 2.3's disk list: --json is its only flag, one JSON object per disk
    [[ $# == 3 && $3 == --json ]] || { echo "unknown flag: $3" >&2; exit 1; }
    case ${FAKE_DISK:-none} in
      listed) printf '{"name":"%s","format":"raw"}\n' mf-real-app-data mf-real-app-b-data mf-real-app-cd-data
              /bin/sleep 0.3
              for i in $(seq 1 2000); do echo "{\"name\":\"other-disk-$i\",\"format\":\"raw\"}"; done ;;
      list_fail) exit 1 ;;
    esac
    exit 0 ;;
  create | edit)
    # a VM just made: a fresh guest (FAKE_GUEST=fresh above)
    [[ $1 == create ]] && echo Stopped > "$st/vm-status" && touch "$st/no-users" "$st/created" && rm -f "$TABLE" "$GSUM"
    [[ $1 == edit && ${FAKE_LIMA:-} == edit_fail ]] && exit 1
    if [[ $* == *' | .memory = "12GiB"'* ]]; then echo 12884901888 > "$st/vm-memory"
    elif [[ $1 == create ]]; then echo 8589934592 > "$st/vm-memory"; fi
    exit 0 ;;
  yq) [[ ${FAKE_LIMA:-} != yq_fail ]] || exit 1; echo '[]'; exit 0 ;;
  start)
    [[ ${FAKE_LIMA:-} != start_fail ]] || exit 1; echo Running > "$st/vm-status"; guard_boot
    # setup.sh's fstab line mounts the data disk at boot, under the booted guard, on a VM
    # whose setup has run (a VM just made has no such line, whatever its markers say).
    if [[ -e $VMD/var/lib/mf/setup-v2 && ! -e $st/created && ${FAKE_DATA:-} != mount_fail ]]; then mount_data boot; fi
    exit 0 ;;
  stop) [[ ${FAKE_CLEANUP:-} != stop_hang ]] || exec /bin/sleep 60; echo Stopped > "$st/vm-status"; exit 0 ;;
  shell) ;;
  *) echo "fake-host: limactl $1 is not handled" >&2; exit 97 ;;
esac

# limactl shell --workdir / VM -- COMMAND...
shift 4; [[ ${1:-} == -- ]] && shift
[[ $(status) == Running ]] || { echo "fake-host: the VM is not running" >&2; exit 98; }
[[ $1 == sudo ]] && shift
cmd=$1; shift

# The stage unit: writes what mf.py stage-a (or stage_b.py stage-b, or stage_cd.py
# stage-c or stage-d) leaves behind; stages C and D also leave a recording, the server's,
# a browser command's and the database's output and the page list in the run's bulk
# folder, which only the VM's scrub removes. The planted catalog name is put together
# here, so that no slice file holds it and the tree scan stays clean.
stage() {
  local line=$1 vr=$2 name run mode rc=0 out priv n planted=qzx letter
  local re='stage-([abcd]) /data/profile/([a-z0-9-]+) (full|quick) ([0-9a-z-]+)'
  planted+=gadget; planted+=_ledger
  [[ $line =~ $re ]] || { echo "fake-host: stage line not understood" >&2; exit 96; }
  letter=$(tr '[:lower:]' '[:upper:]' <<<"${BASH_REMATCH[1]}")
  name=${BASH_REMATCH[2]} mode=${BASH_REMATCH[3]} run=${BASH_REMATCH[4]}
  out=$VMD/data/out/$name/$run priv=$VMD/data/private/$name/$run vr=$(map "$vr")
  ls "$VMD/data/profile/$name" > "$st/profile-at-stage"
  mkdir -p "$out" "$priv/names" "$vr"
  echo "$letter" > "$st/stage-letter"
  if [[ $letter == C || $letter == D ]]; then
    mkdir -p "$priv.bulk/har/A"; echo '{}' > "$priv.bulk/har/A/r1.har"; echo 'listening' > "$priv.bulk/server-001.log"
    echo 'done' > "$priv.bulk/node-discover.log"; echo '[]' > "$priv.bulk/pages.json"; echo 'ready' > "$priv.bulk/postgres.log"
  fi
  date '+%Y-%m-%d %H:%M:%S' > "$st/stage-time"
  [[ ${FAKE_CORE:-} != crash_stage ]] || echo "program chrome" >> "$st/core-journal"
  case ${FAKE_GQ:-} in
    ''|unmasked) ;;
    *) (gq_env; python3 -I "$FAKE_SLICE/../lib/guest-quiet-standins/standin.py" change "$FAKE_GQ") ;;
  esac
  [[ ${FAKE_POWER_END:-} != battery ]] || touch "$st/power-battery"
  echo "PASS run_completed mode=$mode" > "$out/checks.txt"
  echo "Stage $letter, $mode run: every check passed." > "$out/summary.md"
  case ${FAKE_STAGE:-ok} in
    failed) rc=1 ;;
    planted) echo "a table named $planted" >> "$out/summary.md" ;;
    word) echo "a zeppelin" >> "$out/summary.md" ;;
    stray) touch "$FAKE_SLICE/stray" ;;
  esac
  if [[ ${FAKE_STAGE:-ok} != no_names ]]; then
    # The sample's lists are those of its leak-names.txt, as a run of the unchanged
    # sample writes them; another profile's (even with a copy of that file, as the
    # variants of tests/faults.sh have) are a catalog name and a path segment.
    if [[ $name == sample ]]; then
      # shellcheck source=../lib.sh
      . "$FAKE_SLICE/lib.sh"
      for n in $NAMES_LISTS; do decode_names "$VMD/data/profile/$name/leak-names.txt" "$n" > "$priv/names/$n.txt"; done
      [[ ${FAKE_STAGE:-ok} != planted ]] || echo "$planted" >> "$priv/names/catalog.txt"
    else
      echo "$planted" > "$priv/names/catalog.txt"
      echo api > "$priv/names/profile.txt"
      : > "$priv/names/private.txt"; : > "$priv/names/allow.txt"
    fi
    # A schema that gained a name the sample's leak-names.txt does not have yet.
    if [[ ${FAKE_STAGE:-ok} == new_name ]]; then n=qzx; n+=fresh; echo "$n" >> "$priv/names/catalog.txt"; fi
    for n in catalog profile private allow; do
      echo "$n.txt $(grep -c '' "$priv/names/$n.txt") $(shasum -a 256 "$priv/names/$n.txt" | cut -c1-64)"
    done > "$priv/names/manifest.txt"
  fi
  printf '10:00:00 phase restore\n10:00:01 check PASS run_completed\n' > "$vr/stdout"
  case ${FAKE_STAGE:-ok} in
    no_exit) ;;
    interrupt) touch "$st/interrupt" "$st/stage-active" ;;
    interrupt_twice) touch "$st/interrupt" "$st/stage-active" "$st/second-signal" ;;
    interrupt_hang) touch "$st/interrupt" "$st/stage-active" "$st/hang-scrub" ;;
    foreign_exit) echo "another-run 0" > "$vr/exit" ;;
    *) echo "$run $rc" > "$vr/exit" ;;
  esac
}

case $cmd in
  mkdir|chmod|rm|test|cat|tail|tee)
    [[ ${FAKE_CLEANUP:-} != fetch_fail || $cmd != test || $1 != -d ]] || exit 2
    [[ ${FAKE_CLEANUP:-} != rm_fail || $cmd != rm || ${*: -1} != /var/lib/mf/run/* ]] || exit 1
    args=(); for a in "$@"; do args+=("$(map "$a")"); done
    [[ $cmd != cat || ${*: -1} != /var/lib/mf/run/*/exit ]] || touch "$st/exit-read"   # for FAKE_CENSUS=*_end
    "$cmd" "${args[@]}" ;;
  tar)
    dir='' x=0
    while (($#)); do case $1 in -C) dir=$2; shift ;; -xf) x=1 ;; esac; shift; done
    if ((x)); then mkdir -p "$(map "$dir")"; tar -C "$(map "$dir")" -xf -; else tar -C "$(map "$dir")" -cf - .; fi ;;
  sh)
    [[ $1 == -c ]] || exit 97
    sh -c "$(map "$2")" ;;
  python3)
    # ../lib/guest-quiet.py on standard input: run for real against the shared helper's
    # stand-in guest (../lib/guest-quiet-standins) in the fake VM's folder; aptquiet.py
    # quiet below masks its units, as the real one does.
    if [[ $1 == -I && $2 == -B && $3 == - ]]; then
      gq_env
      exec python3 "$@"
    fi
    if [[ $2 == */corequiet.py ]]; then
      # quiet: apport masked, the handler set and the probe logged once (the journal's
      # first line); or (FAKE_CORE=quiet_fail) the probe's crash stored. check: the
      # handler's pattern and no systemd-coredump. cursor: the journal's line count;
      # since: the crashes after it, refused for a cursor run.sh did not pass whole.
      cj=$st/core-journal n=0
      [[ ! -e $cj ]] || n=$(wc -l < "$cj" | tr -d ' ')
      case $3 in
        quiet)
          touch "$st/core-quiet-ran"
          echo "program sleep" >> "$cj"
          echo "cores: apport units masked 5 of 5, handler set 1, probe logged 1, probe stored 0"
          [[ ${FAKE_CORE:-} != quiet_fail ]] || { echo probe_stored; exit 1; }
          exit 0 ;;
        check)
          if [[ (${FAKE_CORE:-} == check_start && ! -e $st/stage-time) || (${FAKE_CORE:-} == check_end && -e $st/stage-time) ]]; then
            printf 'cores: handler set 0, systemd-coredump absent\npattern_not_handler\n'; exit 1
          fi
          echo "cores: handler set 1, systemd-coredump absent"; exit 0 ;;
        cursor)
          # The run's cursor is the first; the windows' come before the route check
          # (net.sh check) that precedes the stage's.
          case ${FAKE_CORE:-} in
            cursor_fail_run) [[ -e $st/run-cursor ]] || exit 1 ;;
            cursor_fail_window) [[ ! -e $st/run-cursor || -e $st/net-checked ]] || exit 1 ;;
            cursor_fail_stage) [[ ! -e $st/net-checked ]] || exit 1 ;;
          esac
          touch "$st/run-cursor"
          echo "s=fake;i=$n"; exit 0 ;;
        since)
          [[ $4 =~ ^s=fake\;i=([0-9]+)$ ]] || { echo "fake-host: corequiet.py since got another cursor" >&2; exit 97; }
          # After the stage: the stage's count first, then the run's.
          after=0
          if [[ -e $st/stage-time ]]; then echo x >> "$st/since-after"; after=$(wc -l < "$st/since-after" | tr -d ' '); fi
          case ${FAKE_CORE:-} in
            unreadable) ((after == 0)) || exit 1 ;;
            since_fail_window) ((after > 0)) || exit 1 ;;
            since_fail_run) ((after != 2)) || exit 1 ;;
          esac
          echo "cores $((n - BASH_REMATCH[1]))"
          [[ ! -e $cj ]] || tail -n "+$((BASH_REMATCH[1] + 1))" "$cj"
          # A crash whose handler logs its line only after the stage's count.
          [[ ${FAKE_CORE:-} != crash_late || $after != 1 ]] || echo "program chrome" >> "$cj"
          exit 0 ;;
        *) echo "fake-host: corequiet.py $3 is not handled" >&2; exit 97 ;;
      esac
    fi
    if [[ $2 == */aptquiet.py ]]; then
      # quiet: masked and quiet, or (FAKE_APT=quiet_fail) an upgrade that outlasts the
      # wait. guard: the guest's state; before the stage ran, an upgrade running
      # (FAKE_APT=busy_start), after it, another boot (rebooted), another dpkg status
      # (packages), the start's postmaster gone (postgres) or nothing read (unreadable).
      if [[ $3 == quiet ]]; then
        touch "$st/quiet-ran"
        echo "upgrades: units masked 3 of 3, waited 0 s, dpkg finished 0"
        [[ ${FAKE_APT:-} != quiet_fail ]] || { echo apt_busy; exit 1; }
        if [[ ${FAKE_GQ:-} != unmasked ]]; then
          gq_env
          systemctl mask apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service > /dev/null || exit 1
        fi
        exit 0
      fi
      [[ $3 == guard ]] || { echo "fake-host: aptquiet.py $3 is not handled" >&2; exit 97; }
      boot=0f8e6a52-3d1c-4b7a-9e2f-5c4d3b2a1f00 dpkg=$(printf '%064d' 1) apt=0 pg=postgres\ 300:777
      if [[ -e $st/stage-time ]]; then
        case ${FAKE_APT:-} in
          rebooted) boot=1a2b3c4d-0000-4000-8000-000000000000 ;;
          packages) dpkg=$(printf '%064d' 2) ;;
          postgres) pg='' ;;
          unreadable) exit 1 ;;
        esac
      else
        [[ ${FAKE_APT:-} != busy_start ]] || apt=1
      fi
      printf 'boot %s\ndpkg %s\napt %s\n%s' "$boot" "$dpkg" "$apt" "${pg:+$pg$'\n'}"
      exit 0
    fi
    case $3 in
      scrub)
        # The second interrupt: the scrub after the stage (the cleanup's) sends run.sh a
        # TERM. The cleanup runs it under a time limit, so run.sh is its grandparent.
        if [[ -e $st/second-signal ]]; then
          rm -f "$st/second-signal"
          # The real ps: ps on PATH is the census's stand-in.
          p=$PPID; [[ $(/bin/ps -o comm= -p "$p") != *perl* ]] || p=$(/bin/ps -o ppid= -p "$p" | tr -d ' ')
          kill -TERM "$p"
        fi
        # A cleanup's scrub that hangs, until its time limit ends it.
        if [[ -e $st/hang-scrub ]]; then rm -f "$st/hang-scrub"; exec /bin/sleep 60; fi
        [[ ${FAKE_CLEANUP:-} != scrub_fail || ! -e $st/stage-time ]] || exit 1
        [[ ${FAKE_SCRUB:-} != fail ]] || exit 1
        # The class guard: a scrub before a window that reads /data while the kept disk is
        # not mounted on it would miss what that disk holds.
        if [[ -n ${4:-} && -e $st/unmounted ]]; then
          echo "fake-host: a scrub ran before the kept data disk was mounted on /data" >&2; exit 98
        fi
        if [[ ${FAKE_CLEANUP:-} == window_scrub_fail && ! -e $st/scrub-failed ]]; then
          touch "$st/scrub-failed"; exit 1
        fi
        # As mf.py's: every run's folder goes but that of the run it is given.
        for d in "$VMD"/var/lib/mf/run/*; do [[ ! -e $d || ${d##*/} == "${4:-}" ]] || rm -rf "$d"; done
        # The core dumps: mf.py's own removal, against the fake VM's folder.
        python3 -I - "$FAKE_SLICE/guest" "$VMD" "${FAKE_CORE:-}" <<'PY' || exit 1
import sys
sys.path.insert(0, sys.argv[1])
import appdata, mf
appdata.ROOT = sys.argv[2]
if sys.argv[3] == "remove_fail":
    def refuse(p):
        raise PermissionError(13, "Permission denied", p)
    mf.os.unlink = refuse
mf.remove_core_dumps()
PY
        echo "$(date +%H:%M:%S) scrub installs: checked 0, removed with no manifest 0, removed as changed 0, kept 0"
        exit 0 ;;
      uninstall) rm -rf "$VMD/data/app/$(basename "$4")"; exit 0 ;;
      manifest) [[ ${FAKE_INSTALL:-} != manifest_fail ]] || exit 1; exit 0 ;;
      install-needed)   # 10 needed, 11 current, as mf.py answers
        case ${FAKE_INSTALL:-reuse} in
          reuse) exit 11 ;;
          crash) echo "fake-host: install-needed crashed" >&2; exit 1 ;;
          *) exit 10 ;;
        esac ;;
      *) echo "fake-host: mf.py $3 is not handled" >&2; exit 97 ;;
    esac ;;
  bash)
    if [[ $1 == -c ]]; then   # setup, the route fault and its repair
      if [[ $2 == *setup.sh* ]]; then
        mount_data || exit 1   # setup.sh mounts the disk labelled mfdata on /data
        [[ ${FAKE_SETUP:-} != fail ]] || exit 1
        mkdir -p "$VMD/var/lib/mf"; touch "$VMD/var/lib/mf/setup-v2"
      fi
      if [[ $2 =~ setup-cd\.sh\ ([0-9a-f]+) ]]; then   # stages C and D: the marker names its key
        mkdir -p "$VMD/var/lib/mf"; touch "$VMD/var/lib/mf/setup-cd-${BASH_REMATCH[1]}"
        echo "${BASH_REMATCH[1]}" >> "$st/setup-cd"
      fi
      if [[ $2 == *setup-b.sh* ]]; then
        [[ $2 == *"setup-b.sh ${MF_RUN_NAME:-} "* ]] || { echo "fake-host: stage B's setup got no run" >&2; exit 95; }
        [[ ${FAKE_SETUP:-} != fail_b ]] || exit 1
        mkdir -p "$VMD/var/lib/mf"; touch "$VMD/var/lib/mf/setup-b-v4"
      fi
      if [[ $2 == *setup-neon.sh* ]]; then
        # As setup-neon.sh does: the key it is given names the marker, and another key's
        # marker is removed before anything else.
        [[ $2 =~ setup-neon\.sh\ ([0-9a-f]{16})\  ]] || { echo "fake-host: the Neon setup got no key" >&2; exit 95; }
        echo "${BASH_REMATCH[1]}" > "$st/setup-neon"
        mkdir -p "$VMD/var/lib/mf"; rm -f "$VMD"/var/lib/mf/setup-b-neon-*
        [[ ${FAKE_CORE:-} != crash_neon ]] || echo "program chrome" >> "$st/core-journal"
        [[ ${FAKE_SETUP:-} != fail_neon ]] || exit 1
        touch "$VMD/var/lib/mf/setup-b-neon-${BASH_REMATCH[1]}"
      fi
      # The route fault (MF_FAULT=route_open) deletes the guard's table, so net.sh state
      # reads open and net.sh data refuses until a close reloads it; its repair is that close.
      if [[ $2 == *"nft delete table inet mfguard"* ]]; then rm -f "$TABLE"; touch "$st/fault-open"; fi
      if [[ $2 == *"net.sh close"* ]]; then
        [[ ${FAKE_CLEANUP:-} != fault_close_fail ]] || exit 1
        guard_load
      fi
      exit 0
    fi
    case $2 in
      state)
        case ${FAKE_NET:-} in state_fail) exit 1 ;; state_odd) echo unsure; exit 0 ;; esac
        [[ ${FAKE_CLEANUP:-} != guard_fail || ! -e $st/quiet-ran ]] || exit 1
        real_net state ;;
      data)
        # net.sh data's own refusal first; then the class guard: the disk mounted with no
        # guard loaded as close left it (or in a window) is the subject's data on an open route.
        real_net data || exit 1
        [[ $(route) == closed ]] || { echo "fake-host: net.sh data ran while the route was open" >&2; exit 98; }
        mount_data || exit 1 ;;
      open)
        # As net.sh open does: its data (the slice's own refusal with no guard loaded as
        # close left it), then the mount.
        { real_net data && mount_data; } || { echo "[net] refusing to open the route: the data disk is not mounted" >&2; exit 1; }
        [[ ${FAKE_NET:-} != open_refused ]] || { echo "appdata databases 1" >&2; exit 1; }
        [[ -z $(ls -A "$VMD/data/dumps" 2>/dev/null) ]] || { echo "appdata dumps 1" >&2; exit 1; }
        for d in "$VMD/var/crash" "$VMD/var/lib/systemd/coredump" "$VMD/var/lib/apport/coredump"; do
          [[ -z $(ls -A "$d" 2>/dev/null) ]] || { echo "appdata core-dumps 1" >&2; exit 1; }
        done
        for d in "$VMD"/var/lib/mf/run/*; do
          [[ ! -e $d || (${3:-} == run && ${d##*/} == "${4:-}") ]] || { echo "appdata run-folders 1" >&2; exit 1; }
        done
        rm -f "$TABLE" ;;
      close)
        [[ ${FAKE_NET:-} != close_fail ]] || exit 1
        if [[ ${FAKE_NET:-} == close_fail_later ]]; then [[ ! -e $st/closed-once ]] || exit 1; touch "$st/closed-once"; fi
        # The route the fault test left open (fault_close_fail) cannot be closed again.
        [[ ${FAKE_CLEANUP:-} != fault_close_fail || ! -e $st/fault-open ]] || exit 1
        # net.sh users: close makes the users its rule set names (meta skuid) where missing
        if [[ -e $st/no-users ]]; then
          [[ ${FAKE_GUEST:-} != users_fail ]] || { echo "[net] making the users the rule set names failed" >&2; exit 1; }
          rm -f "$st/no-users"
        fi
        guard_load
        if [[ -n ${3:-} ]]; then   # the window's record, as record_window writes it
          mkdir -p "$(map "$3")"; : > "$(map "$3")/destinations.txt"; : > "$(map "$3")/lookups.txt"
          echo "window destinations 2"
        fi ;;
      check)
        touch "$st/net-checked"
        # A crash between the install's window and the stage, which no window counts.
        [[ ${FAKE_CORE:-} != crash_gap ]] || echo "program node" >> "$st/core-journal"
        echo "route closed: probes blocked 16"; [[ ${FAKE_NET:-} != open ]] ;;
      *) echo "fake-host: net.sh $2 is not handled" >&2; exit 97 ;;
    esac ;;
  systemctl)
    case $1 in
      list-units)
        [[ ${FAKE_BUSY:-} != fail ]] || exit 1
        if [[ ${FAKE_BUSY:-} == late* ]]; then [[ -e $st/busy-looked ]] || { touch "$st/busy-looked"; exit 0; }; fi
        [[ ${FAKE_BUSY:-} != late_fail ]] || exit 1
        [[ ${FAKE_BUSY:-} != yes && ${FAKE_BUSY:-} != late ]] || echo "mf-stage-a-earlier.service loaded active running" ;;
      is-active) [[ -e $st/stage-active ]] || exit 3 ;;
      # A stage unit that has ended is collected: its stop exits 5, as systemd's does.
      stop)
        if [[ ${2:-} == mf-stage-* ]]; then
          [[ ${FAKE_CLEANUP:-} != unit_stop_fail ]] || exit 1
          [[ -e $st/stage-active ]] || exit 5
          rm -f "$st/stage-active"
        fi ;;
      show)  # show -p ActiveState --value UNIT
        if [[ -e $st/stage-active ]]; then echo active; else echo inactive; fi ;;
      *) echo "fake-host: systemctl $1 is not handled" >&2; exit 97 ;;
    esac ;;
  systemd-run)
    unit='' outfile=''
    for a in "$@"; do case $a in --unit=*) unit=${a#--unit=} ;; StandardOutput=file:*) outfile=${a#StandardOutput=file:} ;; esac; done
    case $unit in
      mf-netwin-install)
        [[ ${FAKE_INSTALL:-} != fail ]] || exit 1
        a=("$@"); n=${#a[@]}   # ... mf.py install /data/profile/NAME RUN_NAME COMMIT fresh|reuse
        mkdir -p "$(dirname "$(map "$outfile")")" "$VMD/data/app/$(basename "${a[n-4]}")"
        ls "$(map "${a[n-4]}")" > "$st/profile-at-install"
        echo "${a[n-2]} ${a[n-1]}" > "$st/install-args"   # the commit and fresh|reuse
        [[ ${FAKE_CORE:-} != crash_install ]] || echo "program node" >> "$st/core-journal"
        echo "10:00:00 install done" > "$(map "$outfile")" ;;
      mf-stage-*)
        # Stage B's fault, server methods, diagnostics and fc_both bound, as the unit's environment
        # gives them; and slice 1's code, which stage B needs in the VM.
        for a in "$@"; do
          [[ $a != MF_FAULT=* ]] || echo "${a#MF_FAULT=}" > "$st/stage-fault"
          [[ $a != MF_SERVERS=* ]] || echo "${a#MF_SERVERS=}" > "$st/stage-servers"
          [[ $a != MF_BOOT_DIAG=* ]] || echo "${a#MF_BOOT_DIAG=}" > "$st/stage-boot-diag"
          [[ $a != MF_RESTORE_DIAG=* ]] || echo "${a#MF_RESTORE_DIAG=}" > "$st/stage-restore-diag"
          [[ $a != MF_NEON_KEY=* ]] || echo "${a#MF_NEON_KEY=}" > "$st/stage-neon-key"
        done
        [[ $unit != mf-stage-b-* || -s $VMD/opt/mf/s1/bench.py ]] \
          || { echo "fake-host: stage B without slice 1's code is not understood" >&2; exit 96; }
        stage "${*: -1}" "$(dirname "$outfile")" ;;
      *) echo "fake-host: unit $unit is not handled" >&2; exit 97 ;;
    esac ;;
  *) echo "fake-host: VM command $cmd is not handled" >&2; exit 97 ;;
esac
