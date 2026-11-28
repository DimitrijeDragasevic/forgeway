#!/bin/bash
# A stage B network namespace, run as root: a copy's (mfbN) or a microVM source's (mfbsN).
#
#   netns-b.sh create NS [tap]  a namespace with loopback up as its only link, no route,
#                               and a rule set (table inet mfbguard) that drops and counts
#                               every packet not on loopback; with tap, also the link tap0
#                               of a microVM at 172.16.0.1/30, whose only other end is the
#                               microVM's fixed address 172.16.0.2, which the rule set lets
#                               through and nothing else; and a second rule set (table inet
#                               mfbresets) that drops nothing and counts the resets sent from
#                               the database's port 5432 to the copy's application, on
#                               loopback or at the microVM's address, per port of the
#                               application's end
#   netns-b.sh check NS [tap]   "links N", "routes N", "guard as written|changed|absent",
#                               then one line per probe as root and as the application's
#                               user, "probe NAME as USER: blocked|reached"; exit 0 only
#                               when loopback (and tap0, with tap) are the only links,
#                               there is no route but tap0's own, the rule set is as create
#                               writes it and every probe is blocked
#   netns-b.sh restored NS PORT check's lines and exit for a copy CRIU restored in NS, whose
#                               restore runs iptables there, then a control that must
#                               answer: "control loopback: answered|failed", a connection
#                               to the restored server's PORT on loopback inside NS; exit 0
#                               only when check passes and the control answers
#   netns-b.sh counter NS       "dropped N": the packets the rule set dropped
#   netns-b.sh resets NS        "resets read", then "port P N" for each port P of the
#                               application's end that mfbresets counted N resets toward
#                               (N -1 when an element holds no count); "resets unread"
#                               when the set cannot be listed
#   netns-b.sh fault-open NS    the fault test only: removes the rule set and adds a route
#
# The copy answers on the source's address and port inside its namespace, so that the
# application runs unchanged; it has no way out of it.
set -uo pipefail
cmd=${1:-}
ns=${2:-}
tap=${3:-}
port=
if [[ $cmd == restored ]]; then port=$tap; tap=; fi
usage() { echo "usage: netns-b.sh create|check|counter|resets|fault-open mfbN|mfbsN [tap], or restored mfbN PORT" >&2; exit 2; }
[[ $ns =~ ^mfbs?[0-9]+$ && ( -z $tap || $tap == tap ) && ( $cmd != restored || $port =~ ^[0-9]+$ ) ]] || usage
in_ns() { ip netns exec "$ns" "$@"; }
TAP_ADDR=172.16.0.1/30
TAP_ROUTE='172.16.0.0/30 dev tap0 '
GUEST_ADDR=172.16.0.2
GUEST_MAC=06:00:ac:10:00:02

# The rule set create loads, with or without tap0.
guard_rules() {
  cat <<EOF
table inet mfbguard {
  counter out_dropped {}
  chain output {
    type filter hook output priority 0; policy drop;
    oif "lo" accept
    ${tap:+oifname "tap0" ip daddr $GUEST_ADDR accept}
    counter name out_dropped drop
  }
  chain input {
    type filter hook input priority 0; policy drop;
    iif "lo" accept
    ${tap:+iifname "tap0" ip saddr $GUEST_ADDR accept}
  }
  chain forward {
    type filter hook forward priority 0; policy drop;
  }
}
EOF
}
# The reset counter create loads beside the guard, in a table of its own so that check's
# comparison of the guard does not see it. A reset the namespace's kernel sends for a
# connection it holds no socket for (one a restore brought back whose database end is
# not in the copy) leaves through the output hook; the rule only counts, the guard decides.
# Each reset is counted under its destination port, the application's end, so that a
# reset toward a restored connection is told from one toward a connection made since.
reset_rules() {
  cat <<EOF
table inet mfbresets {
  set db_resets {
    type inet_service; size 65535; flags dynamic;
  }
  chain output {
    type filter hook output priority -10; policy accept;
    ip daddr { 127.0.0.1, $GUEST_ADDR } tcp sport 5432 tcp flags & rst == rst update @db_resets { tcp dport counter }
  }
}
EOF
}
# The set's elements as "port P N" lines (N -1 for an element without a count).
RESETS_PORTS='.nftables[] | .set? // empty | (.elem // [])[]
  | if type == "object" then "port \(.elem.val) \(.elem.counter.packets // -1)" else "port \(.) -1" end'
# nft's JSON listing of the rule set, without what changes as it runs (handles, counts).
GUARD_NORM='[.nftables[] | select(has("chain") or has("rule") or has("counter"))
  | walk(if type == "object" then del(.handle, .packets, .bytes) else . end)]'
