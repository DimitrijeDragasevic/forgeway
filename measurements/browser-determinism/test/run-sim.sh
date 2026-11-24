#!/usr/bin/env bash
# Usage (on the host, from a clean checkout; needs bash and git, not the machine): test/run-sim.sh
# Proves run.sh's acceptance, rejection, refusal and recovery by running the real run.sh on committed copies of the
# slice in a temporary directory, with stand-ins for limactl, pmset and caffeinate: an accepted run replaces its
# destination; a rejected, refused or interrupted run leaves it unchanged; and accepted results are never deleted before
# their replacement is in place, whichever acceptance step was interrupted. Exits 1 if any scenario fails.
unset BD_TEST_SAMPLE_S
SLICE=$(cd "$(dirname "$0")/.." && pwd); W=$(mktemp -d "${TMPDIR:-/tmp}/run-sim.XXXXXX"); trap 'rm -rf "$W"' EXIT
mkdir -p "$W/bin"
cat > "$W/bin/limactl" <<'EOF'
#!/usr/bin/env bash
F=$STUB; echo "limactl $*" | cut -c1-160 >> $F/calls
case "$1" in
  --version) if [ -n "${STUB_REAL_VERSION:-}" ]; then echo "limactl version 2.0.0"; else echo "limactl stand-in for test/run-sim.sh"; fi ;;
  list)
    if [ "$*" = list ]; then echo "NAME STATUS"; echo "mf-browser-determinism $(cat $F/state)"; [ -e $F/others ] && echo "mf-other Running"; exit 0; fi
    case "$*" in
      *"{{.Name}} {{.Status}}"*) echo "mf-browser-determinism $(cat $F/state)"; [ -e $F/others ] && echo "mf-other Running"; echo "mf-idle Stopped" ;;
      *"{{.Status}}"*) cat $F/state ;;
      *) echo "4 CPUs, 4294967296 bytes memory" ;;
    esac ;;
  start) echo Running > $F/state ;;
  stop) echo Stopped > $F/state ;;
  shell)
    case "$*" in
      *"-cf -"*) tar -C $F/out -cf - . ;;
      *measure.sh*)
        date '+%Y-%m-%d %H:%M:%S' > $F/measure-time
        case "${STUB_DURING:-}" in
          others) touch $F/others ;;
          others-briefly) touch $F/others; sleep 3; rm -f $F/others ;;
          replaced) mkdir -p "$STUB_HERE/.replaced" ;;
          term) kill -TERM "$(cat $F/runsh-pid)"; sleep 1 ;;
        esac
        mkdir -p $F/out; echo new > $F/out/table.md; echo '[]' > $F/out/summary.json
        if [ "${STUB_CHECKS:-ok}" = fail ]; then echo "CHECK FAILED: x" > $F/out/checks.txt; exit 1; else echo "check ok: x" > $F/out/checks.txt; fi
        exit "${STUB_STATUS:-0}" ;;
      *compare.js*) echo compared >> $F/compare ;;
      *) [ -t 0 ] || cat > /dev/null ;;
    esac ;;
esac
EOF
cat > "$W/bin/pmset" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  "-g batt") printf "Now drawing from '%s'\n -InternalBattery-0 (id=4653155)\t%s; charging; present: true\n" "${STUB_SOURCE:-AC Power}" "${STUB_PCT:-90%}" ;;
  "-g log") [ "${STUB_SLEPT:-0}" = 1 ] && [ -f $STUB/measure-time ] && echo "$(cat $STUB/measure-time) +0100 Sleep               	Entering Sleep state due to 'Idle Sleep'" ; true ;;
esac
EOF
cat > "$W/bin/caffeinate" <<'EOF'
#!/usr/bin/env bash
echo "$3" > $STUB/runsh-pid
EOF
chmod +x "$W/bin/"*

