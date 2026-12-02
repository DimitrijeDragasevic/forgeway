#!/usr/bin/env bash
# Fault tests: inject one fault at a time and expect the named check to fail.
#
#   tests/faults.sh        the host-side rules, offline: dirty tree, failed machine
#                          sample, a planted name, the names folder's manifest, the
#                          slice scanned with the sample's names, the commit check,
#                          the slice hash, a word outside the vocabulary
#   tests/faults.sh --vm   also six quick runs of the sample in the VM, each with one
#                          fault: wrong item count, failing prepare hook, a write outside
#                          the profile's tables, a wrong count of tables that differ in
#                          their clock columns, a prepare hook that writes a random value,
#                          the route left open
#   tests/faults.sh --vm-b [CASE...]
#                          also quick runs of stage B in mf-real-app-b, one per case:
#                          copy-left (a copy left running), copy-route-open (a copy's route
#                          left open), microvm-left (a microVM copy left running),
#                          copy-db-stopped (a copy's own database server stopped before
#                          its write); with no case named, all four and then the cases
#                          of --vm-reach. Each
#                          case takes 5 to 10 minutes, so a time-limited step runs one.
#                          Every case needs MF_UFFD_HANDLER, as run.sh does for fc and fc_both.
#   tests/faults.sh --vm-reach
#                          only the route probes given a way out, in mf-real-app-b
#                          (guest/fault-reach.sh): from a container on each of Docker's
#                          bridges and from a copy's namespace they read "reached" and the
#                          check fails; with the way out gone and the route closed again,
#                          net.sh check passes
#
# Prints one "PASS|FAIL <fault>: <expectation>" line per test; exits 1 if any failed.
set -uo pipefail
SLICE=$(cd "$(dirname "$0")/.." && pwd -P)
# shellcheck source=../lib.sh
. "$SLICE/lib.sh"
VM_B_CASES=(copy-left copy-route-open microvm-left copy-db-stopped)
# The cases --vm-b runs; any other argument is refused before a test runs.
vm_b_cases=() vm_b_reach=0
if [[ ${1:-} == --vm-b ]]; then
  vm_b_cases=("${@:2}")
  if ((${#vm_b_cases[@]} == 0)); then vm_b_cases=("${VM_B_CASES[@]}") vm_b_reach=1; fi
  for c in "${vm_b_cases[@]}"; do
    if [[ " ${VM_B_CASES[*]} " != *" $c "* ]]; then
      echo "faults: --vm-b takes cases from: ${VM_B_CASES[*]}" >&2
      exit 2
    fi
  done
elif (($# > 1)); then
  echo "faults: only --vm-b takes cases" >&2
  exit 2
fi
# case: --vm-b runs it (bash 3.2 counts an empty array as unset under set -u)
vm_b() { ((${#vm_b_cases[@]})) && [[ " ${vm_b_cases[*]} " == *" $1 "* ]]; }
WORK=$(mktemp -d "${TMPDIR:-/tmp}/mf-faults.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
failures=0
result() {  # ok label
  if [[ $1 == 1 ]]; then echo "PASS $2"; else echo "FAIL $2"; failures=$((failures + 1)); fi
}
has() { grep -qx "$1" <<<"$2" && echo 1 || echo 0; }

# ------------------------------------------------------------------ acceptance rules
good() {  # the facts of a run that is accepted
  MODE=full STAGE_RC=0 LEAK_RC=0 VOCAB_RC=0 SLEPT=none POWER_END=ac SAMPLES=$WORK/samples-good VM=mf-real-app \
    DIRTY_START=0 DIRTY_END=0 FAULT='' "$@"
}
printf '10:00:00 ok power=ac mf-real-app=Running mf-compute-fork=Stopped\n10:00:30 ok power=ac mf-real-app=Running\n' > "$WORK/samples-good"
r=$(good reject_reasons)
result "$([[ -z $r ]] && echo 1 || echo 0)" "no fault: a clean full run is accepted"

r=$(good env DIRTY_START=1 bash -c ". '$SLICE/lib.sh'; reject_reasons")
result "$(has slice_not_committed "$r")" "dirty tree: a full run with uncommitted slice files is rejected (slice_not_committed)"

# A fresh repository whose slice holds only an ignored file is clean, with no commit.
repo=$WORK/repo; mkdir -p "$repo/s"; git -C "$repo" init -q; echo f > "$repo/.gitignore"; echo a > "$repo/s/f"
n0=$(SLICE=$repo/s slice_dirty); echo b > "$repo/s/new"; n1=$(SLICE=$repo/s slice_dirty)
result "$([[ $n0 == 0 && $n1 == 1 ]] && echo 1 || echo 0)" "dirty tree: an untracked slice file counts as uncommitted"

printf '10:00:00 ok power=ac mf-real-app=Running\n10:00:30 failed power=ac\n' > "$WORK/samples-failed"
r=$(good env SAMPLES="$WORK/samples-failed" bash -c ". '$SLICE/lib.sh'; reject_reasons")
result "$(has machine_sample_failed "$r")" "failed machine sample: a full run is rejected (machine_sample_failed)"

printf '10:00:00 ok power=ac mf-real-app=Stopped\n' > "$WORK/samples-notrunning"
r=$(good env SAMPLES="$WORK/samples-notrunning" bash -c ". '$SLICE/lib.sh'; reject_reasons")
result "$(has machine_not_running "$r")" "machine sample without the VM Running: rejected (machine_not_running)"

printf '10:00:00 ok power=ac mf-real-app=Running mf-database-fork=Running\n' > "$WORK/samples-other"
r=$(good env SAMPLES="$WORK/samples-other" bash -c ". '$SLICE/lib.sh'; reject_reasons")
result "$(has other_machine_running "$r")" "another machine Running: rejected (other_machine_running)"

# ------------------------------------------------------------------ the guest's state, start to end
# guard_reasons compares guest/aptquiet.py guard's output at the stage's start and end.
gs() {  # FILE BOOT DPKG [POSTGRES...]: one guard output
  local f=$WORK/$1; printf 'boot %s\ndpkg %s\napt 0\n' "$2" "$3" > "$f"; shift 3
  for p in "$@"; do echo "postgres $p" >> "$f"; done
}
H1=$(printf '%064d' 1) H2=$(printf '%064d' 2)
gs g-start b1 "$H1" 300:777; gs g-same b1 "$H1" 300:777 400:900
gs g-boot b2 "$H1" 300:777; gs g-pkg b1 "$H2" 300:777; gs g-pg b1 "$H1" 300:778
gs g-unread unreadable "$H1" 300:777; : > "$WORK/g-empty"
gr() { guard_reasons "$WORK/$1" "$WORK/$2" | paste -sd ' ' -; }
result "$([[ -z $(gr g-start g-same) ]] && echo 1 || echo 0)" \
  "guard: the same boot, packages and postmasters are no change (a postmaster started by the stage is none either)"
result "$([[ $(gr g-start g-boot) == guest_rebooted && $(gr g-start g-pkg) == packages_changed ]] && echo 1 || echo 0)" \
  "guard: another boot ID is guest_rebooted; another dpkg status hash is packages_changed"
result "$([[ $(gr g-start g-pg) == postgres_restarted ]] && echo 1 || echo 0)" \
  "guard: a start's postmaster with another start time at the end is postgres_restarted"
result "$([[ $(gr g-start g-unread) == guard_unreadable && $(gr g-start g-empty) == guard_unreadable \
  && $(gr g-start g-missing) == guard_unreadable && $(gr g-empty g-start) == guard_unreadable ]] && echo 1 || echo 0)" \
  "guard: a fact not read, an empty or a missing output is guard_unreadable"
r=$(good env MODE=quick GUARD_START="$WORK/g-start" GUARD_END="$WORK/g-pkg" bash -c ". '$SLICE/lib.sh'; reject_reasons")
result "$(has packages_changed "$r")" "guard: a quick run whose packages changed is rejected too (packages_changed)"
r=$(good env GUARD_START="$WORK/g-start" GUARD_END="$WORK/g-same" bash -c ". '$SLICE/lib.sh'; reject_reasons")
result "$([[ -z $r ]] && echo 1 || echo 0)" "guard: a full run whose guest did not change is accepted"

# ------------------------------------------------------------------ core dumps (README "Core dumps")
# The journal's crashes during the stage (CORES_STAGE) and during the rest of the run
# outside its windows (CORES_OUTSIDE), and the handler at the stage's end (CORE_HANDLER_END).
cr_cores() { good env "$@" bash -c ". '$SLICE/lib.sh'; reject_reasons" | paste -sd ' ' -; }
result "$([[ -z $(cr_cores CORES_STAGE=0 CORES_OUTSIDE=0 CORE_HANDLER_END=kept) && -z $(cr_cores) ]] && echo 1 || echo 0)" \
  "cores: no crash during the stage or the rest of the run and the handler kept is accepted; unset is none"
result "$([[ $(cr_cores CORES_STAGE=1 CORES_OUTSIDE=0) == core_dump_during_stage && $(cr_cores CORES_STAGE=0 CORES_OUTSIDE=2) == core_dump_during_run \
  && $(cr_cores CORES_STAGE=1 CORES_OUTSIDE=1) == 'core_dump_during_stage core_dump_during_run' ]] && echo 1 || echo 0)" \
  "cores: a crash during the stage is core_dump_during_stage, one during the rest of the run core_dump_during_run"
result "$([[ $(cr_cores CORES_STAGE=unreadable CORES_OUTSIDE=unreadable) == core_journal_unreadable \
  && $(cr_cores CORES_STAGE=0 CORES_OUTSIDE=unreadable) == core_journal_unreadable \
  && $(cr_cores CORES_STAGE=unreadable CORES_OUTSIDE=0) == core_journal_unreadable ]] && echo 1 || echo 0)" \
  "cores: a journal that cannot be read for either count is core_journal_unreadable, named once"
result "$([[ $(cr_cores CORE_HANDLER_END=not_kept) == core_handler_not_kept && $(cr_cores CORE_HANDLER_END=) == core_handler_not_kept ]] \
  && echo 1 || echo 0)" "cores: a handler not kept to the stage's end, or not stated, is core_handler_not_kept"

# ------------------------------------------------------------------ stage B's census of the host's VMs
# The census is the measurements lib's (../lib/vm-census.sh): its own tests prove how it
# samples, joins intervals and judges, including the limit's boundary. Here, how stage
# B's reject_reasons takes its reasons. Samples are written in the helper's format, with
# loads set as shares of the limit the helper prints, so a change of the limit needs no
# change here.
r=$(bash "$SLICE/../lib/test-vm-census.sh" 2>&1); rc=$?
result "$([[ $rc == 0 ]] && echo 1 || echo 0)" "census: the census helper's own tests pass (../lib/test-vm-census.sh)"
LIMIT=$(bash "$VM_CENSUS" limit)
cen() {  # FILE then samples "EPOCH CPU_OTHER1 CPU_OTHER2 [CPU_OTHER3]", or "EPOCH failed"
  local f=$1 e a b c; shift
  : > "$f"
  for l in "$@"; do
    read -r e a b c <<<"$l"
    if [[ $a == failed ]]; then echo "census $e 2026-11-26 10:00:00 failed ps failed" >> "$f"; continue; fi
    { echo "census $e 2026-11-26 10:00:00 ok"
      echo "vm 900 1800000000 2027-01-15 09:00:00 $((e - 1800000000)).00 8126464 own"
      echo "vm 100 1799000000 2027-01-03 18:13:20 $a 204800 other"
      echo "vm 200 1799000000 2027-01-03 18:13:20 $b 409600 other"
      [[ -z $c ]] || echo "vm 300 1799500000 2027-01-09 09:06:40 $c 1024 other"; } >> "$f"
  done
}
cpu() { awk -v s="$1" -v l="$LIMIT" -v t="$2" 'BEGIN { printf "%.2f", 50 + s * l * t }'; }  # 50 s plus SHARE of the limit over T s
cr() { good env SAMPLES="$WORK/samples-good" CENSUS="$1" "${@:2}" bash -c ". '$SLICE/lib.sh'; reject_reasons"; }
cen "$WORK/c-quiet" "1800000000 50.00 7.00" "1800000030 $(cpu 0.3 30) 7.00" "1800000060 $(cpu 0.6 30) 7.00"
cen "$WORK/c-busy" "1800000000 50.00 7.00" "1800000030 $(cpu 0.6 30) 7.00" "1800000060 $(cpu 1.2 30) $(cpu 0.6 30)"
cen "$WORK/c-new" "1800000000 50.00 7.00" "1800000030 50.00 7.00 5.00"
cen "$WORK/c-failed" "1800000000 50.00 7.00" "1800000015 failed" "1800000030 50.00 7.00"
result "$([[ -z $(cr "$WORK/c-quiet") && $(cr "$WORK/c-busy") == other_vm_cpu && $(cr "$WORK/c-new") == new_vm \
  && $(cr "$WORK/c-failed") == census_failed ]] && echo 1 || echo 0)" \
  "census: a full stage B run takes the helper's reasons, written other_vm_cpu, new_vm and census_failed; a quiet host is accepted"
result "$([[ $(cr "$WORK/absent") == census_failed && $(cr /dev/null) == census_failed ]] && echo 1 || echo 0)" \
  "census: a census file the helper cannot judge (missing, or with no sample) rejects a full run (census_failed)"
result "$([[ -z $(cr "$WORK/c-busy" MODE=quick) && -z $(cr '') ]] && echo 1 || echo 0)" \
  "census: a quick run, and a run with no census (stages A, C and D), are not judged by it"
census_repo=$WORK/census-repo; mkdir -p "$census_repo/s" "$census_repo/lib"; git -C "$census_repo" init -q
echo a > "$census_repo/s/f"; echo b > "$census_repo/lib/vm-census.sh"; git -C "$census_repo" add -A
git -C "$census_repo" -c user.name=t -c user.email=t@t commit -qm fixture
h0=$(SLICE=$census_repo/s helper_dirty); echo c >> "$census_repo/lib/vm-census.sh"
h1=$(SLICE=$census_repo/s helper_dirty); s1=$(SLICE=$census_repo/s slice_dirty)
result "$([[ $h0 == 0 && $h1 == 1 && $s1 == 0 ]] && echo 1 || echo 0)" \
  "census: a change to ../lib/vm-census.sh counts for stage B's clean-tree check, not as a slice file"
# census_sample under set -e, with a stand-in for the helper (CEN_HELPER: ok, its own
# failed line and exit 1, killed before printing, killed after a partial sample; each
# call is logged to CEN_CALLS).
export CEN_CALLS=$WORK/census-standin-calls
cat > "$WORK/census-standin" <<'EOF'
echo "$*" >> "$CEN_CALLS"
case $CEN_HELPER in
  ok) printf 'census 1800000030 2026-11-26 10:00:30 ok\nvm 900 1800000000 2027-01-15 09:00:00 30.00 8126464 own\n' ;;
  failed) echo 'census 1800000030 2026-11-26 10:00:30 failed ps failed'; exit 1 ;;
  killed) exit 137 ;;
  partial) echo 'census 1800000030 2026-11-26 10:00:30 ok'; exit 137 ;;
esac
EOF
cs() {  # CEN_HELPER: the census file census_sample leaves, and its exit
  rm -f "$WORK/cs"
  CEN_HELPER=$1 CENSUS=$WORK/cs VM=mf-real-app-b bash -ec ". '$SLICE/lib.sh'; VM_CENSUS='$WORK/census-standin'; census_sample; echo went-on" \
    >/dev/null 2>&1 && cat "$WORK/cs" 2>/dev/null
}
failed_line='^census [0-9]+ [0-9-]+ [0-9:]+ failed sample aborted, exit 137$'
ok_s=$(cs ok); own_s=$(cs failed); killed_s=$(cs killed); partial_s=$(cs partial)
result "$([[ $ok_s == "census 1800000030 2026-11-26 10:00:30 ok"$'\n'* && $(grep -c . <<<"$ok_s") == 2 \
  && $own_s == 'census 1800000030 2026-11-26 10:00:30 failed ps failed' \
  && $(grep -c . <<<"$killed_s") == 1 && $(grep -cE "$failed_line" <<<"$killed_s") == 1 \
  && $(sed -n 1p <<<"$partial_s") == 'census 1800000030 2026-11-26 10:00:30 ok' && $(grep -cE "$failed_line" <<<"$partial_s") == 1 \
  && $(cat "$CEN_CALLS") == "$(printf 'sample mf-real-app-b\n%.0s' 1 2 3 4)" ]] && echo 1 || echo 0)" \
  "census: a sample is appended whole; a helper killed without its failed line leaves a failed line (sample aborted, exit 137), and the run goes on"
rm -f "$CEN_CALLS"; CEN_HELPER=ok CENSUS='' bash -ec ". '$SLICE/lib.sh'; VM_CENSUS='$WORK/census-standin'; census_sample"
result "$([[ $? == 0 && ! -e $CEN_CALLS ]] && echo 1 || echo 0)" "census: with no census file (stages A, C and D) no sample is taken"
went=$(CEN_HELPER=ok CENSUS=$WORK/no-such-folder/census VM=mf-real-app-b bash -ec ". '$SLICE/lib.sh'; VM_CENSUS='$WORK/census-standin'; census_sample; echo went-on" 2>/dev/null)
result "$([[ $went == went-on ]] && echo 1 || echo 0)" "census: a census file that cannot be written does not stop a run under set -e"
cen "$WORK/c-killed" "1800000000 50.00 7.00"; CEN_HELPER=killed CENSUS=$WORK/c-killed VM=mf-real-app bash -c ". '$SLICE/lib.sh'; VM_CENSUS='$WORK/census-standin'; census_sample"
cen "$WORK/c-after" "1800000060 50.00 7.00"; cat "$WORK/c-after" >> "$WORK/c-killed"
killed_report=$(bash "$VM_CENSUS" report mf-real-app "$WORK/c-killed")  # exits 1: a reject
result "$([[ $(cr "$WORK/c-killed") == census_failed ]] \
  && grep -qE '^  failed sample at [0-9:]+ \(sample aborted, exit 137\)$' <<<"$killed_report" && echo 1 || echo 0)" \
  "census: a killed sample between two good ones rejects a full run (census_failed) instead of joining their intervals"

# ------------------------------------------------------------------ data disk
# data_disk_listed with a stand-in limactl that, as Lima 2.3, takes only --json and prints
# a JSON object per disk (DISK_LIST: listed writes the disk, waits, and writes more, so a
# reader that stopped at the match kills it with SIGPIPE; missing lists other disks only;
# none lists nothing; malformed ends in an object cut off; fail exits 1).
mkdir -p "$WORK/disk-bin"
cat > "$WORK/disk-bin/limactl" <<'EOF'
#!/bin/bash
[[ "$1 $2" == 'disk list' ]] || exit 97
[[ $# == 3 && $3 == --json ]] || { echo "unknown flag: $3" >&2; exit 1; }   # Lima 2.3: --json only
d() { echo "{\"name\":\"$1\",\"size\":1,\"format\":\"raw\",\"instance\":\"\"}"; }
case $DISK_LIST in
  listed) d other-data; d mf-real-app-b-data; /bin/sleep 0.3; for i in $(seq 1 2000); do d "more-disk-$i"; done ;;
  missing) d other-data; d mf-real-app-b-data-old ;;
  none) ;;
  malformed) d other-data; echo '{"name":"mf-real-app-b-data"' ;;
  fail) exit 1 ;;
esac
EOF
chmod +x "$WORK/disk-bin/limactl"
dl() {  # DISK_LIST: data_disk_listed's exit for mf-real-app-b-data
  DISK_LIST=$1 DATA_DISK=mf-real-app-b-data PATH="$WORK/disk-bin:$PATH" \
    bash -c "set -euo pipefail; . '$SLICE/lib.sh'; rc=0; data_disk_listed || rc=\$?; echo \$rc"
}
# The form the fix replaced, to prove the stand-in kills it ($g keeps tests/pipe-guard.sh
# from flagging this one deliberate case).
g='grep'
piped=$(DISK_LIST=listed PATH="$WORK/disk-bin:$PATH" bash -c \
  "set -o pipefail; limactl disk list --json | $g -q '\"mf-real-app-b-data\"'; echo \$?")
result "$([[ $piped != 0 && $(dl listed) == 0 && $(dl missing) == 1 && $(dl none) == 1 && $(dl fail) == 2 \
  && $(dl malformed) == 2 ]] && echo 1 || echo 0)" \
  "data disk: a listed disk is found though a reader that stopped at it would kill limactl (that pipe exits $piped), a missing one and an empty listing are not, a failed listing and one that is not JSON are told apart"
# The class of that bug: no code of the slice pipes into a reader that stops early.
guard=$(bash "$SLICE/tests/pipe-guard.sh" 2>&1); rc=$?
result "$([[ $rc == 0 ]] && echo 1 || echo 0)" "pipe guard: no pipe into grep -q, grep -m, grep -l or head (tests/pipe-guard.sh)"
((rc == 0)) || grep '^FAIL' <<<"$guard"

# ------------------------------------------------------------------ leak check
names=$WORK/names; mkdir "$names"
printf 'qzxwidget_vault\nkind\nqzx_spared_col\n' > "$names/catalog.txt"
printf 'api\nqzxlookup\n' > "$names/profile.txt"
printf 'Kestrelmoor\n' > "$names/private.txt"
printf 'kestrelmoor\nQzxSpared-Col\n' > "$names/allow.txt"   # never covers a private name
manifest() { local d=${1:-$names} f; for f in catalog profile private allow; do
  echo "$f.txt $(grep -c '' "$d/$f.txt") $(shasum -a 256 "$d/$f.txt" | cut -c1-64)"; done > "$d/manifest.txt"; }
manifest
# The leak check's own lines go into a run's output folder (run.sh keeps all but the
# "unreadable" ones), so each line it prints must be in the vocabulary.
in_vocab() { grep -v '^unreadable' "$WORK/out" > "$WORK/out.kept"
  "$SLICE/vocab-check.sh" files "$WORK/out.kept" > /dev/null 2>&1 && echo 1 || echo 0; }
mkdir "$WORK/scan"
echo "plain words: kind, api, the price of a widget" > "$WORK/scan/clean.txt"
"$SLICE/leak-check.sh" "$names" files "$WORK/scan" > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && grep -qx 'hits: 0' "$WORK/out" && [[ $(in_vocab) == 1 ]] && echo 1 || echo 0)" \
  "no planted name: the leak check passes, its lines in the vocabulary"

echo "a line with xxQzxWidget-Vaultyy inside" > "$WORK/scan/planted.txt"
"$SLICE/leak-check.sh" "$names" files "$WORK/scan" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" "name planted inside other letters: the leak check fails"
rm "$WORK/scan/planted.txt"

echo "a line with qzxsparedcol inside" > "$WORK/scan/spared.txt"
"$SLICE/leak-check.sh" "$names" files "$WORK/scan" > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && grep -qx 'hits: 0' "$WORK/out" && echo 1 || echo 0)" "catalog name on the allow list in another spelling: not a hit"
rm "$WORK/scan/spared.txt"

echo "seen at kestrelmoor today" > "$WORK/scan/private.txt"
"$SLICE/leak-check.sh" "$names" files "$WORK/scan" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" "private name planted, though on the allow list: the leak check fails"
rm "$WORK/scan/private.txt"

# Ordinary words pass by rule, with an empty allow list: the six computing words the
# first real profile had to allow, in other spellings and as plurals, an English
# plural ending in "es", and a key named after a generic word. A distinctive name, a
# generic word or "id" joined to distinctive letters, an English word inflected other
# than as a plural, and a key named after a word only the dictionary holds stay
# checked.
gn=$WORK/names-generic; mkdir "$gn"
printf 'Auth\nemail\nmetaData\nrow_count\nchecksum\nFileName\nqzxbrindle\nqzxvorn_email\nwalruses\nWebhook_ID\nqzxvorn_id\nthawings\nWalrus_ID\n' > "$gn/catalog.txt"
printf 'check-sums\nemails\n' > "$gn/profile.txt"; : > "$gn/private.txt"; : > "$gn/allow.txt"; manifest "$gn"
gs=$WORK/scan-generic; mkdir "$gs"
echo "auth, emails, meta_data, Row-Count, rowcount, check_sum, file-names, walruses, webhook_ids; an email to qzxvorn, a brindle" > "$gs/words.txt"
"$SLICE/leak-check.sh" "$gn" files "$gs" > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && grep -qx 'hits: 0' "$WORK/out" && grep -qx 'database catalog names: 13, of which 5 checked' "$WORK/out" \
  && grep -qx 'profile path segment names: 2, of which 0 checked' "$WORK/out" && echo 1 || echo 0)" \
  "generic computing words, English plurals and a key named after a generic word, no allow list: not checked, no hit"
