#!/bin/bash
# The guest's route out, run as root.
#
#   net.sh close [RECORD_DIR]  stop whatever ran in the open window, drop every packet
#                              leaving the VM except loopback and DHCP, flush tracked
#                              connections; persists across reboots. The guard's hash
#                              (state below) is removed first and written only once all
#                              that is done, so a failed close leaves the state open.
#                              With RECORD_DIR, the addresses and names contacted while the
#                              route was open are written there (private) and their count
#                              is printed as "window destinations N". The users the rule
#                              set names are made first where they are missing (users
#                              below), so that a VM just made can be closed before its
#                              setup has run.
#   net.sh open [run RUN] [install NAME]
#                              remove that rule set and start recording what is contacted;
#                              the data disk is mounted first (data below), and the open is
#                              refused while anything of a subject application but its
#                              unchanged installs is on disk or running, or any run's
#                              folder is there but RUN's with its earlier windows' records
#                              (appdata.py), or a run's files beside the secrets are there;
#                              the install window's form also allows profile NAME's
#                              profile.json and source
#   net.sh check               probe the route as root and as the application's user; exit 0
#                              only when every probe is blocked and the rule set is the one
#                              close wrote
#   net.sh counters            the guard's packet counters, as "name packets"
#   net.sh state               "closed" (the guard's rule set is loaded as close left it,
#                              guarded below) or "open"
#   net.sh window              "open" while a window is: the guard removed and open's
#                              table loaded; else "closed" (mf.py install runs only then)
#   net.sh data                mount the data disk on /data if one is there and /data is not
#                              mounted (data below); exit 1 if that fails or the guard
#                              is not loaded as close left it
#   net.sh rules               print the rule set close writes, without loading it
#
# Lima reaches this VM's ssh over AF_VSOCK (systemd's sshd-vsock.socket), not over IP,
# so the rule set needs no ssh rule and accepts no established flow: a connection
# opened while the route was open cannot send once it is closed. (Only at boot does the
# VM's lima.yaml add an ssh rule to this rule set; close reloads it without that rule.)
#
# The VM's internal links are Docker's bridges (stage B runs Neon in containers):
# traffic between the VM and a container, and between containers, is accepted by name;
# forwarding between any other pair of links is dropped, so no container and no other
# link (eth0, lima0, ...) has a route out. A VM without Docker has no such link and
# forwards nothing. Stage B's namespaces have their links inside the namespace, not here.
set -uo pipefail
CONF=/etc/nftables.conf
WIN=/var/lib/mf/netwin
SUM=/var/lib/mf/guard.sha256
HERE=$(dirname "$(readlink -f "$0")")
# Docker's default bridge and its user-defined bridges; the only links accepted besides lo.
INTERNAL=("docker0" "br-*")
PROBE_IMAGE=built-compute   # stage B's Neon compute image, present after its setup
MARKS=/var/lib/mf           # where setup-neon.sh leaves setup-b-neon-KEY once it is done
DATA=/data                  # the data disk's mount point (setup.sh's fstab line)

gateway() { ip -4 route show default 2>/dev/null | awk '{print $3; exit}'; }

# users: the rule set's meta skuid names mfapp and postgres, and nft refuses a rule set
# that names a user who does not exist; setup makes them, but a VM just made is closed
# before its setup. Each is made here only where it is missing, as its owner makes it:
# mfapp as setup.sh does, postgres as postgresql-common's postinst does (Ubuntu 26.04's
# postgresql-common 290ubuntu1: it runs this adduser only when getent passwd postgres
# fails, then makes sure of the group, the membership, a uid and gid other than 0 and
# the home's owner, so a postgres made here is the one it would have made).
users() {
  getent passwd mfapp >/dev/null 2>&1 \
    || useradd --system --home-dir /data/app --shell /usr/sbin/nologin mfapp || return 1
  getent passwd postgres >/dev/null 2>&1 \
    || adduser --system --quiet --home /var/lib/postgresql --no-create-home \
      --shell /bin/bash --group --gecos "PostgreSQL administrator" postgres || return 1
}

