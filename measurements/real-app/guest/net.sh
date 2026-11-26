#!/bin/bash
# The guest's route out, run as root.
#
#   net.sh close [RECORD_DIR]  stop whatever ran in the open window, drop every packet
#                              leaving the VM except loopback and DHCP, flush tracked
#                              connections; persists across reboots. With RECORD_DIR, the
#                              addresses and names contacted while the route was open are
#                              written there (private) and their count is printed as
#                              "window destinations N".
#   net.sh open                remove that rule set and start recording what is contacted;
#                              refused while a database, the application, a stage, a dump or
#                              a run's private files are present
#   net.sh check               probe the route as root and as the application's user; exit 0
#                              only when every probe is blocked and the rule set is the one
#                              close wrote
#   net.sh counters            the guard's packet counters, as "name packets"
#   net.sh state               "closed" or "open"
#
# Lima reaches this VM's ssh over AF_VSOCK (systemd's sshd-vsock.socket), not over IP,
# so the rule set needs no ssh rule and accepts no established flow: a connection
# opened while the route was open cannot send once it is closed. (Only at boot does the
# VM's lima.yaml add an ssh rule to this rule set; close reloads it without that rule.)
set -uo pipefail
CONF=/etc/nftables.conf
WIN=/var/lib/mf/netwin
SUM=/var/lib/mf/guard.sha256

gateway() { ip -4 route show default 2>/dev/null | awk '{print $3; exit}'; }

ruleset() {
  local gw dhcp_to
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
  chain output {
    type filter hook output priority 0; policy drop;
    # Name lookups the application makes go to the local resolver over loopback;
    # they are counted here before loopback is accepted.
    meta skuid "mfapp" udp dport 53 counter name app_dns
    meta skuid "mfapp" tcp dport 53 counter name app_dns
    oif "lo" accept
    # DHCP requests, to the broadcast address or the gateway only; only root can bind port 68.
    udp sport 68 udp dport 67 ip daddr { $dhcp_to } accept
    meta skuid "mfapp" counter name app_out log prefix "mfguard-app " drop
    meta skuid "postgres" counter name postgres_out log prefix "mfguard-pg " drop
    counter name other_out log prefix "mfguard-other " drop
  }
  chain input {
    type filter hook input priority 0; policy drop;
    iif "lo" accept
    udp sport 67 udp dport 68 accept
  }
}
EOF
}

# The guard as loaded, without its counters, so a changed rule shows as a changed hash.
guard_hash() { nft list table inet mfguard 2>/dev/null | grep -v -E 'packets [0-9]+ bytes [0-9]+' | sha256sum | cut -c1-64; }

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
    # Whatever ran in the open window stops first: its units, every process of the
    # application's user, and the name-lookup capture.
    systemctl stop 'mf-netwin-*' >/dev/null 2>&1 || true
    pkill -KILL -u mfapp 2>/dev/null || true
    systemctl stop mf-dnscap >/dev/null 2>&1 || true
    if nft list table inet mfopen >/dev/null 2>&1; then
      [ -n "${2:-}" ] && record_window "$2"
      nft delete table inet mfopen
    fi
    rm -f "$WIN/dns.pcap"
    ruleset > "$CONF"
    nft -f "$CONF" || exit 1
    guard_hash > "$SUM"
    conntrack -F >/dev/null 2>&1 || { command -v conntrack >/dev/null && exit 1; }
    systemctl enable nftables >/dev/null 2>&1
    ;;
  open)
    if pgrep -x postgres >/dev/null || pgrep -u mfapp >/dev/null; then
      echo "[net] refusing to open the route: a database or application process is running" >&2; exit 1
    fi
    if [ -n "$(systemctl list-units --no-legend --state=active 'mf-stage-*' 2>/dev/null)" ]; then
      echo "[net] refusing to open the route: a stage is running" >&2; exit 1
    fi
    if [ -n "$(ls -A /data/dumps 2>/dev/null)" ]; then
      echo "[net] refusing to open the route: a dump is present" >&2; exit 1
    fi
    # A run's private notes and bulk folder (recordings, pages, server output), and the
    # files a run writes beside the secrets (the visitor's login, stage D's config).
    if [ -n "$(ls -A /data/private 2>/dev/null)" ] \
      || [ -e /var/lib/mf/secrets/creds.json ] || [ -e /var/lib/mf/secrets/stage-d.json ]; then
      echo "[net] refusing to open the route: a run's private files are present" >&2; exit 1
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
    nft list table inet mfguard >/dev/null 2>&1 && echo closed || echo open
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
      if timeout 6 "${cmd[@]}" >/dev/null 2>&1; then echo "probe $label as $user: reached"; ok=0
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
    if ! nft list table inet mfguard >/dev/null 2>&1; then echo "rule set: absent"; ok=0
    elif [ "$(guard_hash)" != "$(cat "$SUM" 2>/dev/null)" ]; then echo "rule set: changed since close"; ok=0
    else echo "rule set: as written by close"; fi
    [ "$ok" = 1 ]
    ;;
  counters)
    for c in app_out app_dns postgres_out other_out; do
      echo "$c $(nft list counter inet mfguard "$c" 2>/dev/null | awk '/packets/ {for (i=1;i<=NF;i++) if ($i=="packets") print $(i+1)}')"
    done
    ;;
  *) echo "usage: net.sh close [RECORD_DIR]|open|check|counters|state" >&2; exit 2 ;;
esac