echo "a line with xxQZXBrindleyy inside" > "$gs/planted.txt"
"$SLICE/leak-check.sh" "$gn" files "$gs" > "$WORK/out" 2> "$WORK/hits"
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -q ' catalog#7$' "$WORK/hits" && echo 1 || echo 0)" \
  "distinctive name planted beside the generic words, no allow list: the leak check fails"
echo "the QzxVorn-Email field" > "$gs/planted.txt"
"$SLICE/leak-check.sh" "$gn" files "$gs" > "$WORK/out" 2> "$WORK/hits"
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -q ' catalog#8$' "$WORK/hits" && echo 1 || echo 0)" \
  "generic word inside a distinctive compound name, planted: the leak check fails"
echo "the Thawings were late" > "$gs/planted.txt"
"$SLICE/leak-check.sh" "$gn" files "$gs" > "$WORK/out" 2> "$WORK/hits"
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -q ' catalog#12$' "$WORK/hits" && echo 1 || echo 0)" \
  "English word inflected other than as a plural, on neither list, planted: the leak check fails"
echo "the walrus_ids column" > "$gs/planted.txt"
"$SLICE/leak-check.sh" "$gn" files "$gs" > "$WORK/out" 2> "$WORK/hits"
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -q ' catalog#13$' "$WORK/hits" && echo 1 || echo 0)" \
  "key named after a word only the dictionary holds, planted: the leak check fails"