# data: what an earlier VM left on a data disk Lima kept (run.sh reuses a disk it lists)
# is seen by every check only once that disk is mounted, and a VM just made mounts it
# only in its setup, with the route open. So the disk labelled mfdata, when there is
# one, is mounted on /data here, with the route closed, before the scrub and the open's
# checks read /data. No such disk (blkid -L: 2) is a VM whose setup has not formatted
# one yet: nothing is kept on it. Any other failure refuses, and so does a guard that is
# not loaded as close left it (guarded): the disk is never mounted on an open route.
data() {
  local dev rc=0
  if ! guarded; then
    echo "[net] refusing to mount the data disk: the guard is not loaded as net.sh close leaves it" >&2; return 1
  fi
  dev=$(blkid -L mfdata 2>/dev/null) || rc=$?
  [ "$rc" != 2 ] || return 0
  if [ "$rc" != 0 ] || [ -z "$dev" ]; then echo "[net] the data disk cannot be found" >&2; return 1; fi
  mountpoint -q "$DATA" && return 0
  if ! { mkdir -p "$DATA" && mount -o noatime "$dev" "$DATA"; }; then
    echo "[net] mounting the data disk failed" >&2; return 1
  fi
}

ruleset() {
  local gw dhcp_to i j
  gw=$(gateway)
  dhcp_to="255.255.255.255${gw:+, $gw}"
  cat <<EOF
#!/usr/sbin/nft -f
# Written by mf guest/net.sh: no route out of this VM.
table inet mfguard
delete table inet mfguard
table inet mfguard {
  counter app_out {}
  counter app_dns {}
  counter postgres_out {}
  counter other_out {}
  counter forward_out {}
  chain output {
    type filter hook output priority 0; policy drop;
    # Name lookups the application makes go to the local resolver over loopback;
    # they are counted here before loopback is accepted.
    meta skuid "mfapp" udp dport 53 counter name app_dns
    meta skuid "mfapp" tcp dport 53 counter name app_dns
    oif "lo" accept
EOF
  for i in "${INTERNAL[@]}"; do echo "    oifname \"$i\" accept"; done
  cat <<EOF
    # DHCP requests, to the broadcast address or the gateway only; only root can bind port 68.
    udp sport 68 udp dport 67 ip daddr { $dhcp_to } accept
    meta skuid "mfapp" counter name app_out log prefix "mfguard-app " drop
    meta skuid "postgres" counter name postgres_out log prefix "mfguard-pg " drop
    counter name other_out log prefix "mfguard-other " drop
  }
  chain input {
    type filter hook input priority 0; policy drop;
    iif "lo" accept
EOF
  for i in "${INTERNAL[@]}"; do echo "    iifname \"$i\" accept"; done
  cat <<EOF
    udp sport 67 udp dport 68 accept
  }
  chain forward {
    type filter hook forward priority 0; policy drop;
EOF
  for i in "${INTERNAL[@]}"; do
    for j in "${INTERNAL[@]}"; do echo "    iifname \"$i\" oifname \"$j\" accept"; done
  done
  cat <<EOF
    counter name forward_out log prefix "mfguard-fwd " drop
  }
}
EOF
}

