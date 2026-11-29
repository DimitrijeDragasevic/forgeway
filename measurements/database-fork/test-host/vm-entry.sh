# shellcheck shell=bash
# Sourced by test.sh before its step 3 boots the VM. The measurement agents on this Mac share a machine lock, a
# directory named by MF_VM_LOCK_DIR: a final run holds mf-vm.lock/ and runs alone, mf-vm.next marks the final waiting
# for the machine, and a VM test holds mf-vm.tests/<slice>/ with an owner file (slice, time, command).
#
# hold_vm_entry COMMAND takes this slice's entry, mf-vm.tests/database-fork/, and arranges for it to be removed when
# the shell exits, failures and HUP, INT and TERM included. It refuses (returns 1, entry not held) when MF_VM_LOCK_DIR
# is not a directory, when the entry is already there (another test of this slice: its entry is left as it was), and
# while mf-vm.lock or mf-vm.next exists. The entry is made before the two markers are looked at, so a final that
# checks for test entries and then takes the lock cannot start in between unseen.
VM_ENTRY=
drop_vm_entry() {
  [ -n "$VM_ENTRY" ] || return 0
  rm -f "$VM_ENTRY/owner"
  rmdir "$VM_ENTRY" 2>/dev/null
  VM_ENTRY=
}
hold_vm_entry() {
  local s=${MF_VM_LOCK_DIR:-}
  if [ -z "$s" ] || [ ! -d "$s" ]; then
    echo "MF_VM_LOCK_DIR does not name the machine lock's directory: not starting the VM" >&2; return 1
  fi
  mkdir -p "$s/mf-vm.tests" || return 1
  if ! mkdir "$s/mf-vm.tests/database-fork" 2>/dev/null; then
    echo "$s/mf-vm.tests/database-fork exists: another test of this slice holds it; not starting the VM" >&2; return 1
  fi
  VM_ENTRY=$s/mf-vm.tests/database-fork
  trap drop_vm_entry EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
  printf 'slice database-fork\ntime %s\ncommand %s\n' "$(date '+%Y-%m-%d %H:%M:%S %z')" "$1" > "$VM_ENTRY/owner"
  if [ -e "$s/mf-vm.lock" ] || [ -e "$s/mf-vm.next" ]; then
    drop_vm_entry
    echo "a final run holds the machine or waits for it ($s/mf-vm.lock or mf-vm.next exists): not starting the VM" >&2
    return 1
  fi
}