rm -r "$gn" "$gs"

echo "planted" > "$WORK/scan/locked.txt"; chmod 000 "$WORK/scan/locked.txt"
"$SLICE/leak-check.sh" "$names" files "$WORK/scan" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'unreadable files: 1' "$WORK/out" && echo 1 || echo 0)" "unreadable file: the leak check fails"
chmod 600 "$WORK/scan/locked.txt"; rm "$WORK/scan/locked.txt"

echo "extra" >> "$names/catalog.txt"
"$SLICE/leak-check.sh" "$names" files "$WORK/scan" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx "names lists: the copies differ from the machine's manifest" "$WORK/out" \
  && [[ $(in_vocab) == 1 ]] && echo 1 || echo 0)" "names copy differs from the machine's manifest: the leak check fails, its line in the vocabulary"
manifest

# A names folder without a manifest, or with one that leaves a list out, is refused.
mv "$names/manifest.txt" "$WORK/manifest.kept"
"$SLICE/leak-check.sh" "$names" files "$WORK/scan" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx "names lists: no manifest" "$WORK/out" && [[ $(in_vocab) == 1 ]] && echo 1 || echo 0)" \
  "names folder without a manifest: the leak check fails, its line in the vocabulary"
grep -v '^allow.txt ' "$WORK/manifest.kept" > "$names/manifest.txt"
"$SLICE/leak-check.sh" "$names" files "$WORK/scan" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx "names lists: not each of the lists is named exactly once in the manifest" "$WORK/out" \
  && [[ $(in_vocab) == 1 ]] && echo 1 || echo 0)" "manifest that leaves a list out: the leak check fails, its line in the vocabulary"
