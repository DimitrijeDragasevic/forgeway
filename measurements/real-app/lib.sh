# shellcheck shell=bash
# (Sourced, never run, so it has no shebang; the line above names its shell.)
# Shared by run.sh and tests/faults.sh: the slice's provenance, the machine samples and
# the rules that accept or reject a run. Sourced, with SLICE set to this directory.

# The machines this program's slices use; any other Lima machine is only counted.
SLICE_VMS="mf-real-app mf-real-app-b mf-real-app-cd mf-database-fork mf-compute-fork mf-record-replay mf-browser-determinism"

# Slice files, tracked and untracked but not ignored, NUL-separated, relative to SLICE.
slice_files() { git -C "$SLICE" ls-files -z --cached --others --exclude-standard -- . | LC_ALL=C sort -zu; }

# Number of changed, added, deleted or untracked files under the slice.
slice_dirty() { git -C "$SLICE" status --porcelain --untracked-files=all -- . | grep -c . || true; }

# Number of such files among the other slices' tools that stages C and D copy into the
# VM (run.sh), so that a full run measures tools that match its commit.
tools_dirty() {
  git -C "$SLICE" status --porcelain --untracked-files=all -- ../record-replay/src ../record-replay/vm/bench.py \
    ../browser-determinism/harness | grep -c . || true
}

# Whether the census helper stage B runs (VM_CENSUS, below) has uncommitted changes, as a
# count, so that a full stage B run judges by the helper of its commit.
helper_dirty() { git -C "$SLICE" status --porcelain --untracked-files=all -- ../lib/vm-census.sh | grep -c . || true; }

# The same for the shared guest-quiet helper (../lib/guest-quiet.sh, and guest-quiet.py, which it
# runs in the guest), which every stage runs, so that a full run is judged by the helper of its commit.
gq_files_dirty() {
  git -C "$SLICE" status --porcelain --untracked-files=all -- ../lib/guest-quiet.sh ../lib/guest-quiet.py | grep -c . || true
}

# The base of this slice's own commits, so that BASE..HEAD holds every one of them: where
# HEAD left main, or, on main itself (or on a branch with nothing past main), the parent
# of the slice's first commit. Fails when there is no main, or when the slice's first
# commit has no parent.
slice_base() {
  local head base first
  head=$(git -C "$SLICE" rev-parse -q --verify HEAD) || return 1
  base=$(git -C "$SLICE" merge-base main HEAD 2>/dev/null) || return 1
  if [[ $base != "$head" ]]; then echo "$base"; return 0; fi
  first=$(git -C "$SLICE" rev-list --topo-order --reverse HEAD -- . | sed -n 1p)
  [[ -n $first ]] && git -C "$SLICE" rev-parse -q --verify "$first^"
}

# sha256 over the tracked slice files that take part in a run, as they are on disk:
# every one except results/ and README.md, whose results table is written after the run.
slice_hash() {
  (cd "$SLICE" && git ls-files -z -- . ':(exclude)results' ':(exclude)README.md' | LC_ALL=C sort -z | xargs -0 shasum -a 256 \
    | shasum -a 256 | cut -c1-64)
}

# sha256 over a directory's files (names and contents), without printing a name.
tree_hash() {
  (cd "$1" && find . -type f ! -name .DS_Store ! -path '*/__pycache__/*' -print0 | LC_ALL=C sort -z \
    | xargs -0 shasum -a 256 | shasum -a 256 | cut -c1-64)
}

# neon_key S1_GUEST_DIR: the key of stage B's Neon setup (its marker in the VM), 16 hex
# digits of the sha256 over what that setup copies into /opt/mf-neon and changes there:
# guest/setup-neon.sh and slice 1's Neon stack. A change to either makes the setup run again.
neon_key() {
  { cat "$SLICE/guest/setup-neon.sh"; tree_hash "$1/neon"; } | shasum -a 256 | cut -c1-16
}

# The four names lists a stage writes (vm/names), in the order of its manifest.
NAMES_LISTS="catalog profile private allow"

