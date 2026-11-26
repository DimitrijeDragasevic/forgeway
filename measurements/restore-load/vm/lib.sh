# shellcheck shell=bash
# Helpers shared by measure.sh (sourced, not run). They use STATE (config.sh),
# and RUN and MFT (measure.sh). The network helpers are restore-network's.

# net_steps K: prints the steps file that sets up copy K's network, one step
# per line, its name and then the command (mftool runs each command directly,
# so no argument holds a space). Namespace mfK holds tap0 (172.16.0.1/30, the
# guest is always 172.16.0.2) and a veth to the VM's root namespace; the copy
# is reached from outside at 10.210.K.2:8080, which the namespace DNATs to the
# guest. tap0 has the same MAC in every namespace, so the gateway entry in the
# guest's ARP cache taken into the snapshot stays valid after a restore.
# neigh_pin is the permanent neighbour entry for the guest: compute-fork found
# that copies without it can wait about 1 s for the guest's address to be
# resolved, a slow copy that has nothing to do with load. The step names are
# checks.py's REQUIRED_STEPS (test_lib.py holds the two together).
net_steps() {
  local k=$1 ns=mf$1
  cat <<EOF
netns_add ip netns add $ns
lo_up ip -n $ns link set lo up
tap_add ip -n $ns tuntap add tap0 mode tap
tap_mac ip -n $ns link set tap0 address 06:00:ac:10:00:01
tap_addr ip -n $ns addr add 172.16.0.1/30 dev tap0
tap_up ip -n $ns link set tap0 up
neigh_pin ip -n $ns neigh replace 172.16.0.2 lladdr 06:00:ac:10:00:02 dev tap0 nud permanent
veth_add ip link add mfh$k type veth peer name veth0 netns $ns
veth_host_addr ip addr add 10.210.$k.1/24 dev mfh$k
veth_host_up ip link set mfh$k up
veth_ns_addr ip -n $ns addr add 10.210.$k.2/24 dev veth0
veth_ns_up ip -n $ns link set veth0 up
ip_forward ip netns exec $ns sysctl -qw net.ipv4.ip_forward=1
dnat ip netns exec $ns iptables -t nat -A PREROUTING -d 10.210.$k.2 -p tcp --dport 8080 -j DNAT --to-destination 172.16.0.2:8080
EOF
}

# pool_add K: makes copy K's network ahead of time, outside any timed window,
# with mftool netup (its readings go to $RUN/pool/entry-K.json), and marks the
# entry free. A restore takes it by renaming the marker (pool_claim), so the
# window holds no network setup and only load can make it longer.
pool_add() {
  local k=$1
  mkdir -p "$RUN/pool"
  rm -f "$RUN/pool/free-$k" "$RUN/pool/used-$k"
  net_steps "$k" >"$RUN/pool/steps-$k"
  "$MFT" netup -steps "$RUN/pool/steps-$k" -times "$RUN/pool/entry-$k.json"
  : >"$RUN/pool/free-$k"
}
pool_claim() { echo "$RUN/pool/free-$1:$RUN/pool/used-$1"; }

# pin_held K: true when namespace mfK still holds the permanent neighbour
# entry neigh_pin set for the guest, false when it does not, null when it
# could not be read. Read right after a copy's first answer.
pin_held() {
  local n
  n=$(ip -n "mf$1" neigh show to 172.16.0.2 dev tap0 2>/dev/null) || { echo null; return; }
  if [[ $n == *"lladdr 06:00:ac:10:00:02"*PERMANENT* ]]; then echo true; else echo false; fi
}

# fc_net_down K: removes copy K's veth (with its peer) and its namespace.
# ip netns del only unmounts the namespace; the kernel destroys it later, so
# measure.sh waits SETTLE_S just before every timed restore.
fc_net_down() {
  ip link del "mfh$1" 2>/dev/null || true
  ip netns del "mf$1" 2>/dev/null || true
  rm -f "$RUN/pool/free-$1" "$RUN/pool/used-$1" "$RUN/pool/steps-$1" "$RUN/pool/entry-$1.json"
}

fc_url() { echo "http://10.210.$1.2:8080"; }

fc_config() { # -> Firecracker config file path of the source microVM
  local cfg=$STATE/fc.json
  cat >"$cfg" <<EOF
{
  "boot-source": {
    "kernel_image_path": "$STATE/vmlinux",
    "boot_args": "console=ttyS0 quiet reboot=k panic=1 root=/dev/vda ro init=/opt/mf/init"
  },
  "drives": [{"drive_id": "rootfs", "path_on_host": "$STATE/rootfs.ext4", "is_root_device": true, "is_read_only": true}],
  "machine-config": {"vcpu_count": $FC_VCPUS, "mem_size_mib": $FC_MEM_MIB},
  "network-interfaces": [{"iface_id": "eth0", "guest_mac": "06:00:ac:10:00:02", "host_dev_name": "tap0"}]
}
EOF
  echo "$cfg"
}

# fc_threads K: per thread of copy K's Firecracker process, the time it has
# run on a CPU and the time it has waited for one while runnable (from the
# thread's schedstat, ns), its number of timeslices and its name, as a JSON
# array; null when the process cannot be read. compute-fork's reader. The
# process started inside the copy's window, so its counters cover the window
# up to the moment of reading, just after the first answer. PROC (default
# /proc) is for the offline tests.
fc_threads() {
  local pid t run wait slices out
  pid=$(cat "$RUN/fc$1.pid" 2>/dev/null) || { echo null; return; }
  out=$(for t in "${PROC:-/proc}/$pid"/task/*; do
    read -r run wait slices <"$t/schedstat" 2>/dev/null || continue
    printf '%s %s %s %s\n' "$run" "$wait" "$slices" "$(cat "$t/comm" 2>/dev/null)"
  done)
  [[ -n $out ]] || { echo null; return; }
  jq -Rsc '[split("\n")[] | select(length > 0)
    | capture("^(?<r>[0-9]+) (?<w>[0-9]+) (?<n>[0-9]+) (?<c>.*)$")
    | {thread: .c, on_cpu_ms: ((.r | tonumber) / 1e6), runqueue_wait_ms: ((.w | tonumber) / 1e6),
       timeslices: (.n | tonumber)}]' <<<"$out"
}

# pid_gone PID: kills PID and waits until it has gone. A process this shell
# started is a zombie until reaped, so the wait stops at that state and then
# reaps it (wait fails harmlessly for a process that is not this shell's).
pid_gone() {
  local st
  kill -9 "$1" 2>/dev/null || true
  while st=$(cat "/proc/$1/stat" 2>/dev/null); do
    st=${st##*) }
    [[ ${st%% *} == Z ]] && break
    sleep 0.01
  done
  wait "$1" 2>/dev/null || true
}

fc_kill() { # copy index
  local pidf=$RUN/fc$1.pid
  if [[ -f $pidf ]]; then
    pid_gone "$(<"$pidf")"
    rm -f "$pidf"
  fi
  rm -f "$RUN/fc$1.sock"
}

fc_api() { # copy method path [json]
  curl -fsS --unix-socket "$RUN/fc$1.sock" -X "$2" "http://localhost$3" \
    -H 'Content-Type: application/json' ${4:+-d "$4"}
}