mv "$WORK/manifest.kept" "$names/manifest.txt"

# A file's path is read as text from the folder named down (a file named on its own:
# its name). The folder named here holds a checked name itself, which is above what is
# read and gives no hit.
pr=$WORK/qzxwidget_vault-root; mkdir -p "$pr/plain"; echo "plain words" > "$pr/plain/clean.txt"
"$SLICE/leak-check.sh" "$names" files "$pr" "$pr/plain/clean.txt" > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && grep -qx 'hits: 0' "$WORK/out" && echo 1 || echo 0)" \
  "a checked name above the folder or file named: not read, no hit"
echo "plain words" > "$pr/plain/xQzxWidget-Vaulty.txt"
"$SLICE/leak-check.sh" "$names" files "$pr" > "$WORK/out" 2> "$WORK/hits"
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -q ':path catalog#1$' "$WORK/hits" && echo 1 || echo 0)" \
  "files scan, a catalog name only in a file's name: fails"
rm "$pr/plain/xQzxWidget-Vaulty.txt"
mkdir "$pr/kestrelmoor"; echo "plain words" > "$pr/kestrelmoor/clean.txt"
"$SLICE/leak-check.sh" "$names" files "$pr" > "$WORK/out" 2> "$WORK/hits"
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -q ':path private#1$' "$WORK/hits" && echo 1 || echo 0)" \
  "files scan, a private name only in a folder of a file's path: fails"
"$SLICE/leak-check.sh" --exclude "$pr/kestrelmoor" "$names" files "$pr" > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && grep -qx 'hits: 0' "$WORK/out" && grep -qx "files excluded as the profile's own: 1" "$WORK/out" \
  && echo 1 || echo 0)" "files scan, that folder excluded: its files and their paths are not read"
# A file reached a second time has that path read too, its content once: named on its
# own (its name is read), then in the folder named above it.
"$SLICE/leak-check.sh" "$names" files "$pr/kestrelmoor/clean.txt" "$pr" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -qx 'files scanned: 2' "$WORK/out" && echo 1 || echo 0)" \
  "files scan, a file named and then a folder above it: the second path is read too, the content once"
rm -r "$pr/kestrelmoor"
# A symbolic link is listed: its own path and its text are read.
mkdir "$pr/links"; ln -s ../plain/clean.txt "$pr/links/kestrelmoor"
"$SLICE/leak-check.sh" "$names" files "$pr/links" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -qx 'files scanned: 1' "$WORK/out" && echo 1 || echo 0)" \
  "files scan, a link whose own name holds a private name: listed and fails"
rm "$pr/links/kestrelmoor"; echo "plain words" > "$WORK/xqzxwidget_vaulty.txt"; ln -s "$WORK/xqzxwidget_vaulty.txt" "$pr/links/a"
"$SLICE/leak-check.sh" "$names" files "$pr/links" > "$WORK/out" 2> "$WORK/hits"
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -q ':link catalog#1$' "$WORK/hits" && echo 1 || echo 0)" \
  "files scan, a catalog name only in the text of a link to a file outside the folder: fails"
rm "$pr/links/a" "$WORK/xqzxwidget_vaulty.txt"; ln -s nowhere "$pr/links/b"
"$SLICE/leak-check.sh" "$names" files "$pr/links" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'unreadable files: 1' "$WORK/out" && echo 1 || echo 0)" \
  "files scan, a link that leads nowhere: unreadable, fails"
# A link to a folder is unreadable, also when it is named with a trailing slash: the
# folder it leads to is not listed through it.
rm "$pr/links/b"; ln -s ../plain "$pr/links/to-folder"
for p in "$pr/links/to-folder" "$pr/links/to-folder/" "$pr/links/to-folder//"; do
  "$SLICE/leak-check.sh" "$names" files "$p" > "$WORK/out" 2>/dev/null
  echo "$? $(grep -E '^(unreadable files|files scanned):' "$WORK/out" | tr '\n' ' ')"
done > "$WORK/slash"
result "$([[ $(sort -u "$WORK/slash") == "1 unreadable files: 1 files scanned: 0 " ]] && echo 1 || echo 0)" \
  "files scan, a link to a folder, with a trailing slash or none: unreadable, fails, not listed through"
rm "$pr/links/to-folder"
# What lies in a folder to exclude is not read: a file there that cannot be read
# passes, and of a link outside it that leads into it, the link's path and text are
# read, not the file it leads to.
mkdir "$pr/own"; echo "a qzxwidget_vault line" > "$pr/own/named.txt"
echo "plain words" > "$pr/own/locked.txt"; chmod 000 "$pr/own/locked.txt"; ln -s ../own/named.txt "$pr/links/c"
"$SLICE/leak-check.sh" --exclude "$pr/own" "$names" files "$pr" > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && grep -qx 'hits: 0' "$WORK/out" && grep -qx 'unreadable files: 0' "$WORK/out" \
  && grep -qx "files excluded as the profile's own: 2" "$WORK/out" && echo 1 || echo 0)" \
  "files scan, an unreadable file in an excluded folder and a link into it: neither file is read, passes"
chmod 600 "$pr/own/locked.txt"
"$SLICE/leak-check.sh" --exclude "$pr/none" "$names" files "$pr" > "$WORK/out" 2> "$WORK/err"
result "$([[ $? == 2 ]] && grep -qx 'leak check: a folder to exclude cannot be entered' "$WORK/err" && echo 1 || echo 0)" \
  "a folder to exclude that cannot be entered: refused, exit 2"
rm -r "$pr"

# The slice scanned as run.sh scans it after a sample run, with the sample's profile
# and application excluded, holds none of the sample's names. The names are decoded
# from sample/profile/leak-names.txt (hexadecimal, in the excluded folder), so no name
# has to be written anywhere a scan reads it as text.
sn=$WORK/sample-names; mkdir "$sn"
for f in $NAMES_LISTS; do decode_names "$SLICE/sample/profile/leak-names.txt" "$f" > "$sn/$f.txt"; done
manifest "$sn"
sample_tree() { "$SLICE/leak-check.sh" --exclude "$SLICE/sample/profile" --exclude "$SLICE/sample/app" "$sn" tree "$@" \
  > "$WORK/out" 2> "$WORK/hits"; }
sample_tree
result "$([[ $? == 0 ]] && grep -qx 'hits: 0' "$WORK/out" && grep -q '^database catalog names: [1-9]' "$WORK/out" \
  && [[ $(in_vocab) == 1 ]] && echo 1 || echo 0)" "the slice with the sample's names: no hit outside the sample's profile and application"
sed 's/^/  hit at /' "$WORK/hits"
# The same scan finds the sample's longest name planted in a file it reads.
mkdir "$WORK/scan-sample"
awk 'length > length(n) { n = $0 } END { print "a line with x" toupper(n) "y inside" }' "$sn/catalog.txt" \
  > "$WORK/scan-sample/planted.txt"
sample_tree "$WORK/scan-sample"
result "$([[ $? == 1 ]] && grep -q '^hits: [1-9]' "$WORK/out" && echo 1 || echo 0)" "a sample name planted in a scanned file: the same scan fails"

# ------------------------------------------------------------------ commit check
# A scratch repository with the two checks and the generic words in its slice: main
# holds them, the branch adds commits on top. commit-check.sh scans BASE..HEAD and the
# slice's working tree.
cc=$WORK/cc; mkdir -p "$cc/s"; cp "$SLICE/leak-check.sh" "$SLICE/commit-check.sh" "$SLICE/generic-words.txt" "$cc/s/"
gitc() { git -C "$cc" "$@"; }
# commit MESSAGE: commits the index onto the current branch; fast-import needs no git
# identity. AUTHOR and COMMITTER ("name <email>") set the commit's identities, MERGE a
# second parent.
commit() {
  local br parent
  br=$(gitc symbolic-ref HEAD); parent=$(gitc rev-parse -q --verify HEAD)
  { printf 'commit %s\n' "$br"
    [[ -z ${AUTHOR:-} ]] || printf 'author %s 0 +0000\n' "$AUTHOR"
    printf 'committer %s 0 +0000\ndata %d\n%s\n' "${COMMITTER:-t <t@t>}" "${#1}" "$1"
    [[ -z $parent ]] || echo "from $parent"
    [[ -z ${MERGE:-} ]] || echo "merge $MERGE"
    echo deleteall
    gitc ls-files -s | awk -F '\t' '{ split($1, m, " "); print "M " m[1] " " m[2] " " $2 }'
  } | gitc fast-import --quiet
}
gitc init -q -b main; gitc add -A; commit base; gitc checkout -qb slice
echo "plain words" > "$cc/s/notes.txt"; gitc add -A; commit "a clean commit"
"$cc/s/commit-check.sh" "$names" > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && grep -qx 'commit check: passed' "$WORK/out" && grep -qx '  commits read: 1' "$WORK/out" \
  && echo 1 || echo 0)" "commit check, clean branch and tree: passes and says it read 1 commit"