# decode_names FILE LIST: LIST's names from a hexadecimal names file ("LIST HEX" lines,
# as sample/profile/leak-names.txt holds them), one per line.
decode_names() { perl -lane 'BEGIN { $k = shift } print pack("H*", $F[1]) if @F == 2 && $F[0] eq $k' "$2" "$1"; }

# encode_names DIR: sample/profile/leak-names.txt as refresh-sample-names.sh writes it
# from the names folder DIR; fails when a list is missing.
encode_names() {
  local l
  cat <<'EOF'
# The sample's names as a run of the sample wrote them (vm/names): one "LIST HEX" per
# line, LIST one of catalog, profile, private, allow, HEX the name's bytes in
# hexadecimal. Written only by refresh-sample-names.sh, from a run of this profile;
# run.sh rejects a run of the sample whose lists differ (sample_names_changed).
# tests/faults.sh decodes them to scan the slice offline. They are encoded so that no
# scan reads them as text: the commit check scans this folder with another application's names.
EOF
  for l in $NAMES_LISTS; do
    [[ -f $1/$l.txt ]] || return 1
    perl -lne 'BEGIN { $k = shift @ARGV } print "$k ", unpack("H*", $_)' "$l" "$1/$l.txt" || return 1
  done
}

# names_differ DIR FILE: how the names folder DIR differs from FILE, one item per line:
# each list that differs (a list missing from DIR differs), in order, or, when the
# lists agree, "lines outside the four lists" if FILE is not byte for byte what
# encode_names writes from DIR. Prints nothing when they agree.
names_differ() {
  local l out=''
  for l in $NAMES_LISTS; do
    [[ -f $1/$l.txt ]] && cmp -s "$1/$l.txt" <(decode_names "$2" "$l") || out+=$l$'\n'
  done
  [[ -n $out ]] || cmp -s <(encode_names "$1") "$2" || out='lines outside the four lists'$'\n'
  printf '%s' "$out"
}

# sample_identity: the sample as it is now, its profile and its application, as run.sh
# records it (sample.txt in the private folder) for a run it takes for the sample's.
sample_identity() {
  echo "sha256 over sample/profile: $(tree_hash "$SLICE/sample/profile")"
  echo "sha256 over sample/app: $(tree_hash "$SLICE/sample/app")"
}

# ac, battery or unknown.
power_state() {
  local p
  p=$(pmset -g batt 2>/dev/null | sed -n 1p) || { echo unknown; return; }
  case $p in *"'AC Power'"*) echo ac ;; *"'Battery Power'"*) echo battery ;; *) echo unknown ;; esac
}

# The host's 1, 5 and 15 minute load averages as "N N N", from sysctl vm.loadavg's
# "{ N N N }"; "unreadable" when sysctl fails or prints anything else (load_averages).
host_load() { load_averages "$(sysctl -n vm.loadavg 2>/dev/null || true)"; }
load_averages() {
  local re='^\{ ([0-9]+\.[0-9]+) ([0-9]+\.[0-9]+) ([0-9]+\.[0-9]+) \}$'
  if [[ $1 =~ $re ]]; then echo "${BASH_REMATCH[1]} ${BASH_REMATCH[2]} ${BASH_REMATCH[3]}"; else echo unreadable; fi
}

# The host's free, inactive and speculative memory in bytes ("FREE INACTIVE SPECULATIVE"),
# from vm_stat's page size and its three page counts; nothing when vm_stat fails or lacks
# one of them. Never fails, so that run.sh under set -e and pipefail states the refusal
# instead of ending silently.
host_memory_bytes() {
  { vm_stat 2>/dev/null || true; } | awk '
    /page size of [0-9]+ bytes/ { for (i = 1; i < NF; i++) if ($i == "of") ps = $(i + 1) }
    /^Pages free:/ { sub(/\.$/, "", $3); free = $3 }
    /^Pages inactive:/ { sub(/\.$/, "", $3); inactive = $3 }
    /^Pages speculative:/ { sub(/\.$/, "", $3); spec = $3 }
    END { if (ps > 0 && free ~ /^[0-9]+$/ && inactive ~ /^[0-9]+$/ && spec ~ /^[0-9]+$/)
            printf "%.0f %.0f %.0f\n", free * ps, inactive * ps, spec * ps }'
}