fails=0
# case <name> <expected exit> <setup function> <run.sh arg> [VAR=value ...]; then checks given as further commands
setup_repo() { # a committed copy of the slice in $H
  H=$W/$1; mkdir -p "$H"; cp -R "$SLICE/run.sh" "$SLICE/site" "$SLICE/harness" "$SLICE/test" "$SLICE/vm" "$H/"
  F=$W/$1.stub; mkdir -p "$F"; echo Stopped > "$F/state"
  (cd "$H" && git init -q && git add -A && git -c user.name=t -c user.email=t@t commit -qm x)
}
run() { # name expected-exit arg env...
  local name=$1 want=$2 arg=$3; shift 3
  (cd "$H"; env PATH="$W/bin:$PATH" STUB="$F" STUB_HERE="$H" "$@" bash ./run.sh $arg < /dev/null) > "$W/$name.out" 2>&1
  # stdin closed: the stand-in limactl shell reads its stdin to the end, as the real one does, and an inherited open
  # stdin (a background shell's) would never end
  got=$?
  if [ "$got" = "$want" ]; then echo "ok: $name exit $got"; else echo "FAILED: $name exit $got, wanted $want"; tail -5 "$W/$name.out"; fails=$((fails+1)); fi
}
expect() { if eval "$1"; then :; else echo "  FAILED: $name: $1"; fails=$((fails+1)); fi; }
old_results() { mkdir -p "$H/results"; echo old > "$H/results/table.md"; echo '[]' > "$H/results/summary.json"; }
rejected() { ls "$H/.rejected" 2>/dev/null | sed 's/^[0-9]*-[0-9]*-//' | paste -sd' ' -; }
vm_started() { grep -q '^limactl start' "$F/calls" 2>/dev/null; }
clean() { [ ! -e "$H/.staging" ] && [ ! -e "$H/.replaced" ] && [ ! -e "$H/.accepting" ]; }

name=quick-accepted; setup_repo $name; run $name 0 --quick
expect '[ "$(cat $H/.quick-results/table.md)" = new ] && clean && [ "$(cat $F/state)" = Stopped ] && grep -q "^commit: " $H/.quick-results/source.txt'
expect '! grep -q "id=" $H/.quick-results/host-power.txt && grep -q "AC Power" $H/.quick-results/host-power.txt && grep -q "^[0-9:]* running: " $H/.quick-results/host-power.txt'
name=full-accepted-replaces; setup_repo $name; old_results; run $name 0 ""
expect '[ "$(cat $H/results/table.md)" = new ] && clean && grep -q "uncommitted changes in site harness test vm run.sh: none" $H/results/source.txt'
name=step-failed; setup_repo $name; old_results; run $name 3 "" STUB_STATUS=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = step-failed ] && clean && [ "$(cat $F/state)" = Stopped ]'
name=checks-failed; setup_repo $name; old_results; run $name 3 "" STUB_CHECKS=fail
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = checks-failed ]'
name=host-slept; setup_repo $name; old_results; run $name 3 "" STUB_SLEPT=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = host-slept ]'
name=not-alone-at-start; setup_repo $name; old_results; touch $F/others; run $name 5 ""
expect '[ "$(cat $H/results/table.md)" = old ] && ! vm_started && clean && [ ! -e $H/.rejected ]'
name=quick-not-refused-when-others-run; setup_repo $name; touch $F/others; run $name 0 --quick
name=not-alone-at-end; setup_repo $name; old_results; run $name 3 "" STUB_DURING=others
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = not-alone ]'
# another machine Running in a middle sample only, gone again before the end listing
name=not-alone-in-a-sample; setup_repo $name; old_results; run $name 3 "" STUB_DURING=others-briefly BD_TEST_SAMPLE_S=1
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = not-alone ] && [ ! -e $F/others ]'
expect 'p=$(ls -d $H/.rejected/*)/host-power.txt; grep -q "^[0-9:]* running: .*mf-other" $p && ! sed -n "/^machines at end/,/^machines running/p" $p | grep -q mf-other'
# the test-only interval with a real limactl: refused before anything is touched
name=test-variable-refused-with-real-limactl; setup_repo $name; old_results; run $name 2 --quick STUB_REAL_VERSION=1 BD_TEST_SAMPLE_S=1
expect '! vm_started && [ ! -e $H/.staging ] && [ ! -e $H/.quick-results ] && grep -q "BD_TEST_SAMPLE_S is set but limactl is not the stand-in" $W/$name.out'
name=replacement-during-run; setup_repo $name; old_results; run $name 3 "" STUB_DURING=replaced
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = replacement-in-progress ] && [ -e $H/.replaced ]'
name=interrupted; setup_repo $name; old_results; run $name 143 "" STUB_DURING=term
expect '[ "$(cat $H/results/table.md)" = old ] && [ "$(rejected)" = interrupted ] && clean && [ "$(cat $F/state)" = Stopped ]'
name=leftover-staging; setup_repo $name; old_results; mkdir $H/.staging; run $name 6 ""
expect '[ -e $H/.staging ] && [ "$(cat $H/results/table.md)" = old ] && ! vm_started && grep -q "interrupted before its verdict" $W/$name.out'
name=leftover-replaced; setup_repo $name; old_results; mkdir $H/.replaced; run $name 6 ""
expect '[ -e $H/.replaced ] && [ "$(cat $H/results/table.md)" = old ] && ! vm_started && grep -q "no acceptance in progress" $W/$name.out'
# acceptance interrupted at each step: journal written / old results moved aside / new results moved in / .replaced deleted
for step in 1 2 3 4; do
  name=recover-after-step-$step; setup_repo $name; old_results; mkdir $H/.staging; echo new > $H/.staging/table.md; echo results > $H/.accepting
  [ $step -ge 2 ] && mv $H/results $H/.replaced
  [ $step -ge 3 ] && mv $H/.staging $H/results
  [ $step -ge 4 ] && rm -rf $H/.replaced
  run $name 6 ""
  expect '[ "$(cat $H/results/table.md)" = new ] && clean && ! vm_started'
