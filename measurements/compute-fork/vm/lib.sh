# shellcheck shell=bash
# Helpers shared by measure.sh (sourced, not run).

# Network for microVM copy $1: namespace mf$1 holds tap0 (172.16.0.1/30, the
# guest is always 172.16.0.2) and a veth to the VM's root namespace. The copy
# is reached from outside at 10.210.$1.2:8080, which the namespace DNATs to
# the guest. Every copy keeps the same guest address and MAC, and tap0 gets
# the same MAC in every namespace, so the gateway entry in the guest's ARP
# cache taken into the snapshot stays valid after restore.
fc_net_up() {
  local k=$1 ns=mf$1
  ip netns add "$ns"
  ip -n "$ns" link set lo up
  ip -n "$ns" tuntap add tap0 mode tap
  ip -n "$ns" link set tap0 address 06:00:ac:10:00:01
  ip -n "$ns" addr add 172.16.0.1/30 dev tap0
  ip -n "$ns" link set tap0 up
  ip link add "mfh$k" type veth peer name veth0 netns "$ns"
  ip addr add "10.210.$k.1/24" dev "mfh$k"
  ip link set "mfh$k" up
  ip -n "$ns" addr add "10.210.$k.2/24" dev veth0
  ip -n "$ns" link set veth0 up
  ip netns exec "$ns" sysctl -qw net.ipv4.ip_forward=1
  ip netns exec "$ns" iptables -t nat -A PREROUTING -d "10.210.$k.2" -p tcp --dport 8080 \
    -j DNAT --to-destination 172.16.0.2:8080
}

fc_net_down() {
  ip link del "mfh$1" 2>/dev/null || true
  ip netns del "mf$1" 2>/dev/null || true
}

fc_url() { echo "http://10.210.$1.2:8080"; }

fc_config() { # build [init] -> Firecracker config file path
  local b=$1 init=${2:-/opt/mf/init} cfg=$STATE/fc-$1${2:+-$(basename "$2")}.json
  cat >"$cfg" <<EOF
{
  "boot-source": {
    "kernel_image_path": "$STATE/vmlinux",
    "boot_args": "console=ttyS0 quiet reboot=k panic=1 root=/dev/vda ro init=$init mf.build=$b"
  },
  "drives": [{"drive_id": "rootfs", "path_on_host": "$STATE/rootfs.ext4", "is_root_device": true, "is_read_only": true}],
  "machine-config": {"vcpu_count": $FC_VCPUS, "mem_size_mib": $FC_MEM_MIB},
  "network-interfaces": [{"iface_id": "eth0", "guest_mac": "06:00:ac:10:00:02", "host_dev_name": "tap0"}]
}
EOF
  echo "$cfg"
}

fc_kill() { # copy index
  local pidf=$RUN/fc$1.pid
  if [[ -f $pidf ]]; then
    local pid
    pid=$(<"$pidf")
    kill -9 "$pid" 2>/dev/null || true
    while kill -0 "$pid" 2>/dev/null; do sleep 0.01; done
    rm -f "$pidf"
  fi
  rm -f "$RUN/fc$1.sock"
}

fc_api() { # copy method path [json]
  curl -fsS --unix-socket "$RUN/fc$1.sock" -X "$2" "http://localhost$3" \
    -H 'Content-Type: application/json' ${4:+-d "$4"}
}

meminfo_kb() { awk -v k="$1:" '$1==k {print $2}' /proc/meminfo; }

# The /proc/meminfo fields the memory samples keep, as one JSON object (kB).
# SecPageTables holds the stage-2 page tables KVM keeps for each guest.
meminfo_json() {
  awk 'BEGIN { printf "{" }
    $1 ~ /^(MemTotal|MemFree|MemAvailable|Cached|Mapped|AnonPages|Shmem|Slab|SUnreclaim|KernelStack|PageTables|SecPageTables):$/ {
      sub(":", "", $1); printf "%s\"%s\":%s", (n++ ? "," : ""), $1, $2 }
    END { print "}" }' /proc/meminfo
}