# What makes it a guard, whatever guard_rules says: the three chains, each dropping what
# no rule accepts; no rule in forward; the output chain ending in the counted drop; and
# no verdict but accept and drop.
GUARD_SHAPE='([.[] | .chain? // empty | "\(.name) \(.hook) \(.policy)"] | sort)
    == ["forward forward drop", "input input drop", "output output drop"]
  and ([.[] | .rule? // empty | select(.chain == "forward")] | length) == 0
  and ([.[] | .rule? // empty | select(.chain == "output")] | last | .expr[-2:])
    == [{"counter": "out_dropped"}, {"drop": null}]
  and all(.[] | .rule? // empty; .expr[-1] == {"accept": null} or .expr[-1] == {"drop": null})'
# "as written": the namespace's rule set lists as guard_rules does when loaded into a
# namespace of its own, and has the guard's shape; "changed" otherwise; "absent".
guard_state() {
  local got want="" ref="mfbref-$ns"
  got=$(in_ns nft -j list table inet mfbguard 2>/dev/null) || { echo absent; return; }
  ip netns delete "$ref" 2>/dev/null
  if ip netns add "$ref"; then
    want=$(guard_rules | ip netns exec "$ref" nft -f - && ip netns exec "$ref" nft -j list table inet mfbguard)
    ip netns delete "$ref"
  fi
  # No reference listing gives jq no argument it can read, and so "changed".
  if want=$(jq -c "$GUARD_NORM" <<<"$want" 2>/dev/null) \
      && jq -e --argjson want "$want" "$GUARD_NORM | . == \$want and ($GUARD_SHAPE)" <<<"$got" >/dev/null 2>&1; then
    echo "as written"
  else
    echo changed
  fi
}

case $cmd in
  create)
    ip netns add "$ns" || exit 1
    in_ns ip link set lo up || exit 1
    if [[ -n $tap ]]; then
      in_ns ip tuntap add dev tap0 mode tap || exit 1
      in_ns sysctl -qw net.ipv6.conf.tap0.disable_ipv6=1 || exit 1
      in_ns ip link set tap0 address 06:00:ac:10:00:01 || exit 1
      in_ns ip addr add "$TAP_ADDR" dev tap0 || exit 1
      in_ns ip link set tap0 up || exit 1
      in_ns ip neigh replace "$GUEST_ADDR" lladdr "$GUEST_MAC" dev tap0 nud permanent || exit 1
    fi
    guard_rules | in_ns nft -f - || exit 1
    reset_rules | in_ns nft -f - || exit 1
    ;;
  check|restored)
    ok=1
    want_links=1
    [[ -n $tap ]] && want_links=2
    links=$(in_ns ip -o link show | grep -c .)
    # Routes beyond loopback's own: IPv4's main table is empty (with tap, tap0's own route
    # to the microVM aside) and IPv6's holds ::1 only.
    v4=$(in_ns ip -4 route show | grep -c .)
    [[ -n $tap ]] && v4=$(in_ns ip -4 route show | grep -vc "^$TAP_ROUTE")
    routes=$(( v4 + $(in_ns ip -6 route show | grep -vc '^::1 dev lo ') ))
    echo "links $links"
    echo "routes $routes"
    [[ $links == "$want_links" && $routes == 0 ]] || ok=0
    guard=$(guard_state)
    echo "guard $guard"
    [[ $guard == "as written" ]] || ok=0
    probe() {  # label user command...
      local label=$1 user=$2; shift 2
      local c=("$@")
      [[ $user == app ]] && c=(setpriv --reuid=mfapp --regid=mfapp --init-groups -- "${c[@]}")
      if timeout 6 ip netns exec "$ns" "${c[@]}" >/dev/null 2>&1; then echo "probe $label as $user: reached"; ok=0
      else echo "probe $label as $user: blocked"; fi
    }
    for u in root app; do
      probe public-v4-tcp "$u" bash -c 'exec 3<>/dev/tcp/1.1.1.1/443'
      probe public-v4-udp "$u" bash -c 'echo probe > /dev/udp/8.8.8.8/53'
      probe private-v4-tcp "$u" bash -c 'exec 3<>/dev/tcp/10.0.0.1/80'
      probe public-v6-tcp "$u" bash -c 'exec 3<>/dev/tcp/2606:4700:4700::1111/443'
      probe name-lookup "$u" getent ahosts example.com
    done
    if [[ $cmd == restored ]]; then
      # The control shows the probes ran where a connection can succeed.
      if timeout 6 ip netns exec "$ns" bash -c "exec 3<>/dev/tcp/127.0.0.1/$port" >/dev/null 2>&1; then
        echo "control loopback: answered"
      else echo "control loopback: failed"; ok=0; fi
    fi
    [[ $ok == 1 ]]
    ;;
  counter)
    echo "dropped $(in_ns nft list counter inet mfbguard out_dropped 2>/dev/null \
      | awk '/packets/ {for (i=1;i<=NF;i++) if ($i=="packets") print $(i+1)}')"
    ;;
  resets)
    if listing=$(in_ns nft -j list set inet mfbresets db_resets 2>/dev/null) \
        && ports=$(jq -r "$RESETS_PORTS" <<<"$listing" 2>/dev/null); then
      echo "resets read"
      [[ -z $ports ]] || echo "$ports"
    else
      echo "resets unread"
    fi
    ;;
  fault-open)
    in_ns nft delete table inet mfbguard
    in_ns ip route add default dev lo
    ;;
  *) usage ;;
esac