done
name=recover-repeat; setup_repo $name; old_results; mkdir $H/.staging; echo rep > $H/.staging/table.md; echo results/repeat > $H/.accepting; run $name 6 ""
expect '[ "$(cat $H/results/repeat/table.md)" = rep ] && [ "$(cat $H/results/table.md)" = old ] && clean'
name=dirty-full-refused; setup_repo $name; echo "// x" >> $H/harness/lib.js; run $name 2 ""
expect '! vm_started && grep -q "needs committed sources" $W/$name.out'
name=dirty-quick-allowed; setup_repo $name; echo "// x" >> $H/harness/lib.js; run $name 0 --quick
expect 'grep -q "M harness/lib.js" $H/.quick-results/source.txt'
name=low-battery; setup_repo $name; run $name 4 --quick STUB_SOURCE="Battery Power" STUB_PCT=40%
expect '! vm_started'
name=full-on-battery; setup_repo $name; run $name 4 "" STUB_SOURCE="Battery Power" STUB_PCT=90%
name=repeat-needs-first; setup_repo $name; run $name 2 --repeat
name=repeat-other-sources; setup_repo $name; old_results; echo "sources hash (x): abc" > $H/results/source.txt; run $name 2 --repeat
expect 'grep -q "sources differ" $W/$name.out && ! vm_started'
name=repeat-accepted; setup_repo $name; run full-first 0 ""; rm -f $F/calls; run $name 0 --repeat
expect '[ "$(cat $H/results/repeat/table.md)" = new ] && [ -f $H/results/summary.json ] && [ -f $H/results/source.txt ] && [ "$(cat $F/compare)" = compared ] && clean'
name=full-replaces-repeat; run $name 0 ""
expect '[ ! -e $H/results/repeat ] && [ "$(cat $H/results/table.md)" = new ]'
echo "failures: $fails"; exit $((fails > 0))
