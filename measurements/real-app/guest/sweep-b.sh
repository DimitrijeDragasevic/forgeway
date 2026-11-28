#!/bin/bash
# Stops what stage B started, run as root: every process in a copy's (mfbN) or a microVM
# source's (mfbsN) network namespace, the namespaces themselves, the forwarders, the
# microVMs, the copies' uffd handlers, the copies' CRIU images (in memory) and the
# microVMs' API sockets; it empties the huge page pool, and removes every container,
# running or stopped (Neon's, and a probe's that net.sh check left), and Neon's network
# (stage_b.py scrub removes its storage). Called by net.sh close and by
# stage_b.py scrub; does nothing when stage B left nothing. Exits 3 when Docker is
# installed but not running once it was given its time to start, and 1 when a container
# could not be removed or may be left otherwise: a container list that cannot be read,
# a docker rm -f that fails, or any container still listed.
set -uo pipefail
rc=0
for ns in $(ip netns list 2>/dev/null | awk '$1 ~ /^mfbs?[0-9]+$/ {print $1}'); do
  pids=$(ip netns pids "$ns" 2>/dev/null)
  # shellcheck disable=SC2086  # one pid per word
  [[ -n $pids ]] && kill -KILL $pids 2>/dev/null
  for _ in $(seq 50); do [[ -z $(ip netns pids "$ns" 2>/dev/null) ]] && break; sleep 0.1; done
  ip netns delete "$ns"
done
pkill -KILL -f '/opt/mf/nsfwd\.py' 2>/dev/null
pkill -KILL -x firecracker 2>/dev/null
pkill -KILL -x mf-uffd-handler 2>/dev/null
rm -rf /dev/shm/mfb-criu /run/mfb-fc
# The huge page pool, once its microVMs are gone (MF_PROC: the tests' stand-in for /proc).
echo 0 2>/dev/null > "${MF_PROC:-/proc}/sys/vm/nr_hugepages"
if command -v docker >/dev/null; then
  # Just after the VM starts, Docker can still be starting, and one that failed may start
  # now: start waits for a start that is under way, starts it when it is not running and
  # returns at once when it runs, within MF_DOCKER_WAIT seconds.
  wait_s=${MF_DOCKER_WAIT:-120}
  systemctl is-active -q docker || timeout "$wait_s" systemctl start docker >/dev/null 2>&1
  if ! systemctl is-active -q docker; then
    echo "sweep-b: Docker did not start within $wait_s s ($(systemctl is-active docker)), so its containers cannot be listed or removed" >&2
    exit 3
  fi
  if ! ids=$(docker ps -aq); then
    echo "sweep-b: the container list cannot be read" >&2
    exit 1
  fi
  if [[ -n $ids ]]; then
    # shellcheck disable=SC2086  # one id per word
    docker rm -f $ids >/dev/null 2>&1 || { echo "sweep-b: removing the containers failed" >&2; rc=1; }
  fi
  docker network rm mfneon_default >/dev/null 2>&1
  if ! left=$(docker ps -aq); then
    echo "sweep-b: the container list cannot be read" >&2
    exit 1
  fi
  if [[ -n $left ]]; then
    echo "sweep-b: containers left $(($(wc -w <<<"$left")))" >&2
    rc=1
  fi
fi
exit $rc