# After the merge, on main, the default base gives an empty range; it must not pass.
"$cc/s/commit-check.sh" "$names" HEAD > "$WORK/out" 2>&1
result "$([[ $? == 1 ]] && grep -qx '  commits read: 0' "$WORK/out" && grep -q 'name the base' "$WORK/out" && echo 1 || echo 0)" \
  "commit check, a range with no commit: fails and asks for the base"
AUTHOR='Kestrelmoor <a@a>' commit "a commit by a made-up author"
"$cc/s/commit-check.sh" "$names" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx '  hits: 1' "$WORK/out" && echo 1 || echo 0)" "commit check, private name as a commit's author: fails"
gitc reset -q --hard HEAD~1
AUTHOR='t <t@t>' COMMITTER='t <t@kestrelmoor.example>' commit "a commit with a made-up committer address"
"$cc/s/commit-check.sh" "$names" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx '  hits: 1' "$WORK/out" && echo 1 || echo 0)" "commit check, private name in the committer's address: fails"
gitc reset -q --hard HEAD~1
printf 'bin\0ary qzxwidget_vault\n' > "$cc/s/blob.bin"; gitc add -A; commit "a binary file"
gitc rm -q "$cc/s/blob.bin"; commit "binary file taken out again"
"$cc/s/commit-check.sh" "$names" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && echo 1 || echo 0)" "commit check, catalog name in a binary file taken out by a later commit: fails"
gitc reset -q --hard HEAD~2
# A merge whose own result adds a file that neither parent has. Only the range is
# scanned, and no later commit takes the file out, so the merge's own diff is the one
# place the name shows.
tip=$(gitc rev-parse HEAD); gitc checkout -q -b side; commit "a side commit"; side=$(gitc rev-parse HEAD)
gitc checkout -q slice
echo "a qzxwidget_vault line" > "$cc/s/merged.txt"; gitc add -A; MERGE=$side commit "a merge"
"$cc/s/leak-check.sh" "$names" range main..HEAD > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, catalog name added by a merge itself: fails"
gitc reset -q --hard "$tip"; gitc branch -q -D side
# A merge's combined diff shows no content for a binary file, even as text; the scan
# reads the file as the merge left it. First a binary file neither parent has.
gitc checkout -q -b side; commit "a side commit"; side=$(gitc rev-parse HEAD)
gitc checkout -q slice
printf 'bin\0ary qzxwidget_vault\n' > "$cc/s/merged.bin"; gitc add -A; MERGE=$side commit "a merge"
"$cc/s/leak-check.sh" "$names" range main..HEAD > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, catalog name in a binary file a merge adds: fails"
gitc reset -q --hard "$tip"; gitc branch -q -D side
# Then a binary file both parents changed, which the merge settles with a name in it.
printf 'v0\0\n' > "$cc/s/both.bin"; gitc add -A; commit "a binary file"
gitc checkout -q -b side; printf 'v1\0\n' > "$cc/s/both.bin"; gitc add -A; commit "a side change"; side=$(gitc rev-parse HEAD)
gitc checkout -q slice; printf 'v2\0\n' > "$cc/s/both.bin"; gitc add -A; commit "a change"
printf 'v3\0 qzxwidget_vault\n' > "$cc/s/both.bin"; gitc add -A; MERGE=$side commit "a merge"
"$cc/s/leak-check.sh" "$names" range main..HEAD > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, catalog name in a binary file a merge settles between two changes: fails"
gitc reset -q --hard "$tip"; gitc branch -q -D side
# The scan reads what a commit holds, not the words written around it: made-up checked
# names inside the words of a commit's old identity lines, inside the no-newline marker,
# and inside the commit's hash and its index line. A clean commit gives no hit.
printf 'plain words' > "$cc/s/nonl.txt"; gitc add -A; commit "plain words"
lab=$WORK/names-labels; mkdir "$lab"; : > "$lab/profile.txt"; : > "$lab/private.txt"; : > "$lab/allow.txt"
{ printf 'ommi\nutho\nitte\newli\n'; gitc rev-parse HEAD | cut -c1-8; gitc rev-parse HEAD:s/nonl.txt | cut -c1-7; } > "$lab/catalog.txt"
manifest "$lab"
"$cc/s/leak-check.sh" "$lab" range HEAD~1..HEAD > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && grep -qx 'hits: 0' "$WORK/out" && grep -qx 'commits read: 1' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, checked names only in the words around a clean commit: no hit"
gitc reset -q --hard "$tip"
commit "touches the Kestrelmoor case"
"$cc/s/commit-check.sh" "$names" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx '  hits: 1' "$WORK/out" && grep -qx 'commit check: FAILED' "$WORK/out" && echo 1 || echo 0)" \
  "commit check, private name in a commit message: fails"
gitc reset -q --hard HEAD~1
echo "a qzxwidget_vault line" > "$cc/s/notes.txt"; gitc add -A; commit "a change"
echo "plain words" > "$cc/s/notes.txt"; gitc add -A; commit "taken out again"
"$cc/s/commit-check.sh" "$names" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && echo 1 || echo 0)" "commit check, catalog name in a diff taken out by a later commit: fails"
gitc reset -q --hard HEAD~2
mkdir -p "$cc/s/results"; echo "a qzxwidget_vault line" > "$cc/s/results/summary.md"
"$cc/s/commit-check.sh" "$names" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && echo 1 || echo 0)" "commit check, catalog name in an uncommitted results file: fails"
rm -r "$cc/s/results"
"$cc/s/commit-check.sh" "$names" absent-base > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && echo 1 || echo 0)" "commit check, a base that does not exist: fails"

# Paths in the tree scan, read from the slice down: a private name only in the folder of
# a tracked file, then of an untracked results file.
mkdir "$cc/s/kestrelmoor"; echo "plain words" > "$cc/s/kestrelmoor/a.txt"; gitc add -A; commit "a file in a folder"
"$cc/s/leak-check.sh" "$names" tree > "$WORK/out" 2> "$WORK/hits"
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && grep -q '/s/\[private#1\]/a.txt\[inode [0-9]*\]:path private#1$' "$WORK/hits" \
  && echo 1 || echo 0)" "tree scan, a private name only in a tracked file's path: fails, the name masked where the hit is printed"
gitc reset -q --hard HEAD~1
mkdir -p "$cc/s/results/kestrelmoor"; echo "plain words" > "$cc/s/results/kestrelmoor/summary.md"
"$cc/s/leak-check.sh" "$names" tree > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" \
  "tree scan, a private name only in an untracked results file's path: fails"
rm -r "$cc/s/results"
# Links in the tree scan: a link that sorts before its target, whose path holds the
# name; a link whose own name holds it, its target sorting first; a link under results/.
mkdir "$cc/s/kestrelmoor"; echo "plain words" > "$cc/s/kestrelmoor/b.txt"; ln -s kestrelmoor/b.txt "$cc/s/a-link"
"$cc/s/leak-check.sh" "$names" tree > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 2' "$WORK/out" && echo 1 || echo 0)" \
  "tree scan, a link that sorts before its target: the target's path and the link's text are read"
rm -r "$cc/s/kestrelmoor" "$cc/s/a-link"; ln -s commit-check.sh "$cc/s/kestrelmoor.lnk"
"$cc/s/leak-check.sh" "$names" tree > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" \
  "tree scan, a link whose own name holds a private name, its target sorting first: fails"
rm "$cc/s/kestrelmoor.lnk"; mkdir "$cc/s/results"; ln -s ../notes.txt "$cc/s/results/kestrelmoor"
"$cc/s/leak-check.sh" "$names" tree > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" \
  "tree scan, a link under results/ whose name holds a private name: listed and fails"
