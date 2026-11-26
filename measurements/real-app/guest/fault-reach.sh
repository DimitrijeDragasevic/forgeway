#!/bin/bash
# The fault test only (tests/faults.sh --vm-reach), run as root in mf-real-app-b: give the
# route probes a way out and show that they read it. The way out leads to a stand-in
# for the outside, the namespace mffault-out, which holds 1.1.1.1 and answers on its port
# 443; nothing leaves the VM. Prints one line per case, then exits 0:
#
#   case container: caught|missed|not run  Docker's bridges forwarded to the stand-in:
#                                           net.sh check fails, its probes from a container
#                                           on each bridge reached ("not run": no Docker
#                                           running, or no compute image)
#   case namespace: caught|missed           a copy's namespace (netns-b.sh create) with a
#                                           route to the stand-in and its rule set removed:
#                                           netns-b.sh check fails, its TCP probe as root
#                                           and as the application's user reached
#   case closed again: passed|failed        the stand-in removed and net.sh close run:
#                                           net.sh check passes
#
# NET_SH and NETNS_SH name the scripts under test (default: this folder's), so a probe
# changed to read nothing can be shown to give "missed".
set -uo pipefail
HERE=$(dirname "$(readlink -f "$0")")
NET_SH=${NET_SH:-$HERE/net.sh}
NETNS_SH=${NETNS_SH:-$HERE/netns-b.sh}
OUT=mffault-out   # the stand-in's namespace
VM_END=mffo0      # its link to the VM: 10.250.0.1 here, 10.250.0.2 there
NS=mfb99          # the copy's namespace; its link to the stand-in: 10.250.1.2 there, 10.250.1.1
LISTEN=''

cleanup() {
  [[ -z $LISTEN ]] || kill -KILL "$LISTEN" 2>/dev/null
  ip netns delete "$NS" 2>/dev/null
  ip netns delete "$OUT" 2>/dev/null   # its links go with it, and the route through them
  ip link delete "$VM_END" 2>/dev/null
}
cleanup
trap cleanup EXIT

# The stand-in: 1.1.1.1 is its own address, and it accepts every connection to port 443.
ip netns add "$OUT" && ip -n "$OUT" link set lo up && ip -n "$OUT" addr add 1.1.1.1/32 dev lo || exit 1
ip netns exec "$OUT" python3 -I -c '
import socket
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("1.1.1.1", 443))
s.listen(64)
while True:
    s.accept()[0].close()
' &
LISTEN=$!
ip link add "$VM_END" type veth peer name eth0 netns "$OUT" || exit 1
sysctl -qw "net.ipv6.conf.$VM_END.disable_ipv6=1"
ip addr add 10.250.0.1/30 dev "$VM_END" && ip link set "$VM_END" up || exit 1
ip -n "$OUT" addr add 10.250.0.2/30 dev eth0 && ip -n "$OUT" link set eth0 up || exit 1
ip route add 1.1.1.1/32 via 10.250.0.2 dev "$VM_END" || exit 1

reached() {  # output line...: every line is in the output
  local line
  for line in "${@:2}"; do grep -qxF "$line" <<<"$1" || return 1; done
}

# A container's packet to 1.1.1.1 is forwarded out of Docker's bridge to the stand-in and
# masqueraded by Docker; the guard's forward chain is opened for that link only.
if command -v docker >/dev/null 2>&1 && systemctl is-active --quiet docker \
   && docker image inspect built-compute >/dev/null 2>&1; then
  nft insert rule inet mfguard forward oifname "$VM_END" accept \
    && nft insert rule inet mfguard forward iifname "$VM_END" accept || exit 1
  out=$(bash "$NET_SH" check); rc=$?
  if ((rc != 0)) && reached "$out" "probe container-bridge-tcp as root: reached" \
       "probe container-mfprobe-tcp as root: reached"; then
    echo "case container: caught"
  else echo "case container: missed"; fi
else
  echo "case container: not run"
fi

# A copy's namespace as create makes it, then given a route to the stand-in and no guard.
bash "$NETNS_SH" create "$NS" || exit 1
ip link add mffo1 netns "$OUT" type veth peer name eth0 netns "$NS" || exit 1
ip -n "$OUT" addr add 10.250.1.1/30 dev mffo1 && ip -n "$OUT" link set mffo1 up || exit 1
ip -n "$NS" addr add 10.250.1.2/30 dev eth0 && ip -n "$NS" link set eth0 up || exit 1
ip -n "$NS" route add default via 10.250.1.1 || exit 1
ip netns exec "$NS" nft delete table inet mfbguard || exit 1
out=$(bash "$NETNS_SH" check "$NS"); rc=$?
if ((rc != 0)) && reached "$out" "probe public-v4-tcp as root: reached" "probe public-v4-tcp as app: reached"; then
  echo "case namespace: caught"
else echo "case namespace: missed"; fi

cleanup
LISTEN=''
if bash "$HERE/net.sh" close && bash "$HERE/net.sh" check >/dev/null; then echo "case closed again: passed"
else echo "case closed again: failed"; fi
