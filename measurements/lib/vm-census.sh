#!/usr/bin/env bash
# A read-only census of the Virtualization.framework virtual machines running on this Mac, for the measurement slices.
# See README.md here, which also lists what it does not cover.
#
#   vm-census.sh limit             print the other-VM CPU limit (cores, averaged over an interval)
#   vm-census.sh sample VM         print one sample of every Virtualization.framework VM process; exit 1 when the
#                                  sample failed
#   vm-census.sh report VM FILE    print the anonymous report of the samples in FILE; exit 0 pass, 1 reject
#   vm-census.sh reasons VM FILE   print the reject reasons of the samples in FILE (an empty line: pass)
#
# VM is the slice's own Lima machine (mf-*), or a comma-separated list of its own machines (mf-a,mf-b), each distinct.
# FILE holds the output of successive `sample` calls with the same VM, the first taken at the start of the run, before
# the slice starts any of its machines. A sample holds process ids, so FILE stays out of results/; the report names no
# process, path, instance other than the own ones, or user.
#
# It reads only: ps, lsof, footprint and `limactl list`. It installs nothing and never signals or changes a process.
set -euo pipefail

# The limit for the VMs other than the slice's own, together: their CPU time over an interval between samples, divided
# by the interval's length. 0.25 is a quarter of one core, about 1.8% of a 14-core host; the README gives the idle
# figures it was set against. Defined here only; slices and tests read it with `limit`.
VM_CENSUS_CPU_LIMIT=0.25
# Intervals shorter than this are joined to the next one (the last, which has no next, to the one before), because a
# CPU-time difference over a few seconds is mostly noise.
VM_CENSUS_MIN_INTERVAL_S=10
# A sample that finds an own machine Running but held by no VM process is taken again, up to this many reads in all,
# this many seconds apart: the machine may have started while the sample was being read.
VM_CENSUS_TRIES=3
VM_CENSUS_RETRY_S=1
# Each Virtualization.framework VM runs as its own process of this executable, whatever started it (Lima, Colima,
# Docker Desktop, or anything else using the framework).
VM_PROCESS=com.apple.Virtualization.VirtualMachine

usage() { echo "usage: vm-census.sh limit | sample VM | report VM FILE | reasons VM FILE" >&2; exit 2; }
# VM: one name, or names joined by single commas; each a measurement machine, none twice.
own_names() {
  local v low seen=, bad="vm-census.sh: VM must be a measurement machine, mf-*"
  if [[ ${1:-} != *,* ]]; then
    [[ ${1:-} =~ ^mf-[A-Za-z0-9-]+$ ]] || { echo "$bad" >&2; exit 2; }
    OWN=("$1"); return 0
  fi
  [[ $1 =~ ^[^,]+(,[^,]+)*$ ]] || { echo "vm-census.sh: VM must be mf-* names joined by single commas" >&2; exit 2; }
  IFS=, read -ra OWN <<<"$1"
  # read takes one line only, so a name list with a newline in it would be read short
  [ "$(IFS=,; echo "${OWN[*]}")" = "$1" ] || { echo "$bad" >&2; exit 2; }
  for v in "${OWN[@]}"; do
    [[ $v =~ ^mf-[A-Za-z0-9-]+$ ]] || { echo "$bad" >&2; exit 2; }
    # compared without case: on the host's case-insensitive volume mf-x and mf-X are one machine directory
    low=$(tr '[:upper:]' '[:lower:]' <<<"$v")
    [[ $seen != *",$low,"* ]] || { echo "vm-census.sh: VM names $v twice" >&2; exit 2; }
    seen+="$low,"
  done
}

# A directory with its symlinks resolved; the path as given when it does not exist.
resolved() { (cd -P "$1" 2>/dev/null && pwd -P) || printf '%s\n' "$1"; }

now() { perl -MTime::HiRes=time -e 'printf "%.3f\n", time' 2>/dev/null || date +%s; }