rm -r "$cc/s/results"
# Paths in the range scan. Each hit count is exact: the diff line holds the path twice,
# the "---" or "+++" line once, so a path left unread changes it.
rr() { "$cc/s/leak-check.sh" "$names" range "$1" > "$WORK/out" 2>/dev/null; echo $?; }
echo "plain words" > "$cc/s/xqzxwidget_vaulty.txt"; gitc add -A; commit "an added file"
result "$([[ $(rr HEAD~1..HEAD) == 1 ]] && grep -qx 'hits: 3' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, a catalog name only in an added file's path: fails with every path line read"
gitc mv s/xqzxwidget_vaulty.txt s/renamed.txt; commit "renamed away"
result "$([[ $(rr HEAD~1..HEAD) == 1 ]] && grep -qx 'hits: 3' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, a catalog name only in the old path of a renamed file: fails"
gitc reset -q --hard "$tip"
# An empty file has no "---" or "+++" lines; only the diff line holds its path.
mkdir "$cc/s/kestrelmoor"; : > "$cc/s/kestrelmoor/empty.txt"; gitc add -A; commit "an empty file"
result "$([[ $(rr HEAD~1..HEAD) == 1 ]] && grep -qx 'hits: 2' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, a private name only in a folder of an empty file's path: fails"
gitc reset -q --hard "$tip"
gitc checkout -q -b side; commit "a side commit"; side=$(gitc rev-parse HEAD); gitc checkout -q slice
: > "$cc/s/xqzxwidget_vaulty.txt"; gitc add -A; MERGE=$side commit "a merge"
result "$([[ $(rr "$tip..HEAD") == 1 ]] && grep -qx 'hits: 2' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, a catalog name only in the path of a file a merge adds: fails"
gitc reset -q --hard "$tip"; gitc branch -q -D side
# A text conversion set for a path in git's configuration would show its output, not
# the file; the scan reads the file.
echo '*.conv diff=hide' > "$cc/s/.gitattributes"; echo "a qzxwidget_vault line" > "$cc/s/x.conv"; gitc add -A; commit "converted"
gitc config diff.hide.textconv true
result "$([[ $(rr HEAD~1..HEAD) == 1 ]] && grep -qx 'hits: 1' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, a name in a file with a text conversion configured: read as it is, fails"
gitc config --unset diff.hide.textconv; gitc reset -q --hard "$tip"
# A merge that deletes a binary file both parents changed shows "Binary files differ"
# with no file left to read: counted and printed, not a hit.
printf 'v0\0\n' > "$cc/s/both.bin"; gitc add -A; commit "a binary file"; base2=$(gitc rev-parse HEAD)
gitc checkout -q -b side; printf 'v1\0\n' > "$cc/s/both.bin"; gitc add -A; commit "a side change"; side=$(gitc rev-parse HEAD)
gitc checkout -q slice; printf 'v2\0\n' > "$cc/s/both.bin"; gitc add -A; commit "a change"
gitc rm -q s/both.bin; MERGE=$side commit "a merge that deletes it"
result "$([[ $(rr "$base2..HEAD") == 0 ]] && grep -qx "merge binary files not in the merge's tree: 1" "$WORK/out" \
  && echo 1 || echo 0)" "range scan, a merge deletes a binary file: counted as not in the merge's tree"
gitc reset -q --hard "$tip"; gitc branch -q -D side
# The commits the scan meets must be the commits the range holds; a git whose count is
# one more stands in for a scan that missed one.
mkdir "$WORK/fakegit"; real_git=$(command -v git)
printf '#!/bin/bash\ncase " $* " in *" rev-list "*) n=$("%s" "$@") || exit 1; echo $((n + 1)) ;; *) exec "%s" "$@" ;; esac\n' \
  "$real_git" "$real_git" > "$WORK/fakegit/git"; chmod +x "$WORK/fakegit/git"
PATH=$WORK/fakegit:$PATH "$cc/s/leak-check.sh" "$names" range HEAD~1..HEAD > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'commits read: 2' "$WORK/out" && grep -qx 'commits scanned: 1' "$WORK/out" && echo 1 || echo 0)" \
  "range scan, fewer commits scanned than the range holds: fails"

