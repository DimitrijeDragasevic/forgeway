"""Summarises one Firecracker copy's packet capture (tcpdump -i any in the
copy's network namespace) against that copy's sample.

Usage: python3 pcap_summary.py CAPTURE.pcap IP_LINK_JSON < SAMPLE_JSON_LINE

CAPTURE.pcap is libpcap with link type LINUX_SLL2 (what `tcpdump -i any`
writes); IP_LINK_JSON is `ip -j link` of the namespace, to name interfaces.
Prints one JSON object. Times are in ms from the moment the restore command
was started (the probe's t0), placed by the wall clock: packet timestamps are
wall clock, so they are only used when the probe saw no change of the wall
clock against the monotonic clock (clock_ok).

Interfaces: veth0 carries the client's packets (to 10.210.k.2:8080, before
DNAT), tap0 carries them to the guest (172.16.0.2:8080) and the guest's
packets back.
"""
import json
import struct
import sys

LINKTYPE_LINUX_SLL2 = 276
PACKET_OUTGOING = 4
GUEST = "172.16.0.2"


def packets(raw):
    """Yields (ts_ns, ifindex, pkttype, ethertype, payload) from a pcap file."""
    magic = raw[:4]
    if magic in (b"\xd4\xc3\xb2\xa1", b"\x4d\x3c\xb2\xa1"):
        end = "<"
    elif magic in (b"\xa1\xb2\xc3\xd4", b"\xa1\xb2\x3c\x4d"):
        end = ">"
    else:
        raise ValueError("not a pcap file")
    nano = magic in (b"\x4d\x3c\xb2\xa1", b"\xa1\xb2\x3c\x4d")
    linktype = struct.unpack(end + "I", raw[20:24])[0]
    if linktype != LINKTYPE_LINUX_SLL2:
        raise ValueError(f"link type {linktype}, expected LINUX_SLL2 ({LINKTYPE_LINUX_SLL2})")
    off = 24
    while off + 16 <= len(raw):
        sec, frac, incl, _orig = struct.unpack(end + "IIII", raw[off:off + 16])
        data = raw[off + 16:off + 16 + incl]
        off += 16 + incl
        if len(data) < 20:
            continue
        ethertype, _res, ifindex, _hatype, pkttype = struct.unpack(">HHIHB", data[:11])
        ts = sec * 1_000_000_000 + (frac if nano else frac * 1000)
        yield ts, ifindex, pkttype, ethertype, data[20:]


def ip_addr(b):
    return ".".join(str(x) for x in b)


def parse(ethertype, p):
    """Returns a dict describing an ARP or TCP/IPv4 packet, or None."""
    if ethertype == 0x0806 and len(p) >= 28:
        op = struct.unpack(">H", p[6:8])[0]
        return {"arp": "request" if op == 1 else "reply" if op == 2 else str(op),
                "sender": ip_addr(p[14:18]), "target": ip_addr(p[24:28])}
    if ethertype == 0x0800 and len(p) >= 20 and p[9] == 6:
        ihl = (p[0] & 0x0F) * 4
        total = struct.unpack(">H", p[2:4])[0]
        t = p[ihl:]
        if len(t) < 14:
            return None
        sport, dport = struct.unpack(">HH", t[:4])
        doff = (t[12] >> 4) * 4
        flags = t[13]
        return {"src": ip_addr(p[12:16]), "dst": ip_addr(p[16:20]), "sport": sport, "dport": dport,
                "syn": bool(flags & 0x02), "ack": bool(flags & 0x10), "rst": bool(flags & 0x04),
                "fin": bool(flags & 0x01), "payload": total - ihl - doff}
    return None


