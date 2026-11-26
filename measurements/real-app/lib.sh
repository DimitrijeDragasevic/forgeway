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

# The base of this slice's own commits, so that BASE..HEAD holds every one of them: where
# HEAD left main, or, on main itself (or on a branch with nothing past main), the parent
# of the slice's first commit. Fails when there is no main, or when the slice's first
# commit has no parent.
slice_base() {
  local head base first
  head=$(git -C "$SLICE" rev-parse -q --verify HEAD) || return 1
  base=$(git -C "$SLICE" merge-base main HEAD 2>/dev/null) || return 1
  if [[ $base != "$head" ]]; then echo "$base"; return 0; fi
  first=$(git -C "$SLICE" rev-list --topo-order --reverse HEAD -- . | head -n 1)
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

# The host's virtual machines, every one Virtualization.framework runs (Lima's, and any
# other tool's that limactl list does not show), each as one process of this name.
VZ_PROCESS=com.apple.Virtualization.VirtualMachine
# Below this many seconds a census interval is too short to judge a load (see judge_census).
CENSUS_MIN_INTERVAL=10
# The most CPU the other virtual machines may use together, in cores, averaged over an interval:
# about 1.8% of a 14-core host, well above the 0.086 to 0.098 measured with the host's
# other VMs idle, and meant to catch one of them doing real work.
CENSUS_MAX_LOAD=0.25

# vm_census VM: one census of the host's virtual machine processes, as one line
# "HH:MM:SS EPOCH ok TOKEN...", a TOKEN "KIND:START:CPU:RSS" per process: KIND own for
# VM's (the process that holds its disk open) and other for every other, START its start
# (epoch seconds), CPU its cumulative CPU time (s), RSS its resident size (KiB). No
# process ID, path or name is written. "HH:MM:SS EPOCH failed" when the processes cannot
# be listed.
vm_census() {
  # run.sh runs under set -e and pipefail; each tool's exit 1 below is an answer, not a
  # failure, and must not end the run.
  local hms now pids rc=0 own list=''
  read -r hms now < <(date '+%H:%M:%S %s')
  # pgrep exits 1 when there is no such process (then no own VM is found).
  pids=$(pgrep -f "$VZ_PROCESS" 2>/dev/null) || rc=$?
  if ((rc > 1)); then echo "$hms $now failed"; return 0; fi
  # lsof exits 1 when no process holds the disk open.
  own=$(lsof -t "${LIMA_HOME:-$HOME/.lima}/$1/disk" 2>/dev/null | tr '\n' ',') || true
  # ps exits 1 when a process ended since pgrep; the ones still there are listed.
  [[ -z $pids ]] || list=$(LC_ALL=C ps -o pid=,lstart=,time=,rss= -p "$(tr '\n' ',' <<<"$pids" | sed 's/,$//')" 2>/dev/null) || true
  perl -MTime::Local -e '
      my ($own, $hms, $now) = @ARGV;
      my %own = map { $_ => 1 } grep { length } split /,/, $own;
      my %mon; @mon{qw(Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec)} = 0 .. 11;
      my @t;
      while (<STDIN>) {
        my @f = split;
        next unless @f == 8 && exists $mon{$f[2]};
        my ($pid, $mo, $d, $clock, $y, $time, $rss) = @f[0, 2 .. 7];
        my ($H, $M, $S) = split /:/, $clock;
        my $days = $time =~ s/^(\d+)-// ? $1 : 0;
        my $cpu = 0; $cpu = $cpu * 60 + $_ for split /:/, $time;
        push @t, sprintf "%s:%d:%.2f:%d", ($own{$pid} ? "own" : "other"),
          timelocal($S, $M, $H, $d, $mon{$mo}, $y), $cpu + 86400 * $days, $rss;
      }
      print join(" ", $hms, $now, "ok", @t), "\n";' "$own" "$hms" "$now" <<<"$list"
}

# judge_census FILE: counts over a census file, as "key=value" words:
#   censuses failed own_missing other_vms new_other_vms intervals other_vm_load_max
# The other VMs are those of the first census; one seen later is new. The load is judged
# over intervals of at least CENSUS_MIN_INTERVAL s, each from one census to the first that
# far after it; a shorter tail joins the last interval, and a run shorter than that is
# one interval. An interval's load is the CPU time the other VMs present at both its ends
# used in it, over its length, in cores; other_vm_load_max is the highest.
judge_census() {
  awk -v min="$CENSUS_MIN_INTERVAL" '
    $3 == "failed" { n++; failed++; next }
    $3 == "ok" { n++; k++; t[k] = $2; own = 0
      for (i = 4; i <= NF; i++) {
        split($i, f, ":")
        if (f[1] == "own") { own = 1; continue }
        c[k, f[2]] = f[3]
        if (!(f[2] in seen)) { seen[f[2]] = 1; others++ }
        if (k == 1) base[f[2]] = 1
        else if (!(f[2] in base) && !(f[2] in fresh)) { fresh[f[2]] = 1; new++ }
      }
      if (!own) nown++
    }
    END {
      m = 0
      if (k >= 2) {
        b[++m] = 1
        for (j = 2; j <= k; j++) if (t[j] - t[b[m]] >= min) b[++m] = j
        if (b[m] != k) { if (m > 1) b[m] = k; else b[++m] = k }
      }
      for (j = 2; j <= m; j++) {
        dt = t[b[j]] - t[b[j - 1]]
        if (dt <= 0) continue
        iv++; sum = 0
        for (s in seen) if (((b[j - 1], s) in c) && ((b[j], s) in c)) sum += c[b[j], s] - c[b[j - 1], s]
        if (sum / dt > max) max = sum / dt
      }
      printf "censuses=%d failed=%d own_missing=%d other_vms=%d new_other_vms=%d intervals=%d other_vm_load_max=%.3f\n",
        n, failed, nown, others, new, iv, max }' "$1"
}

# census_table FILE: the census for host.txt, one line per census: this run's VM as
# "own VM" and every other as "other VM N" (numbered in order of first appearance), each
# with its CPU time since the first census and its resident size; then, for each other
# VM, how long before the first census it started.
census_table() {
  awk '
    $3 != "ok" { print "  " $1 " census failed"; next }
    { k++; if (k == 1) t0 = $2; line = "  " $1
      for (i = 4; i <= NF; i++) {
        split($i, f, ":")
        key = f[1] == "own" ? "own" : f[2]
        if (!(key in c0)) { c0[key] = f[3]; if (key != "own") { label[key] = "other VM " ++nl; order[nl] = key } }
        name = key == "own" ? "own VM" : label[key]
        line = line sprintf("%s %s: cpu=%.1f s, rss=%d MiB", i == 4 ? "" : ";", name, f[3] - c0[key], f[4] / 1024)
      }
      print line
    }
    END { for (j = 1; j <= nl; j++) printf "  %s: started %.1f days before the first census\n", label[order[j]], (t0 - order[j]) / 86400 }' "$1"
}

# The reasons to reject a run, one fixed identifier per line; none means accept.
# Reads: MODE, STAGE_RC, LEAK_RC, VOCAB_RC, SLEPT (none, yes or unknown), POWER_END,
# SAMPLES (file), VM, DIRTY_START, DIRTY_END, FAULT (empty unless a fault was injected),
# NAMES_CHANGED (1 when a run of the sample wrote names lists other than leak-names.txt's),
# CENSUS (stage B's census file; empty for the other stages, which take none).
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
    if [[ -n ${CENSUS:-} ]]; then
      j=$(judge_census "$CENSUS")
      [[ $j == *" failed=0 "* ]] || echo vm_census_failed
      [[ $j == *" own_missing=0 "* ]] || echo own_vm_not_found
      [[ $j == *" new_other_vms=0 "* ]] || echo new_other_vm
      [[ $j != *" intervals=0 "* ]] || echo no_census_interval
      awk -v j="$j" -v lim="$CENSUS_MAX_LOAD" 'BEGIN { sub(/.*other_vm_load_max=/, "", j); exit !(j + 0 > lim) }' \
        && echo other_vm_load
    fi
  fi
  return 0
}