# ------------------------------------------------------------------ what the checks print
# Nothing the leak check or the commit check prints, stdout and stderr together, shows a
# checked name, also when the name is in a file's place: a private name, a catalog name
# and a profile path segment as a folder or file name, a hit in the content of such a
# file, such a file unreadable, a link with such a name and text, and a folder above the
# one named holding a name; in files mode, in a tree scan (tracked, untracked under
# results/, the folder a run passes) and through the commit check.
said=$WORK/said; : > "$said"
told() { "$@" > "$WORK/told" 2>&1; local rc=$?; cat "$WORK/told" >> "$said"; echo "$rc"; }
# shown FILE: the checked names of $names that FILE holds anywhere once it is lower-cased
# and "_" and "-" are taken out, as LIST#LINE; checked as the leak check checks them.
shown() {
  perl -e '
    my ($names, $dict, $generic, $file) = @ARGV;
    sub norm { my $s = lc shift; $s =~ s/[_-]//g; return $s }
    my (%dict, %generic, %allow);
    open my $d, "<", $dict or die; while (<$d>) { chomp; $dict{lc $_} = 1 }
    open my $g, "<", $generic or die; while (<$g>) { chomp; $dict{norm($_)} = $generic{norm($_)} = 1 if length && !/^#/ }
    open my $al, "<", "$names/allow.txt" or die; while (<$al>) { chomp; $allow{norm($_)} = 1 if length }
    # An ordinary word: as written or compared, or once a plural'"'"'s "s" or "es" is
    # taken off; or a key named after a generic word.
    sub ordinary {
      for my $w (@_) {
        return 1 if $dict{$w} || ($w =~ /^(.{3,})s$/ && $dict{$1}) || ($w =~ /^(.{3,})es$/ && $dict{$1});
      }
      return ($_[1] =~ /^(.{3,})ids?$/ && $generic{$1}) ? 1 : 0;
    }
    open my $f, "<", $file or die; my $text = norm(do { local $/; <$f> } // "");
    for my $kind ("catalog", "profile", "private") {
      open my $l, "<", "$names/$kind.txt" or die;
      my $n = 0;
      while (my $name = <$l>) {
        chomp $name; $n++;
        my ($k, $lc) = (norm($name), lc $name);
        next unless length $k;
        next if $kind ne "private" && (length($lc) < 4 || length($k) < 4 || $allow{$k} || ordinary($lc, $k));
        print "$kind#$n\n" if index($text, $k) >= 0;
      }
    }' "$names" /usr/share/dict/words "$SLICE/generic-words.txt" "$1"
}
printf 'a/Kestrel-Moor/b\nQZX_WIDGET-vault\nxqzxlookupy\nkind api qzxsparedcol\n' > "$WORK/shown-test"
result "$([[ $(shown "$WORK/shown-test" | tr '\n' ' ') == "catalog#1 profile#2 private#1 " ]] && echo 1 || echo 0)" \
  "the check of what is printed finds each checked name in another spelling, and no name that is not checked"
# A place that holds a checked name after masking, here in the inode's word, made a
# catalog name: printed as the fixed words alone.
ni=$WORK/names-inode; cp -R "$names" "$ni"; echo inode >> "$ni/catalog.txt"; manifest "$ni"
pf=$WORK/fallback; mkdir -p "$pf/kestrelmoor"; echo "plain words" > "$pf/kestrelmoor/a.txt"
rc=$(told "$SLICE/leak-check.sh" "$ni" files "$pf")
result "$([[ $rc == 1 ]] && grep -qx 'hits: 1' "$WORK/told" \
  && grep -qx '\[a place that holds a checked name\]:path private#1' "$WORK/told" && echo 1 || echo 0)" \
  "a masked place that still holds a checked name: printed as the fixed words, without the inode"
rm -r "$ni" "$pf"
# find's and git's own messages hold paths. They are never printed; any of them fails
# the check with a fixed message, also a warning from a git that succeeded.
listing="leak check: a folder could not be listed (its place is not printed: it may hold a name)"
gitsaid="leak check: git reported an error or a warning (its text is not printed: it may hold a name)"
lk=$WORK/listing; mkdir -p "$lk/Kestrelmoor"; echo "plain words" > "$lk/Kestrelmoor/a.txt"; chmod 000 "$lk/Kestrelmoor"
rc=$(told "$SLICE/leak-check.sh" "$names" files "$lk")
result "$([[ $rc == 1 ]] && grep -qxF "$listing" "$WORK/told" && ! grep -q 'Permission denied' "$WORK/told" && echo 1 || echo 0)" \
  "files scan, a folder that cannot be listed: fails with the fixed message, find's not printed"
chmod 700 "$lk/Kestrelmoor"; rm -r "$lk"
mkdir "$cc/s/Kestrelmoor"; chmod 000 "$cc/s/Kestrelmoor"
rc=$(told "$cc/s/leak-check.sh" "$names" tree)
result "$([[ $rc == 1 ]] && grep -qxF "$gitsaid" "$WORK/told" && echo 1 || echo 0)" \
  "tree scan, an untracked folder git cannot open: git warns and succeeds; fails with the fixed message"
chmod 700 "$cc/s/Kestrelmoor"; rmdir "$cc/s/Kestrelmoor"
# A git that writes a made-up place holding a name before it runs, or instead of
# running, at the command named by WARN_ON.
mkdir "$WORK/warngit"
cat > "$WORK/warngit/git" <<EOF
#!/bin/bash
case " \$* " in *" \$WARN_ON "*)
  echo "warning: unable to access '$WORK/Kestrelmoor/.gitattributes': Permission denied" >&2
  [[ \${WARN_RC:-0} == 0 ]] || exit "\$WARN_RC" ;;
esac
exec "$real_git" "\$@"
EOF
chmod +x "$WORK/warngit/git"
# gw COMMAND EXIT ARGS...: the slice copy's leak check with that git.
gw() { told env PATH="$WORK/warngit:$PATH" WARN_ON="$1" WARN_RC="$2" "$cc/s/leak-check.sh" "$names" "${@:3}"; }
gitc checkout -q -b side; commit "a side commit"; side=$(gitc rev-parse HEAD); gitc checkout -q slice
printf 'bin\0ary plain words\n' > "$cc/s/merged.bin"; gitc add -A; MERGE=$side commit "a merge"
rc=$(gw none 0 range main..HEAD)
result "$([[ $rc == 0 ]] && echo 1 || echo 0)" "range scan, a merge's binary file with plain words, git silent: passes"
for c in "rev-parse 128" "rev-list 0" "log 0" "ls-tree 0" "cat-file 0"; do
  rc=$(gw "${c% *}" "${c#* }" range main..HEAD)
  echo "$c $rc $(grep -cxF "$gitsaid" "$WORK/told")"
done > "$WORK/gw"
result "$([[ $(awk '$3 != 1 || $4 != 1' "$WORK/gw") == "" && $(grep -c '' "$WORK/gw") == 5 ]] && echo 1 || echo 0)" \
  "range scan, git warns at rev-parse, rev-list, log, ls-tree or cat-file, or fails: fails with the fixed message"
gitc reset -q --hard "$tip"; gitc branch -q -D side
for c in "ls-files 0" "ls-files 128"; do
  rc=$(gw "${c% *}" "${c#* }" tree)
  echo "$c $rc $(grep -cxF "$gitsaid" "$WORK/told")"
done > "$WORK/gw"
result "$([[ $(awk '$3 != 1 || $4 != 1' "$WORK/gw") == "" && $(grep -c '' "$WORK/gw") == 2 ]] && echo 1 || echo 0)" \
  "tree scan, git warns at ls-files or fails there: fails with the fixed message"
gr=$WORK/qzxlookup-above/root; mkdir -p "$gr/Kestrelmoor" "$gr/plain" "$gr/qzxlookup"
echo "plain words" > "$gr/Kestrelmoor/plain.txt"
echo "a qzxwidget_vault line" > "$gr/Kestrelmoor/named.txt"
echo "plain words" > "$gr/Kestrelmoor/locked.txt"; chmod 000 "$gr/Kestrelmoor/locked.txt"
echo "plain words" > "$gr/plain/xQzxWidget-Vaulty.txt"
echo "plain words" > "$gr/qzxlookup/plain.txt"
ln -s plain/xQzxWidget-Vaulty.txt "$gr/Kestrelmoor.lnk"
# A private name inside other letters is no hit in a path, but a content hit there
# prints the place.
echo "a qzxwidget_vault line" > "$gr/plain/Kestrelmoor-notes.txt"
rc=$(told "$SLICE/leak-check.sh" "$names" files "$gr")
result "$([[ $rc == 1 ]] && grep -qx 'hits: 9' "$WORK/told" && grep -qx 'unreadable files: 1' "$WORK/told" && echo 1 || echo 0)" \
  "files scan of names in places: 9 hits (6 in paths, 1 in a link, 2 in content), 1 unreadable"
# The place printed lets the file be found: its inode.
ino=$(sed -n 's/.*\[inode \([0-9]*\)\]:path catalog#1$/\1/p' "$WORK/told")
result "$([[ -n $ino && $(find "$gr" -inum "$ino") == "$gr/plain/xQzxWidget-Vaulty.txt" ]] && echo 1 || echo 0)" \
  "a hit in a masked place: find FOLDER -inum N with the inode it prints finds the file"
rc=$(told "$SLICE/leak-check.sh" "$names" files "$gr/Kestrelmoor/named.txt")
result "$([[ $rc == 1 ]] && grep -qx 'hits: 1' "$WORK/told" && echo 1 || echo 0)" "files scan of one file in a named folder: its content hit"
mkdir -p "$cc/s/Kestrelmoor"; echo "a qzxwidget_vault line" > "$cc/s/Kestrelmoor/a.txt"; gitc add -A; commit "a file in a named folder"
mkdir -p "$cc/s/results/qzxlookup" "$cc/s/results/Kestrelmoor"; echo "plain words" > "$cc/s/results/qzxlookup/summary.md"
echo "plain words" > "$cc/s/results/Kestrelmoor/locked.md"; chmod 000 "$cc/s/results/Kestrelmoor/locked.md"
rc=$(told "$cc/s/leak-check.sh" "$names" tree "$gr")
result "$([[ $rc == 1 ]] && grep -qx 'hits: 13' "$WORK/told" && grep -qx 'unreadable files: 2' "$WORK/told" && echo 1 || echo 0)" \
  "tree scan of names in places: 13 hits, 2 unreadable"
rc=$(told "$cc/s/commit-check.sh" "$names")
result "$([[ $rc == 1 ]] && grep -qx 'commit check: FAILED' "$WORK/told" && echo 1 || echo 0)" "commit check of names in places: fails"
result "$([[ $(grep -c '\[private#1\]' "$said") -ge 10 && -z $(shown "$said") ]] && echo 1 || echo 0)" \
  "what the leak check and the commit check printed over these scenarios: places masked, no checked name"
chmod 600 "$gr/Kestrelmoor/locked.txt" "$cc/s/results/Kestrelmoor/locked.md"; rm -r "$WORK/qzxlookup-above" "$cc/s/results"
gitc reset -q --hard "$tip"

# The base of the slice's own commits (lib.sh slice_base), on its branch and on main
# after the merge: a scratch repository whose main has a commit before the slice's
# first and one made while the branch was open.
cc_was=$cc; cc=$WORK/sb; mkdir -p "$cc/s"
gitc init -q -b main; echo a > "$cc/other"; gitc add -A; commit before
before=$(gitc rev-parse HEAD); gitc checkout -qb slice
echo a > "$cc/s/f"; gitc add -A; commit "slice first"
echo b >> "$cc/s/f"; gitc add -A; commit "slice second"; slice_tip=$(gitc rev-parse HEAD)
gitc reset -q --hard
on_branch=$(SLICE=$cc/s slice_base)
gitc checkout -q main; echo b >> "$cc/other"; gitc add -A; commit "main moves on"
gitc checkout -q "$slice_tip" -- s; MERGE=$slice_tip commit merge; gitc reset -q --hard
on_main=$(SLICE=$cc/s slice_base)
result "$([[ $on_branch == "$before" && $(gitc rev-list --count "$on_branch..slice") == 2 ]] && echo 1 || echo 0)" \
  "slice base on its branch: where the branch left main, so the range holds the branch's 2 commits"
result "$([[ $on_main == "$before" && $(gitc rev-list --count "$on_main..main") == 4 ]] && echo 1 || echo 0)" \
  "slice base on main after the merge: the parent of the slice's first commit, so the range is not empty"
cc=$cc_was

# The commit check on this slice itself, with a real profile's names, when MF_REAL_NAMES
# names the names folder of its newest run (MF_REAL_BASE, default the slice's base:
# lib.sh slice_base). Only the counts are printed; the hits (positions and entry numbers)
# go to the file MF_REAL_HITS names.
if [[ -n ${MF_REAL_NAMES:-} ]]; then
  if real_base=${MF_REAL_BASE:-$(slice_base)}; then
    "$SLICE/commit-check.sh" "$MF_REAL_NAMES" "$real_base" > "$WORK/out" 2> "${MF_REAL_HITS:-/dev/null}"
    rc=$?
    sed 's/^/  /' "$WORK/out"
  else
    echo "  the slice's base cannot be found (no main, or no commit before the slice's first)"
    rc=2
  fi
  result "$([[ $rc == 0 ]] && echo 1 || echo 0)" "commit check of this slice with the real names: passes (exit $rc)"
else
  echo "NOT RUN commit check of this slice with the real names: MF_REAL_NAMES names no names folder"
fi

# ------------------------------------------------------------------ provenance
# The slice hash covers the files a run uses: README.md, whose results table is written
# after the run, and results/ are outside it; run.sh is in it.
ph=$WORK/ph; mkdir -p "$ph/s/results"; git -C "$ph" init -q
echo a > "$ph/s/run.sh"; echo a > "$ph/s/README.md"; echo a > "$ph/s/results/x"; git -C "$ph" add -A
h0=$(SLICE=$ph/s slice_hash)
echo b >> "$ph/s/README.md"; echo b >> "$ph/s/results/x"; h1=$(SLICE=$ph/s slice_hash)
echo b >> "$ph/s/run.sh"; h2=$(SLICE=$ph/s slice_hash)
result "$([[ -n $h0 && $h0 == "$h1" ]] && echo 1 || echo 0)" "slice hash: a change to README.md or results/ leaves it"
result "$([[ $h1 != "$h2" ]] && echo 1 || echo 0)" "slice hash: a change to run.sh moves it"
# host.txt's load line: sysctl vm.loadavg's three averages, and nothing else.
result "$([[ $(load_averages '{ 3.11 4.07 12.50 }') == '3.11 4.07 12.50' && $(load_averages '') == unreadable \
  && $(load_averages '{ 3.11 4.07 }') == unreadable && $(load_averages '{ 3.11 4.07 4.08 } x') == unreadable \
  && $(load_averages 'sysctl: unknown oid') == unreadable && $(host_load) =~ ^[0-9.]+\ [0-9.]+\ [0-9.]+$ ]] && echo 1 || echo 0)" \
  "host load: the three averages of sysctl vm.loadavg, unreadable for any other text, and read from this host"

# ------------------------------------------------------------------ vocabulary
mkdir "$WORK/res"
printf 'restore time (s) | 12.5 (11.0 to 13.1, n=5)\nsha256 %s\n' "$(printf x | shasum -a 256 | cut -c1-64)" > "$WORK/res/ok.txt"
"$SLICE/vocab-check.sh" files "$WORK/res" > "$WORK/out" 2>/dev/null
result "$([[ $? == 0 ]] && echo 1 || echo 0)" "vocabulary words, numbers and a hash: the vocabulary check passes"
echo "restore time for zebrafish (s)" > "$WORK/res/bad.txt"
"$SLICE/vocab-check.sh" files "$WORK/res" > "$WORK/out" 2>/dev/null
result "$([[ $? == 1 ]] && grep -qx 'words outside the vocabulary: 1' "$WORK/out" && echo 1 || echo 0)" \
  "word outside the vocabulary in results: the vocabulary check fails"
got=$(printf 'restore time\nzebrafish time\n' | "$SLICE/vocab-check.sh" filter)
result "$([[ $got == $'restore time\n[line withheld]' ]] && echo 1 || echo 0)" "word outside the vocabulary on the terminal: the line is withheld"

# ------------------------------------------------------------------ in the VM
if [[ ${1:-} == --vm || ${1:-} == --vm-b || ${1:-} == --vm-reach ]]; then
  stamp=$(date '+%Y%m%d-%H%M%S')
  variants=$SLICE/.runs/faults-$stamp
  variant() {  # name jq-filter
    local d=$variants/$1
    mkdir -p "$d"
    cp -R "$SLICE/sample/profile/." "$d/"
    jq --arg src "$SLICE/sample/app" ".source = \$src | $2" "$SLICE/sample/profile/profile.json" > "$d/profile.json"
    echo "$d"
  }
  vm_stage=a
  vm_fault() {  # label check profile-dir [env...]; sets VM_RC, run.sh's exit code
    local label=$1 check=$2 prof=$3; shift 3
    local id=fault-$label-$stamp
    env MF_RUN_NAME="$id" "$@" "$SLICE/run.sh" --stage "$vm_stage" --quick --profile "$prof" > "$variants/$label.log" 2>&1
    VM_RC=$?
    local checks=$SLICE/.runs/$id/out/checks.txt
    result "$([[ $VM_RC != 0 ]] && grep -q "^FAIL $check " "$checks" 2>/dev/null && echo 1 || echo 0)" \
      "$label: the run is rejected and $check fails"
  }
  mkdir -p "$variants"
fi
if [[ ${1:-} == --vm-b ]]; then
  # Stage B's faults, in mf-real-app-b. A copy left running is stopped and removed by the
  # scrub at the end of the run (run.sh exits 3 when the scrub leaves something).
  vm_stage=b
  if vm_b copy-left; then
    vm_fault copy-left copies_cleaned "$SLICE/sample/profile" MF_FAULT=copy_left
    result "$([[ $VM_RC == 1 ]] && echo 1 || echo 0)" "copy-left: the scrub removes what the copy left (run.sh exits 1, not 3)"
  fi
  vm_b copy-route-open && vm_fault copy-route-open copy_route_closed "$SLICE/sample/profile" MF_FAULT=copy_route_open
  # A copy whose own database server is stopped before its write: its database cannot be
  # read after the sign-in, so the attempt is recorded failed (its database answering no
  # fresh connection) and not retried, and the run is rejected.
  if vm_b copy-db-stopped; then
    vm_fault copy-db-stopped write_isolated "$SLICE/sample/profile" MF_FAULT=copy_db_stopped
    # The stopped server's pair: a first attempt that failed with no answer from its
    # database, and no second attempt for that pair.
    unretried=$(jq -s '[.[] | select(.kind == "write_attempt")] as $w
      | [$w[] | select(.attempt == 1 and .outcome == "failed" and .probe_db_answered == 0) | . as $a
         | select([$w[] | select(.server == $a.server and .method == $a.method and .rep == $a.rep
                                 and .attempt == 2)] | length == 0)] | length' \
      "$SLICE/.runs/fault-copy-db-stopped-$stamp/out/samples.jsonl" 2>/dev/null)
    result "$([[ $unretried == 1 ]] && echo 1 || echo 0)" \
      "copy-db-stopped: one first attempt failed with its database not answering, and it was not retried"
  fi
fi
if vm_b microvm-left; then
  # A microVM copy left running, with fc_both's one pair only. Where the VM has no
  # /dev/kvm no microVM copy is made, and the run says so instead.
  id=fault-microvm-left-$stamp
  env MF_RUN_NAME="$id" MF_FAULT=microvm_left "$SLICE/run.sh" --stage b --quick --servers fc_both \
    --profile "$SLICE/sample/profile" > "$variants/microvm-left.log" 2>&1
  VM_RC=$?
  if grep -q '"reason": "the machine has no /dev/kvm"' "$SLICE/.runs/$id/out/samples.jsonl" 2>/dev/null; then
    echo "SKIP microvm-left: mf-real-app-b has no /dev/kvm"
  else
    result "$([[ $VM_RC == 1 ]] && grep -q '^FAIL copies_cleaned .*microvms=1' "$SLICE/.runs/$id/out/checks.txt" \
      2>/dev/null && echo 1 || echo 0)" \
      "microvm-left: copies_cleaned counts the microVM, and the scrub removes it (run.sh exits 1, not 3)"
  fi
fi
if ((vm_b_reach)) || [[ ${1:-} == --vm-reach ]]; then
  # The probes are only as good as their reading of a way out: guest/fault-reach.sh gives
  # them one, to a stand-in for the outside inside the VM, and reports each case.
  reach_vm=mf-real-app-b reach_started=0
  if [[ $(limactl list --format '{{.Status}}' "$reach_vm" 2>/dev/null) != Running ]]; then
    reach_started=1
    limactl start --tty=false --timeout 5m "$reach_vm" > "$variants/reach-start.log" 2>&1
  fi
  reach_vm() { limactl shell --workdir / "$reach_vm" -- "$@"; }
  reach_vm sudo mkdir -p /opt/mf \
    && COPYFILE_DISABLE=1 tar -C "$SLICE/guest" --exclude __pycache__ -cf - . \
       | reach_vm sudo tar --no-same-owner --warning=no-unknown-keyword -C /opt/mf -xf - \
    && reach_vm sudo bash /opt/mf/fault-reach.sh > "$variants/reach.log" 2>&1
  reach=$(grep -E '^case [a-z ]+: ' "$variants/reach.log" 2>/dev/null)
  if grep -qx 'case container: not run' <<<"$reach"; then
    echo "SKIP reach-container: mf-real-app-b has no Docker running with the compute image"
  else
    result "$(has 'case container: caught' "$reach")" \
      "reach-container: a container's way out reads as reached and net.sh check fails"
  fi
  result "$(has 'case namespace: caught' "$reach")" \
    "reach-namespace: a copy's way out reads as reached and netns-b.sh check fails"
  result "$(has 'case closed again: passed' "$reach")" \
    "reach-closed: with the way out gone and the route closed again, net.sh check passes"
  ((reach_started == 0)) || limactl stop "$reach_vm" >> "$variants/reach-start.log" 2>&1
fi
if [[ ${1:-} == --vm ]]; then
  vm_fault wrong-count session_steps "$(variant wrong-count '.session.steps[0].items.expect += 1')"
  d=$(variant failing-hook '.prepare = "fail-prepare.sh"')
  printf '#!/usr/bin/env bash\necho "result applied=0"\nexit 3\n' > "$d/fail-prepare.sh"
  vm_fault failing-hook prepare_exit "$d"
  vm_fault outside-write writes_login_only "$(variant outside-write '.login_tables = []')"
  # The prepared copies differ only in the record's clock column: stating that no table
  # differs, or a prepare hook that also writes a random value elsewhere, fails the
  # comparison between restores (which a quick run makes, with two restores).
  vm_fault clock-count end_states_identical "$(variant clock-count '.prepared_tables_differing_all_columns = 0')"
  # The record's table and its column that is not the clock are read from the sample's
  # hook (its "INSERT INTO TABLE (FILE, SUM)" line), so no name of the sample is written
  # here, where the leak check reads.
  read -r rec_table rec_col < <(sed -nE 's/.*INSERT INTO ([a-z_]+) \(([a-z_]+), ([a-z_]+)\).*/\1 \3/p' \
    "$SLICE/sample/profile/prepare.sh")
  if [[ -n ${rec_col:-} ]]; then
    d=$(variant random-write '.prepare = "random-prepare.sh"')
    printf '#!/usr/bin/env bash\nset -e\nbash "$(dirname "$0")/prepare.sh"\n"$PSQL" -XAtq -c "UPDATE %s SET %s = md5(random()::text)" >/dev/null\n' \
      "$rec_table" "$rec_col" > "$d/random-prepare.sh"
    vm_fault random-write end_states_identical "$d"
  else
    result 0 "random-write: the record's table and column read from the sample's prepare hook"
  fi
  vm_fault route-open route_closed_start "$SLICE/sample/profile" MF_FAULT=route_open
fi

echo "faults: $failures failed"
((failures == 0))