def summarize(raw, links, sample):
    names = {l["ifindex"]: l["ifname"] for l in links}
    probe = sample.get("probe") or {}
    t0_wall = probe.get("t0_wall_ns")
    t0_mono = probe.get("t0_mono_ns")
    move = probe.get("clock_offset_change_ms")
    out = {"clock_offset_change_ms": move,
           "clock_ok": move is not None and abs(move) < 1 and t0_wall is not None}
    loaded = ((sample.get("fc_restore_clocks") or {}).get("loaded") or {}).get("mono_ns")
    out["load_returned_ms"] = (loaded - t0_mono) / 1e6 if loaded and t0_mono else None
    out["first_response_ms"] = probe.get("first_response_from_cmd_start_ms")
    # Counted whatever the clock did, so that an empty capture always shows.
    out["packets"] = sum(1 for _ in packets(raw))
    if not out["clock_ok"]:
        return out

    def ms(ts):
        return round((ts - t0_wall) / 1e6, 3)

    syn_in = {}        # client port -> [times] of SYNs arriving on veth0
    syn_out = {}       # client port -> [times] of SYNs sent to the guest on tap0
    synack = {}        # client port -> [times] of SYN-ACKs from the guest on tap0
    arp_req_out, arp_rep_in, arp_req_in = [], [], []
    first_from_guest = first_to_guest = first_http = None
    http_port = None
    rst_from_guest = 0
    for ts, ifi, ptype, eth, payload in packets(raw):
        dev = names.get(ifi, str(ifi))
        q = parse(eth, payload)
        if q is None:
            continue
        outgoing = ptype == PACKET_OUTGOING
        t = ms(ts)
        if "arp" in q:
            if dev != "tap0":
                continue
            if outgoing and q["arp"] == "request" and q["target"] == GUEST:
                arp_req_out.append(t)
            elif not outgoing and q["arp"] == "reply" and q["sender"] == GUEST:
                arp_rep_in.append(t)
            elif not outgoing and q["arp"] == "request" and q["sender"] == GUEST:
                arp_req_in.append(t)
            if not outgoing and first_from_guest is None:
                first_from_guest = t
            continue
        if dev == "veth0" and not outgoing and q["syn"] and not q["ack"] and q["dport"] == 8080:
            syn_in.setdefault(q["sport"], []).append(t)
        elif dev == "tap0" and outgoing and q["dst"] == GUEST:
            if first_to_guest is None:
                first_to_guest = t
            if q["syn"] and not q["ack"]:
                syn_out.setdefault(q["sport"], []).append(t)
        elif dev == "tap0" and not outgoing and q["src"] == GUEST:
            if first_from_guest is None:
                first_from_guest = t
            if q["syn"] and q["ack"]:
                synack.setdefault(q["dport"], []).append(t)
            if q["rst"]:
                rst_from_guest += 1
            if q["payload"] > 0 and q["sport"] == 8080 and first_http is None:
                first_http, http_port = t, q["dport"]

    def first(d):
        v = [x[0] for x in d.values()]
        return min(v) if v else None

    def after_load(t):
        return round(t - out["load_returned_ms"], 3) if t is not None and out["load_returned_ms"] is not None else None

    out.update({
        "syn_in": {"connections": len(syn_in), "packets": sum(map(len, syn_in.values())),
                   "retransmitted_connections": sum(len(v) > 1 for v in syn_in.values()),
                   "first_ms": first(syn_in)},
        "syn_to_guest": {"connections": len(syn_out), "packets": sum(map(len, syn_out.values())),
                         "retransmitted_connections": sum(len(v) > 1 for v in syn_out.values()),
                         "first_ms": first(syn_out)},
        "synack_from_guest": {"connections": len(synack), "packets": sum(map(len, synack.values())),
                              "retransmitted_connections": sum(len(v) > 1 for v in synack.values()),
                              "first_ms": first(synack)},
        "arp_requests_to_guest_ms": arp_req_out[:10], "arp_requests_to_guest": len(arp_req_out),
        "arp_replies_from_guest_ms": arp_rep_in[:10],
        "arp_requests_from_guest_ms": arp_req_in[:10],
        "first_packet_to_guest_ms": first_to_guest,
        "first_packet_from_guest_ms": first_from_guest,
        "rst_from_guest": rst_from_guest,
        "first_http_data_ms": first_http,
    })
    # The connection that carried the first answer.
    if http_port is not None:
        out["answered_connection"] = {
            "syn_in_ms": syn_in.get(http_port, []), "syn_to_guest_ms": syn_out.get(http_port, []),
            "synack_ms": synack.get(http_port, [])}
    # Time after the load call returned until each first sign from the guest.
    out["after_load_returned_ms"] = {
        "first_packet_from_guest": after_load(first_from_guest),
        "first_arp_reply": after_load(arp_rep_in[0] if arp_rep_in else None),
        "first_synack": after_load(out["synack_from_guest"]["first_ms"]),
        "first_http_data": after_load(first_http)}
    return out


def main():
    raw = open(sys.argv[1], "rb").read()
    links = json.load(open(sys.argv[2]))
    sample = json.loads(sys.stdin.read())
    try:
        res = summarize(raw, links, sample)
    except ValueError as e:
        res = {"error": str(e)}
    print(json.dumps(res, separators=(",", ":")))


if __name__ == "__main__":
    main()
