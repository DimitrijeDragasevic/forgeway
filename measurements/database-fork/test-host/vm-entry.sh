# shellcheck shell=bash
# Sourced by test.sh before its step 3 boots the VM. The measurement agents on this Mac share a machine lock, a
# directory named by MF_VM_LOCK_DIR: a final run holds mf-vm.lock/ and runs alone, mf-vm.next marks the final waiting
# for the machine, and a VM test holds mf-vm.tests/<slice>/ with an owner file (slice, time, command).
#
# hold_vm_entry COMMAND takes this slice's entry, mf-vm.tests/database-fork/, and arranges for it to be released when
# the shell exits, failures and HUP, INT, QUIT and TERM included. It refuses (returns 1, entry not held) when
# MF_VM_LOCK_DIR does not name an existing directory (it is never made), when the entry is already there (another test
# of this slice: its entry is left as it was), and while mf-vm.lock or mf-vm.next exists. The entry is made before the
# two markers are looked at, so a final that checks for test entries and then takes the lock cannot start in between
# unseen.
#
# vm_entry_stops VM, called before anything that may start the VM (run.sh included), makes the release stop VM first.
# release_vm_entry removes the entry only once VM is stopped: its stop succeeds, limactl lists it as Stopped, or VM does
# not exist (its status listing fails and the listing of all names succeeds without it). Otherwise (another status, or
# no listing that can be read) it keeps the entry, so no final starts beside the running VM, prints a fixed message
# saying so and returns 1. The exit path calls it, and so can the script itself to see the stop's result.
VM_ENTRY=
VM_ENTRY_VM=
vm_entry_stops() { VM_ENTRY_VM=$1; }
vm_stopped() { # VM: listed as Stopped, or not there at all
  local status names
  if status=$(limactl list --format '{{.Status}}' "$1" 2>/dev/null); then [ "$status" = Stopped ]; return; fi
  names=$(limactl list --format '{{.Name}}' 2>/dev/null) || return 1
  case $'\n'"$names"$'\n' in *$'\n'"$1"$'\n'*) return 1 ;; esac
}
release_vm_entry() {
  [ -n "$VM_ENTRY" ] || return 0
  if [ -n "$VM_ENTRY_VM" ] && ! limactl stop "$VM_ENTRY_VM" >/dev/null 2>&1 && ! vm_stopped "$VM_ENTRY_VM"; then
    echo "the VM could not be stopped: the machine lock entry mf-vm.tests/database-fork is kept, so no final starts" \
      "beside it; stop the VM, then remove the entry" >&2
    VM_ENTRY='' VM_ENTRY_VM=''
    return 1
  fi
  VM_ENTRY_VM=
  rm -f "$VM_ENTRY/owner"
  rmdir "$VM_ENTRY" 2>/dev/null
  VM_ENTRY=
}
hold_vm_entry() {
  local s=${MF_VM_LOCK_DIR:-}
  if [ -z "$s" ] || [ ! -d "$s" ]; then
    echo "MF_VM_LOCK_DIR does not name the machine lock's directory: not starting the VM" >&2; return 1
  fi
  mkdir "$s/mf-vm.tests" 2>/dev/null || [ -d "$s/mf-vm.tests" ] || return 1
  if ! mkdir "$s/mf-vm.tests/database-fork" 2>/dev/null; then
    echo "$s/mf-vm.tests/database-fork exists: another test of this slice holds it; not starting the VM" >&2; return 1
  fi
  VM_ENTRY=$s/mf-vm.tests/database-fork
  trap release_vm_entry EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 131' QUIT
  trap 'exit 143' TERM
  printf 'slice database-fork\ntime %s\ncommand %s\n' "$(date '+%Y-%m-%d %H:%M:%S %z')" "$1" > "$VM_ENTRY/owner"
  if [ -e "$s/mf-vm.lock" ] || [ -e "$s/mf-vm.next" ]; then
    release_vm_entry
    echo "a final run holds the machine or waits for it ($s/mf-vm.lock or mf-vm.next exists): not starting the VM" >&2
    return 1
  fi
}