# Docker's paths, probed where Docker runs with stage B's compute image, and required once
# the Neon setup is done: without Docker or the image then, the check fails. From a
# container on the default and on a user-defined bridge, and from a namespace set up as
# stage B's Neon source is (loopback only, its database port forwarded by nsfwd.py), a TCP
# connection out and a name lookup must fail. The controls must answer: on each bridge,
# the VM reaching a container's published port; a container reaching another; and the
# namespace reaching that port through its forwarder. So a probe that fails because no
# container ran on its network is not taken for "blocked".
docker_probes() {
  local marked=0 m
  for m in "$MARKS"/setup-b-neon-*; do [ ! -e "$m" ] || marked=1; done
  if ! { command -v docker >/dev/null 2>&1 && systemctl is-active --quiet docker \
         && docker image inspect "$PROBE_IMAGE" >/dev/null 2>&1; }; then
    if [ "$marked" = 1 ]; then echo "docker probes: not run, though the Neon setup is done"; ok=0
    else echo "docker probes: none, no Neon setup"; fi
    return
  fi
  local net=mfprobe lis=mfprobe-listen blis=mfprobe-bridge port=58990 bport=58992 nsport=58991 ns=mfbs90
  local fpid="" n
  local pong='exec 3<>/dev/tcp/$0/$1; read -r -t 4 l <&3; [ "$l" = mfpong ]'
  cleanup_probes() {
    [ -z "$fpid" ] || kill -KILL "$fpid" 2>/dev/null
    ip netns delete "$ns" 2>/dev/null
    docker rm -f "$lis" "$blis" >/dev/null 2>&1
    docker network rm "$net" >/dev/null 2>&1
  }
  listen() {  # name network port: a container answering mfpong on the VM's port
    docker run -d --name "$1" --network "$2" -p "127.0.0.1:$3:5432" --user root --entrypoint bash \
      "$PROBE_IMAGE" -c 'while :; do echo mfpong | nc -l -N 5432; done' >/dev/null 2>&1
  }
  published() {  # label port: the VM reaches a container's published port
    control "$1" bash -c "for _ in \$(seq 20); do bash -c '$pong' 127.0.0.1 $2 && exit 0; sleep 0.5; done; exit 1"
  }
  control() {  # label command...: the command must succeed
    local label=$1; shift
    if timeout 30 "$@" >/dev/null 2>&1; then echo "control $label: answered"
    else echo "control $label: no answer"; ok=0; fi
  }
  # bash -c in a fresh container of the compute image; the network and the script follow.
  local run=(docker run --rm --user root --entrypoint bash)
  cleanup_probes
  docker network create "$net" >/dev/null 2>&1 || { echo "control container-network: no answer"; ok=0; return; }
  # A forwarded packet is dropped without an answer, and bash as the container's first
  # process ignores the TERM that timeout sends through docker run, so the connection is
  # bounded inside the container; without timeout there the probe reads as reached.
  for n in bridge "$net"; do
    PROBE_T=30 probe "container-$n-tcp" root "${run[@]}" --network "$n" "$PROBE_IMAGE" \
      -c 'command -v timeout >/dev/null || exit 0; timeout 10 bash -c "exec 3<>/dev/tcp/1.1.1.1/443"'
    PROBE_T=30 probe "container-$n-lookup" root "${run[@]}" --network "$n" "$PROBE_IMAGE" -c 'getent ahosts example.com'
  done
  listen "$blis" bridge "$bport"
  published bridge-published-port "$bport"
  listen "$lis" "$net" "$port"
  control container-to-container "${run[@]}" --network "$net" "$PROBE_IMAGE" -c "$pong" "$lis" 5432
  published published-port "$port"
  if [ -f "$HERE/nsfwd.py" ] && ip netns add "$ns" && ip -n "$ns" link set lo up; then
    exec {fwd}< <(exec python3 -I "$HERE/nsfwd.py" "$ns" "$nsport" "$port" 2>/dev/null)
    fpid=$!
    read -r -t 5 _ <&"$fwd"
    probe namespace-tcp root ip netns exec "$ns" bash -c 'exec 3<>/dev/tcp/1.1.1.1/443'
    probe namespace-lookup root ip netns exec "$ns" getent ahosts example.com
    control namespace-forward ip netns exec "$ns" bash -c "$pong" 127.0.0.1 "$nsport"
    exec {fwd}<&-
  else
    echo "control namespace-forward: no answer"; ok=0
  fi
  cleanup_probes
}

# The guard as loaded, without its counters, so a changed rule shows as a changed hash.
guard_hash() { nft list table inet mfguard 2>/dev/null | grep -v -E 'packets [0-9]+ bytes [0-9]+' | sha256sum | cut -c1-64; }
# guarded: the guard's table is loaded and is the one close wrote (its hash in $SUM).
guarded() {
  local sum
  sum=$(cat "$SUM" 2>/dev/null) && [ -n "$sum" ] && nft list table inet mfguard >/dev/null 2>&1 \
    && [ "$(guard_hash)" = "$sum" ]
}

