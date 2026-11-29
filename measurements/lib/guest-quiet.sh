# Sourced by a slice's run.sh: Ubuntu's automatic package jobs kept out of a measurement, and the run refused when the
# guest's package state changed under it. See README.md here, "guest-quiet".
#
#   gq_run quiet -- CMD...     before anything is measured: mask the three units, wait out a running upgrade
#   gq_run start ID -- CMD...  at the measurement's start: the start snapshot of run ID, kept in the guest
#   gq_run end ID -- CMD...    at its end: compare with run ID's start snapshot
#   gq_record REASONS          the line a slice writes into the record of its run
#   gq_hashes                  "SHA-256 A, SHA-256 B", of guest-quiet.sh and of guest-quiet.py, for the same record
#
# These two files take part in every run of a slice that sources this one, so its full run also refuses uncommitted
# changes in ../lib/guest-quiet.sh and ../lib/guest-quiet.py, as in ../lib/vm-census.sh, and records gq_hashes.
#
# CMD runs its arguments as root in the guest with standard input passed through (`limactl shell VM sudo`, or a
# function of the caller's that does that); gq_run runs `CMD python3 -I -B - STEP [ID]` with guest-quiet.py on standard
# input. It prints the reasons to refuse the run, one per line, and returns 1 when there is one; it prints nothing and
# returns 0 when there is none. A helper that could not run (CMD failed, no python3) is a reason too:
# guest_quiet_failed STEP exit N.
GQ_PY=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/guest-quiet.py

gq_run() {
  local step=$1 out rc=0
  shift
  local args=("$step")
  if [[ $step != quiet ]]; then args+=("$1"); shift; fi
  [[ ${1:-} == -- ]] || { echo "usage: gq_run quiet|start ID|end ID -- CMD..." >&2; return 2; }
  shift
  out=$("$@" python3 -I -B - "${args[@]}" < "$GQ_PY") || rc=$?
  case $rc in
    0) [[ -z $out ]] || { printf '%s\n' "$out"; return 1; } ;;
    1) if [[ -n $out ]]; then printf '%s\n' "$out"; else echo "guest_quiet_failed $step exit 1"; fi; return 1 ;;
    *) [[ -z $out ]] || printf '%s\n' "$out"; echo "guest_quiet_failed $step exit $rc"; return 1 ;;
  esac
}

# The record line: "unchanged", or the reasons joined by "; ".
gq_record() {
  local verdict=unchanged
  [[ -z ${1:-} ]] || verdict="changed or not read: $(paste -sd ';' - <<<"$1" | sed 's/;/; /g')"
  echo "guest package state from the measurement's start to its end (automatic package units masked; dpkg status, apt, dpkg and unattended-upgrades logs, apt periodic stamps, apt-daily and apt-daily-upgrade runs): $verdict"
}

gq_hashes() {
  echo "SHA-256 $(shasum -a 256 "${GQ_PY%.py}.sh" | cut -c1-64), SHA-256 $(shasum -a 256 "$GQ_PY" | cut -c1-64)"
}