# One sample. Lines:
#   census EPOCH DATE TIME ok
#   vm PID START_EPOCH START_DATE START_TIME CPU_S MEM_KIB own|other
# or a single "census EPOCH DATE TIME failed WHY" (exit 1). With more than one own machine, an own line ends
# "own NAME", the machine whose disk that process holds. MEM_KIB is the process's physical footprint, or "-" when it
# was not read.
sample() {
  local vm t stamp procs lima home dir status line pid lstart cpu start owners held n try again name disks paths disk
  local mems m pids
  failed() { echo "census $t $stamp failed $*"; exit 1; }
  home=${LIMA_HOME:-$HOME/.lima}
  for try in $(seq "$VM_CENSUS_TRIES"); do
    t=$(now); stamp=$(date -r "${t%.*}" '+%Y-%m-%d %H:%M:%S')
    # The list and the figures in one call (pid, start, cumulative CPU time (user + system), resident memory in KiB,
    # executable path), so no VM can end between being listed and being read. ps -A lists whatever runs; it exits
    # non-zero only when it cannot list. The resident memory is read but not used (the footprint below is); the call
    # stays as it was because the slices' tests stand in for ps by its exact arguments.
    procs=$(LC_ALL=C ps -A -o pid= -o lstart= -o time= -o rss= -o comm=) || failed "ps failed"
    procs=$(awk -v p="$VM_PROCESS" '$NF == p || substr($NF, length($NF) - length(p)) == "/" p' <<<"$procs")
    # Own: a VM process listed above that holds an own machine's disk open, LIMA_HOME/VM/disk as Lima lays it out.
    # lsof exits 1 when no process holds it, or one of them (the machine stopped, or its process ended since the
    # listing): an answer, not a failure. owners: "pid name" lines.
    owners=
    if [ -n "$procs" ] && [ "${#OWN[@]}" -eq 1 ]; then
      vm=${OWN[0]}
      held=$(lsof -t "$home/$vm/disk" 2>/dev/null | awk 'NR == FNR { vm[$1] = 1; next } $1 in vm' <(awk '{print $1}' <<<"$procs") - | sort -u) || true
      # Built in the shell, with no extra process, so a one-name sample takes as long as it did before lists: a caller's
      # $(...) killed during a sample lives on until the sample ends.
      while read -r pid; do [ -z "$pid" ] || owners+="$pid $vm"$'\n'; done <<<"$held"
    elif [ -n "$procs" ]; then
      # One lsof call for all the listed disks, as each call costs about 0.2 s of system CPU. -F pn prints a "pPID" line
      # for each holder, then an "fFD" and an "nPATH" line for each listed file it holds. lsof prints that path with
      # its symlinks resolved but otherwise as given (a "./", "//" or relative path stays), so it is given each disk's
      # path resolved, which it prints back unchanged. disks: "name<TAB>resolved path" lines.
      disks='' paths=()
      for vm in "${OWN[@]}"; do
        disk=$(resolved "$home/$vm")/disk
        paths+=("$disk")
        disks+="$vm"$'\t'"$disk"$'\n'
      done
      owners=$(lsof -F pn "${paths[@]}" 2>/dev/null | awk '
        FNR == 1 { file++ }
        file == 1 { vm[$1] = 1; next }
        file == 2 { i = index($0, "\t"); name[substr($0, i + 1)] = substr($0, 1, i - 1); next }
        /^p/ { pid = substr($0, 2); next }
        /^n/ && pid in vm && substr($0, 2) in name { print pid, name[substr($0, 2)] }' \
        <(awk '{print $1}' <<<"$procs") <(printf '%s' "$disks") - | sort -u)$'\n' || true
      [ "$owners" != $'\n' ] || owners=
      # One process holding the disks of two listed machines: which machine it is cannot be told.
      n=$(awk '{ c[$1]++ } c[$1] == 2 { print $1 }' <<<"$owners")
      [ -z "$n" ] || failed "one VM process holds the disks of $(awk -v p="$(head -n 1 <<<"$n")" '$1 == p { printf "%s%s", s, $2; s = " and " }' <<<"$owners")"
    fi
    # The machines' states, read after lsof, so that a machine that stops between the two reads is no longer Running
    # here.
    lima=$(limactl list --format '{{.Name}}|{{.Status}}|{{.Dir}}') || failed "limactl list failed"
    again=
    for vm in "${OWN[@]}"; do
      dir=$home/$vm
      line=$(awk -F'|' -v vm="$vm" '$1 == vm' <<<"$lima")
      status=$(cut -d'|' -f2 <<<"$line")
      # Compared resolved, so a LIMA_HOME or home reached through a symlink still matches the Dir Lima reports.
      [ -z "$line" ] || [ "$(resolved "$(cut -d'|' -f3- <<<"$line")")" = "$(resolved "$dir")" ] || failed "own VM not in LIMA_HOME"
      if [ "${#OWN[@]}" -eq 1 ]; then n=$(grep -c . <<<"$owners" || true); else n=$(awk -v n="$vm" '$2 == n' <<<"$owners" | grep -c . || true); fi
      [ "$n" -le 1 ] || failed "own VM held by $n VM processes"
      # Running but held by no listed VM process: a machine that started during this sample (its process was not yet
      # listed, or did not yet hold its disk, when Lima already said Running).
      if [ "$status" = Running ] && [ "$n" = 0 ]; then again=1; fi
    done
    [ -n "$again" ] || break
    # The whole sample is taken again.
    [ "$try" -lt "$VM_CENSUS_TRIES" ] || failed "own VM Running but held by no VM process"
    sleep "$VM_CENSUS_RETRY_S"
  done
  echo "census $t $stamp ok"
  [ -n "$procs" ] || return 0
  # The memory figure: each listed VM process's physical footprint (its own memory, compressed pages included, mapped
  # file pages left out; top's MEM), in bytes, from one footprint call for the listed pids. ps's rss is no measure of
  # a VM: macOS counts every resident page once per mapping, file pages included, so it can exceed the VM's memory and
  # the host's. top is not used: it prints at most four digits, so from 10 GiB on it gives whole G. footprint prints a
  # block for each pid that still runs and that it may read (the user's own processes), headed by an unindented
  # "NAME [PID]: ..." line, with an indented "phys_footprint: N B" line; it says on stderr which pids it could not
  # find, and exits non-zero when it found none. So a VM that ended after the listing has no footprint, and one that
  # started since is in neither. A block counts only for a VM process, so a pid taken by another process since the
  # listing has no footprint either; in it, only the first phys_footprint line counts (not phys_footprint_peak, and
  # no later line when the first is unreadable). mems: "pid KiB" lines. A VM without one (footprint failed, or gave no
  # block, no readable value or one that rounds to 0 KiB for it) is written "-", never 0.
  pids=()
  while read -r pid _; do pids+=(-p "$pid"); done <<<"$procs"
  mems=$(footprint -f bytes --noCategories "${pids[@]}" 2>/dev/null | awk -v p="$VM_PROCESS" '
    match($0, / \[[0-9]+\]: /) && $0 !~ /^ / { pid = substr($0, RSTART + 2, RLENGTH - 5); name = substr($0, 1, RSTART - 1); next }
    name == p && !(pid in done) && $1 == "phys_footprint:" {
      done[pid] = 1
      if (NF == 3 && $2 ~ /^[0-9]+$/ && $3 == "B") { k = sprintf("%.0f", $2 / 1024); if (k + 0 > 0) print pid, k } }') || mems=
  while read -r pid lstart_a lstart_b lstart_c lstart_d lstart_e cpu _; do
    lstart="$lstart_a $lstart_b $lstart_c $lstart_d $lstart_e"
    start=$(LC_ALL=C date -j -f '%a %b %d %T %Y' "$lstart" '+%s %Y-%m-%d %H:%M:%S' 2>/dev/null) || failed "unreadable start time"
    cpu=$(awk -v c="$cpu" 'BEGIN { s = 0; d = 0; if (c ~ /-/) { split(c, x, "-"); d = x[1]; c = x[2] }
      k = split(c, a, ":"); for (i = 1; i <= k; i++) s = s * 60 + a[i]; printf "%.2f", s + d * 86400 }')
    # The machine this process holds the disk of, from the "pid name" lines, without a process of its own.
    name=$'\n'$owners
    case $name in *$'\n'"$pid "*) name=${name#*$'\n'"$pid "}; name=${name%%$'\n'*} ;; *) name= ;; esac
    if [ -z "$name" ]; then o=other; elif [ "${#OWN[@]}" -gt 1 ]; then o="own $name"; else o=own; fi
    m=$'\n'$mems
    case $m in *$'\n'"$pid "*) m=${m#*$'\n'"$pid "}; m=${m%%$'\n'*} ;; *) m=- ;; esac
    echo "vm $pid $start $cpu $m $o"
  done <<<"$procs"
}

# The report and the reasons, from one reading of FILE.
judge() { # mode vm file
  [ -r "$3" ] || { echo "vm-census.sh: cannot read $3" >&2; exit 2; }
  awk -v mode="$1" -v me="$2" -v limit="$VM_CENSUS_CPU_LIMIT" -v minint="$VM_CENSUS_MIN_INTERVAL_S" '
    function hm(s) { return substr(s, 1, 8) }
    $1 == "census" { n++; t[n] = $2; when[n] = $3 " " $4; ok[n] = ($5 == "ok")
      if (!ok[n]) { nf++; why = $0; sub(/^census [^ ]+ [^ ]+ [^ ]+ failed /, "", why); failwhy[nf] = $4 " (" why ")" }
      next }
    function mib(q, k) { return mem[q, k] == "-" ? "memory unread" : sprintf("%d MiB", mem[q, k] / 1024) }
    $1 == "vm" && n && ok[n] { k = $2 "@" $3; seen[n, k] = 1; cpu[n, k] = $6; mem[n, k] = $7; if ($7 == "-") unread++
      if (!(k in startat)) { startat[k] = $3; startstr[k] = $4 " " $5; first[k] = n; keys[++nk] = k }
      # own in any sample: own for the whole file, named by the machine it was first seen own for
      if ($8 == "own") { own[k] = 1; if (!(k in ownname)) ownname[k] = (NF >= 9 ? $9 : me) } }
    END {
      if (!n) { print "vm-census.sh: no samples" > "/dev/stderr"; exit 2 }
      # numbering of the other VMs, by start time
      for (i = 1; i <= nk; i++) if (!(keys[i] in own)) ord[++no] = keys[i]
      for (i = 2; i <= no; i++) for (j = i; j > 1 && (startat[ord[j-1]] > startat[ord[j]] || (startat[ord[j-1]] == startat[ord[j]] && ord[j-1] > ord[j])); j--) { x = ord[j]; ord[j] = ord[j-1]; ord[j-1] = x }
      for (i = 1; i <= no; i++) label[ord[i]] = "other VM " i
      for (i = 1; i <= nk; i++) if (keys[i] in own) label[keys[i]] = ownname[keys[i]]
      # the ok samples, the first of them the baseline
      for (i = 1; i <= n; i++) if (ok[i]) good[++ng] = i
      base = good[1]
      failed = (nf > 0 || ng < 2)
      for (i = 1; i <= no; i++) if (!seen[base, ord[i]]) { newvm[++nn] = ord[i] }
      # intervals of at least minint seconds: a short one is joined to the next, a short last one to the one before
      a = good[1]
      for (j = 2; j <= ng; j++) { q = good[j]
        if (t[q] - t[a] >= minint || j == ng) {
          if (t[q] - t[a] < minint && ni > 0) { ib[ni] = q } else { ia[++ni] = a; ib[ni] = q }
          a = q } }
      for (i = 1; i <= ni; i++) { p = ia[i]; q = ib[i]; dt = t[q] - t[p]; tot = 0
        for (j = 1; j <= nk; j++) { k = keys[j]
          # another VM that ended within the interval: its CPU time since p is unknown, so it is reported, not judged
          if (!(k in own) && seen[p, k] && !seen[q, k]) ended[++ne] = label[k] " ended between " substr(when[p], 12) " and " substr(when[q], 12) "; its load in that interval was not recorded"
          if (!(seen[p, k] && seen[q, k]) || dt <= 0) continue
          c[i, k] = (cpu[q, k] - cpu[p, k]) / dt; has[i, k] = 1; if (!(k in own)) tot += c[i, k] }
        others[i] = tot; if (tot > limit + 0) { over++ }
        if (tot > peak || i == 1) { peak = tot; peaki = i } sum += tot * dt; span += dt }
      reasons = ""
      if (nn) reasons = reasons " new-vm"
      if (over) reasons = reasons " other-vm-cpu"
      if (failed) reasons = reasons " census-failed"
      sub(/^ /, "", reasons)
      if (mode == "reasons") { print reasons; exit 0 }
      print "virtual machines on the host (Virtualization.framework processes; read-only census by the measurements lib vm-census.sh):"
      printf "  limit for the other VMs together: %s core, averaged over each sample interval of at least %d s\n", limit, minint
      printf "  samples: %d (%d failed), %s to %s\n", n, nf, when[1], when[n]
      s = ""
      for (i = 1; i <= nk; i++) if (keys[i] in own && seen[base, keys[i]]) s = s ", " label[keys[i]] " (own) started " startstr[keys[i]]
      for (i = 1; i <= no; i++) if (seen[base, ord[i]]) s = s ", " label[ord[i]] " started " startstr[ord[i]]
      sub(/^, /, "", s); print "  at the start: " (s == "" ? "none" : s)
      s = ""
      for (i = 1; i <= nn; i++) s = s ", " label[newvm[i]] " started " startstr[newvm[i]] ", first seen " when[first[newvm[i]]]
      sub(/^, /, "", s); print "  new since the start (not " (index(me, ",") ? "an" : "the") " own VM): " (s == "" ? "none" : s)
      if (ni) printf "  other VMs together: highest %.3f core (%s..%s), mean %.3f core over %.0f s\n", peak, hm(substr(when[ia[peaki]], 12)), hm(substr(when[ib[peaki]], 12)), (span > 0 ? sum / span : 0), span
      print "  per interval: core = CPU seconds per second, memory = own memory of the VM process in MiB at the interval end"
      if (unread) printf "  memory unread in %d VM samples: no value was read for them\n", unread
      for (i = 1; i <= ni; i++) { p = ia[i]; q = ib[i]
        line = sprintf("    %s..%s %5.1f s: others together %.3f core%s", substr(when[p], 12), substr(when[q], 12), t[q] - t[p], others[i], (others[i] > limit + 0 ? " (over the limit)" : ""))
        for (j = 1; j <= no; j++) { k = ord[j]; if (has[i, k]) line = line sprintf("; %s %.3f core %s", label[k], c[i, k], mib(q, k)) }
        for (j = 1; j <= nk; j++) { k = keys[j]; if (k in own && has[i, k]) line = line sprintf("; %s %.3f core %s", label[k], c[i, k], mib(q, k)) }
        print line }
      for (i = 1; i <= ne; i++) print "  " ended[i]
      if (ng < 2) print "  fewer than two samples succeeded: the load of the other VMs is unknown"
      if (!ok[1]) print "  the first sample failed: what ran at the start is unknown"
      for (i = 1; i <= nf; i++) print "  failed sample at " failwhy[i]
      print "  census verdict: " (reasons == "" ? "pass" : "reject (" reasons ")")
      exit (reasons == "" ? 0 : 1)
    }' "$3"
}

case "${1:-}" in
  limit) [ $# -eq 1 ] || usage; echo "$VM_CENSUS_CPU_LIMIT" ;;
  sample) [ $# -eq 2 ] || usage; own_names "$2"; sample ;;
  report) [ $# -eq 3 ] || usage; own_names "$2"; judge report "$2" "$3" ;;
  reasons) [ $# -eq 3 ] || usage; own_names "$2"; judge reasons "$2" "$3" ;;
  *) usage ;;
esac