# One machine sample: "HH:MM:SS ok|failed power=P name=status ...". A sample whose
# limactl list fails is "failed".
machine_sample() {
  local list
  if list=$(limactl list --format '{{.Name}}={{.Status}}' 2>/dev/null); then
    echo "$(date '+%H:%M:%S') ok power=$(power_state) $(tr '\n' ' ' <<<"$list")"
  else
    echo "$(date '+%H:%M:%S') failed power=$(power_state)"
  fi
}

# Counts over a samples file for machine VM, as "key=value" words:
#   samples failed without_vm other_slice_running other_running not_ac
judge_samples() {
  local file=$1 vm=$2
  awk -v vm="$vm" -v slice=" $SLICE_VMS " '
    NF { n++
      if ($2 != "ok") failed++
      if ($3 != "power=ac") notac++
      if ($2 == "ok") {
        if (index(" " $0 " ", " " vm "=Running ") == 0) novm++
        for (i = 4; i <= NF; i++) {
          split($i, kv, "=")
          if (kv[2] != "Running" || kv[1] == vm) continue
          if (index(slice, " " kv[1] " ")) slice_run++; else other_run++
        }
      }
    }
    END { printf "samples=%d failed=%d without_vm=%d other_slice_running=%d other_running=%d not_ac=%d\n",
            n, failed, novm, slice_run, other_run, notac }' "$file"
}

# Stage B's census of every virtual machine on the host is the measurements lib's
# (../lib/vm-census.sh, described in ../lib/README.md): run.sh samples with it, and
# reject_reasons judges a full run by its reasons. It is found beside this file, so a
# shell that sources lib.sh without setting SLICE judges by the same helper.
VM_CENSUS=$(cd "$(dirname "${BASH_SOURCE[0]}")/../lib" && pwd -P)/vm-census.sh

# One census sample of VM appended to the file CENSUS, whole; nothing when CENSUS is
# empty. A helper that exits non-zero without its own "failed" line (killed, or aborted
# before it printed) would leave no line or a partial one, and the judge would join the
# intervals either side of it; a failed line in the helper's format is appended then, so
# the sample counts as failed. Never fails, so a run under set -e goes on.
census_sample() {
  [[ -n ${CENSUS:-} ]] || return 0
  local c rc=0
  c=$(bash "$VM_CENSUS" sample "$VM" 2>/dev/null) || rc=$?
  if ((rc)) && ! grep -q '^census [^ ]* [^ ]* [^ ]* failed' <<<"$c"; then
    c+="${c:+$'\n'}census $(date +%s) $(date '+%Y-%m-%d %H:%M:%S') failed sample aborted, exit $rc"
  fi
  printf '%s\n' "$c" >> "$CENSUS" || true
}

# Whether Lima lists the data disk DATA_DISK: 0 listed, 1 not listed, 2 the listing
# failed or could not be read. `limactl disk list --json` prints one JSON object per disk
# (`disk list` takes no --format); /usr/bin/jq, part of macOS, reads each one's name.
# The listing is read whole and then matched: piped into grep -q, grep would stop at the
# match while limactl was still writing, limactl would die of SIGPIPE, and under pipefail
# an existing disk would read as missing (and run.sh would create it again).
data_disk_listed() {
  local disks names
  disks=$(limactl disk list --json 2>/dev/null) || return 2
  names=$(/usr/bin/jq -r '.name' <<<"$disks" 2>/dev/null) || return 2
  grep -qxF -- "$DATA_DISK" <<<"$names"
}

# How the guest changed between the stage's start and its end, from guest/aptquiet.py
# guard's two outputs START and END: one fixed identifier per line, none when nothing
# did. guest_rebooted (another boot ID), packages_changed (dpkg's status file changed),
# postgres_restarted (a postmaster of the start is not there at the end, by its process
# ID and start time), guard_unreadable (a file missing or empty, or a boot ID or hash
# not read).
guard_reasons() {
  if [[ ! -s $1 || ! -s $2 ]]; then echo guard_unreadable; return 0; fi
  awk 'FNR == 1 { f++ }
    NF == 2 && ($1 == "boot" || $1 == "dpkg") { v[f, $1] = $2 }
    NF == 2 && $1 == "postgres" { if (f == 1) first[$2] = 1; else last[$2] = 1 }
    END {
      split("boot dpkg", keys, " ")
      for (i = 1; i <= 2; i++) for (k = 1; k <= 2; k++)
        if (v[i, keys[k]] == "" || v[i, keys[k]] == "unreadable") { print "guard_unreadable"; exit }
      if (v[1, "boot"] != v[2, "boot"]) print "guest_rebooted"
      if (v[1, "dpkg"] != v[2, "dpkg"]) print "packages_changed"
      for (p in first) if (!(p in last)) { print "postgres_restarted"; break }
    }' "$1" "$2"
}

