# shellcheck shell=bash
# (Sourced, never run, so it has no shebang; the line above names its shell.)
# Shared by run.sh and tests/faults.sh: the slice's provenance, the machine samples and
# the rules that accept or reject a run. Sourced, with SLICE set to this directory.

# The machines this program's slices use; any other Lima machine is only counted.
SLICE_VMS="mf-real-app mf-database-fork mf-compute-fork mf-record-replay mf-browser-determinism"

# Slice files, tracked and untracked but not ignored, NUL-separated, relative to SLICE.
slice_files() { git -C "$SLICE" ls-files -z --cached --others --exclude-standard -- . | LC_ALL=C sort -zu; }

# Number of changed, added, deleted or untracked files under the slice.
slice_dirty() { git -C "$SLICE" status --porcelain --untracked-files=all -- . | grep -c . || true; }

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

# The four names lists a stage writes (vm/names), in the order of its manifest.
NAMES_LISTS="catalog profile private allow"

# decode_names FILE LIST: LIST's names from a hexadecimal names file ("LIST HEX" lines,
# as sample/profile/leak-names.txt holds them), one per line.
decode_names() { perl -lane 'BEGIN { $k = shift } print pack("H*", $F[1]) if @F == 2 && $F[0] eq $k' "$2" "$1"; }

# names_differ DIR FILE: the lists of a names folder DIR that differ from FILE's, one
# list per line, in order; a list missing from DIR differs.
names_differ() {
  local l
  for l in $NAMES_LISTS; do
    [[ -f $1/$l.txt ]] && cmp -s "$1/$l.txt" <(decode_names "$2" "$l") || echo "$l"
  done
}

# ac, battery or unknown.
power_state() {
  local p
  p=$(pmset -g batt 2>/dev/null | head -1) || { echo unknown; return; }
  case $p in *"'AC Power'"*) echo ac ;; *"'Battery Power'"*) echo battery ;; *) echo unknown ;; esac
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

# The reasons to reject a run, one fixed identifier per line; none means accept.
# Reads: MODE, STAGE_RC, LEAK_RC, VOCAB_RC, SLEPT (none, yes or unknown), POWER_END,
# SAMPLES (file), VM, DIRTY_START, DIRTY_END, FAULT (empty unless a fault was injected),
# NAMES_CHANGED (1 when a run of the sample wrote names lists other than leak-names.txt's).
reject_reasons() {
  [[ $STAGE_RC == 0 ]] || echo stage_failed
  [[ $LEAK_RC == 0 ]] || echo leak_check_failed
  [[ ${NAMES_CHANGED:-0} == 0 ]] || echo sample_names_changed
  [[ $VOCAB_RC == 0 ]] || echo vocabulary_check_failed
  [[ $SLEPT == none ]] || echo "host_sleep_$SLEPT"
  [[ $POWER_END == ac ]] || echo not_on_ac_power
  [[ -z $FAULT ]] || echo fault_injected
  if [[ $MODE == full ]]; then
    local j
    j=$(judge_samples "$SAMPLES" "$VM")
    [[ $j == *" failed=0 "* ]] || echo machine_sample_failed
    [[ $j != "samples=0 "* ]] || echo no_machine_samples
    [[ $j == *" without_vm=0 "* ]] || echo machine_not_running
    [[ $j == *" other_slice_running=0 "* && $j == *" other_running=0 "* ]] || echo other_machine_running
    [[ $j == *" not_ac=0" ]] || echo not_on_ac_power_during_run
    [[ $DIRTY_START == 0 && $DIRTY_END == 0 ]] || echo slice_not_committed
  fi
  return 0
}