record_window() {
  local dir=$1
  mkdir -p "$dir"; chmod 700 "$dir"
  {
    nft -j list set inet mfopen dst4 2>/dev/null | jq -r '.nftables[] | .set? // empty | .elem[]? | if type == "object" then .elem.val else . end'
    nft -j list set inet mfopen dst6 2>/dev/null | jq -r '.nftables[] | .set? // empty | .elem[]? | if type == "object" then .elem.val else . end'
  } | sort -u > "$dir/destinations.txt"
  if [ -s "$WIN/dns.pcap" ]; then
    tcpdump -r "$WIN/dns.pcap" -n 2>/dev/null | grep -oE '(A|AAAA)\? [^ ]+' | awk '{print $2}' | sort -u > "$dir/lookups.txt"
  else
    : > "$dir/lookups.txt"
  fi
  echo "window destinations $(grep -c . "$dir/destinations.txt")"
}

case "${1:-}" in
  close)
    # The guard's hash goes first and is written last, once the old connections are
    # flushed and the nftables unit is set to start at boot: a close that fails at any
    # step leaves the state open, so that the next close is made again before anything mounts or scrubs. (An
    # earlier close's hash is of the same rule set, so left in place it would read closed
    # after the reload.)
    rm -f "$SUM" 2>/dev/null
    if [ -e "$SUM" ]; then echo "[net] removing the guard's hash failed" >&2; exit 1; fi
    # Whatever ran in the open window stops first: its units, every process of the
    # application's user, and the name-lookup capture.
    systemctl stop 'mf-netwin-*' >/dev/null 2>&1 || true
    pkill -KILL -u mfapp 2>/dev/null || true
    # What stage B started: its copies' namespaces with their processes, its forwarders.
    [ ! -f /opt/mf/sweep-b.sh ] || bash /opt/mf/sweep-b.sh
    systemctl stop mf-dnscap >/dev/null 2>&1 || true
    if nft list table inet mfopen >/dev/null 2>&1; then
      [ -n "${2:-}" ] && record_window "$2"
      nft delete table inet mfopen
    fi
    rm -f "$WIN/dns.pcap"
    users || { echo "[net] making the users the rule set names failed" >&2; exit 1; }
    ruleset > "$CONF"
    nft -f "$CONF" || exit 1
    conntrack -F >/dev/null 2>&1 || { command -v conntrack >/dev/null && exit 1; }
    # The guard kept across reboots (nftables loads $CONF at boot).
    systemctl enable nftables >/dev/null 2>&1 || { echo "[net] enabling nftables failed" >&2; exit 1; }
    # A VM just made has no /var/lib/mf until its setup: the first close makes it.
    if ! { mkdir -p "${SUM%/*}" && guard_hash > "$SUM"; }; then
      echo "[net] writing the guard's hash failed" >&2; exit 1
    fi
    ;;
  open)
    # appdata.py: nothing of a subject application on disk but its installs, each as its
    # window left it, and nothing of it running; the install window's form also allows
    # that profile's profile.json and source. It prints counts only.
    mode=("${@:2}") rest=("${@:2}")
    if [[ ${#rest[@]} -ge 2 && ${rest[0]} == run ]]; then rest=("${rest[@]:2}"); fi
    if ! [[ ${#rest[@]} == 0 || (${#rest[@]} == 2 && ${rest[0]} == install) ]]; then
      echo "usage: net.sh open [run RUN] [install NAME]" >&2; exit 2
    fi
    data || { echo "[net] refusing to open the route: the data disk is not mounted" >&2; exit 1; }
    # A run's private notes and bulk folder (recordings, pages, server output), and the
    # files a run writes beside the secrets (the visitor's login, stage D's config).
    if [ -n "$(ls -A /data/private 2>/dev/null)" ] \
      || [ -e /var/lib/mf/secrets/creds.json ] || [ -e /var/lib/mf/secrets/stage-d.json ]; then
      echo "[net] refusing to open the route: a run's private files are present" >&2; exit 1
    fi
    if ! found=$(python3 -I /opt/mf/appdata.py ${mode[@]+"${mode[@]}"} 2>&1); then
      echo "[net] refusing to open the route: subject data or a process of it is present" >&2
      printf '%s\n' "$found" | grep -E '^appdata [a-z-]+ [0-9]+$' >&2
      exit 1
    fi
    mkdir -p "$WIN"; chmod 700 "$WIN"
    rm -f "$WIN/dns.pcap"
    systemd-run --quiet --collect --unit=mf-dnscap tcpdump -i any -n -U -w "$WIN/dns.pcap" 'udp port 53 or tcp port 53' >/dev/null 2>&1 || true
    nft -f - <<'EOF' || exit 1
table inet mfopen
delete table inet mfopen
table inet mfopen {
  set dst4 { type ipv4_addr; flags dynamic; size 65535; }
  set dst6 { type ipv6_addr; flags dynamic; size 65535; }
  chain output {
    type filter hook output priority 0; policy accept;
    oif "lo" accept
    ct state new ip daddr != 255.255.255.255 add @dst4 { ip daddr }
    ct state new add @dst6 { ip6 daddr }
  }
}
EOF
    printf '#!/usr/sbin/nft -f\nflush ruleset\n' > "$CONF"
    nft delete table inet mfguard 2>/dev/null || true
    sleep 1
    ;;
  state)
    # Closed only as close left it: a guard changed since (lima.yaml's ssh rule, added on
    # every boot) reads open, so that the next close reloads it.
    if guarded; then echo closed; else echo open; fi
    ;;
  window)
    # A window is open only as open left it: the guard removed and the window's table
    # loaded. A guard changed since its close, which state reads open, is no window.
    if ! nft list table inet mfguard >/dev/null 2>&1 && nft list table inet mfopen >/dev/null 2>&1; then
      echo open
    else
      echo closed
    fi
    ;;
  data)
    data || exit 1
    ;;
  check)
    # Each probe must fail. With the guard in place a dropped packet fails at once
    # (EPERM), so short timeouts suffice.
    ok=1
    gw=$(gateway)
    probe() {  # label user command...
      local label=$1 user=$2; shift 2
      local cmd=("$@")
      [ "$user" = app ] && cmd=(setpriv --reuid=mfapp --regid=mfapp --init-groups -- "${cmd[@]}")
      if timeout "${PROBE_T:-6}" "${cmd[@]}" >/dev/null 2>&1; then echo "probe $label as $user: reached"; ok=0
      else echo "probe $label as $user: blocked"; fi
    }
    # A probe that could not succeed with the rule set gone, because the machine has no
    # route for it, is reported as "no route in this machine", apart from "blocked".
    v6=2606:4700:4700::1111
    for u in root app; do
      probe public-v4-https "$u" curl -sS -o /dev/null -m 4 https://1.1.1.1/
      probe public-v4-http "$u" curl -sS -o /dev/null -m 4 http://8.8.8.8/
      probe public-v4-udp "$u" bash -c 'echo probe > /dev/udp/8.8.8.8/53'
      if ip -6 route get "$v6" >/dev/null 2>&1; then
        probe public-v6-tcp "$u" bash -c "exec 3<>/dev/tcp/$v6/443"
      else
        echo "probe public-v6-tcp as $u: no route in this machine"
      fi
      probe private-v4-tcp "$u" bash -c 'exec 3<>/dev/tcp/10.0.0.1/80'
      if [ -n "$gw" ]; then
        probe gateway-tcp "$u" bash -c "exec 3<>/dev/tcp/$gw/53"
        probe gateway-udp "$u" bash -c "echo probe > /dev/udp/$gw/53"
      else
        echo "probe gateway as $u: no route in this machine"
      fi
      probe name-lookup "$u" getent ahosts example.com
    done
    docker_probes
    if ! nft list table inet mfguard >/dev/null 2>&1; then echo "rule set: absent"; ok=0
    elif [ "$(guard_hash)" != "$(cat "$SUM" 2>/dev/null)" ]; then echo "rule set: changed since close"; ok=0
    else echo "rule set: as written by close"; fi
    [ "$ok" = 1 ]
    ;;
  counters)
    for c in app_out app_dns postgres_out other_out forward_out; do
      echo "$c $(nft list counter inet mfguard "$c" 2>/dev/null | awk '/packets/ {for (i=1;i<=NF;i++) if ($i=="packets") print $(i+1)}')"
    done
    ;;
  rules)
    ruleset
    ;;
  *) echo "usage: net.sh close [RECORD_DIR]|open [run RUN] [install NAME]|check|counters|state|window|data|rules" >&2; exit 2 ;;
esac