# The reasons to reject a run, one fixed identifier per line; none means accept.
# Reads: MODE, STAGE_RC, LEAK_RC, VOCAB_RC, SLEPT (none, yes or unknown), POWER_END,
# SAMPLES (file), VM, DIRTY_START, DIRTY_END, FAULT (empty unless a fault was injected),
# NAMES_CHANGED (1 when a run of the sample wrote names lists other than leak-names.txt's),
# CENSUS (stage B's census samples, ../lib/vm-census.sh; empty for the other stages,
# which take none), GUARD_START and GUARD_END (the guest's state at the stage's start and
# end, guard_reasons; unset, no guard is judged), GQ (../lib/guest-quiet.sh's reasons at
# the stage's end; empty when the guest's package state did not change), CORES_STAGE and
# CORES_OUTSIDE (the journal's crashes, corequiet.py since, during the stage and during
# the rest of the run outside its windows: a count, or unreadable; unset or 0, none),
# CORE_HANDLER_END (kept when corequiet.py check passed after the stage; unset, not judged).
reject_reasons() {
  [[ $STAGE_RC == 0 ]] || echo stage_failed
  [[ $LEAK_RC == 0 ]] || echo leak_check_failed
  [[ ${NAMES_CHANGED:-0} == 0 ]] || echo sample_names_changed
  [[ $VOCAB_RC == 0 ]] || echo vocabulary_check_failed
  [[ $SLEPT == none ]] || echo "host_sleep_$SLEPT"
  [[ $POWER_END == ac ]] || echo not_on_ac_power
  [[ -z $FAULT ]] || echo fault_injected
  [[ -z ${GUARD_START:-} ]] || guard_reasons "$GUARD_START" "${GUARD_END:-}"
  [[ -z ${GQ:-} ]] || echo guest_package_state_changed
  [[ ${CORES_STAGE:-0} == unreadable || ${CORES_STAGE:-0} == 0 ]] || echo core_dump_during_stage
  [[ ${CORES_OUTSIDE:-0} == unreadable || ${CORES_OUTSIDE:-0} == 0 ]] || echo core_dump_during_run
  [[ ${CORES_STAGE:-0} != unreadable && ${CORES_OUTSIDE:-0} != unreadable ]] || echo core_journal_unreadable
  [[ ${CORE_HANDLER_END-kept} == kept ]] || echo core_handler_not_kept
  if [[ $MODE == full ]]; then
    local j
    j=$(judge_samples "$SAMPLES" "$VM")
    [[ $j == *" failed=0 "* ]] || echo machine_sample_failed
    [[ $j != "samples=0 "* ]] || echo no_machine_samples
    [[ $j == *" without_vm=0 "* ]] || echo machine_not_running
    [[ $j == *" other_slice_running=0 "* && $j == *" other_running=0 "* ]] || echo other_machine_running
    [[ $j == *" not_ac=0" ]] || echo not_on_ac_power_during_run
    [[ $DIRTY_START == 0 && $DIRTY_END == 0 ]] || echo slice_not_committed
    if [[ -n ${CENSUS:-} ]]; then
      # The helper's reasons (new-vm, other-vm-cpu, census-failed), written new_vm,
      # other_vm_cpu and census_failed; a census it cannot judge at all is a failed one.
      local r rs
      rs=$(bash "$VM_CENSUS" reasons "$VM" "$CENSUS" 2>/dev/null) || rs=census-failed
      for r in $rs; do echo "${r//-/_}"; done
    fi
  fi
  return 0
}
