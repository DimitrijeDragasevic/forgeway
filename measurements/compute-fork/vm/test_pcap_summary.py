"""Tests for pcap_summary.py on a hand-built capture (python3 test_pcap_summary.py)."""
import os
import struct
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pcap_summary  # noqa: E402

T0 = 1_800_000_000_000_000_000  # wall ns at the probe's t0
VETH, TAP = 2, 3
LINKS = [{"ifindex": 1, "ifname": "lo"}, {"ifindex": VETH, "ifname": "veth0"}, {"ifindex": TAP, "ifname": "tap0"}]
IN, OUT = 0, 4


def ip(a):
    return bytes(int(x) for x in a.split("."))


def tcp(src, dst, sport, dport, flags, payload=0):
    t = struct.pack(">HHIIBBHHH", sport, dport, 0, 0, 5 << 4, flags, 0, 0, 0) + b"x" * payload
    h = struct.pack(">BBHHHBBH", 0x45, 0, 20 + len(t), 0, 0, 64, 6, 0) + ip(src) + ip(dst)
    return 0x0800, h + t


def arp(op, sender, target):
    return 0x0806, struct.pack(">HHBBH", 1, 0x0800, 6, 4, op) + b"\0" * 6 + ip(sender) + b"\0" * 6 + ip(target)


def capture(pkts):
    raw = struct.pack("<IHHiIII", 0xA1B23C4D, 2, 4, 0, 0, 65535, 276)  # nanosecond pcap, LINUX_SLL2
    for ms, ifi, ptype, (eth, body) in pkts:
        sll = struct.pack(">HHIHBB", eth, 0, ifi, 1, ptype, 6) + b"\0" * 8
        data = sll + body
        ts = T0 + int(ms * 1e6)
        raw += struct.pack("<IIII", ts // 1_000_000_000, ts % 1_000_000_000, len(data), len(data)) + data
    return raw


SYN, SYNACK, ACK = 0x02, 0x12, 0x10
CLIENT, VIP, GW, G = "10.210.1.1", "10.210.1.2", "172.16.0.1", "172.16.0.2"
# A first SYN whose ARP request goes unanswered, then the 1 s retry of both.
LOST_FIRST_ARP = [
    (5, VETH, IN, tcp(CLIENT, VIP, 40000, 8080, SYN)),
    (5.1, TAP, OUT, arp(1, GW, G)),
    (1005, VETH, IN, tcp(CLIENT, VIP, 40000, 8080, SYN)),
    (1005.1, TAP, OUT, arp(1, GW, G)),
    (1006, TAP, IN, arp(2, G, GW)),
    (1006.1, TAP, OUT, tcp(CLIENT, G, 40000, 8080, SYN)),
    (1007, TAP, IN, tcp(G, CLIENT, 8080, 40000, SYNACK)),
    (1010, TAP, IN, tcp(G, CLIENT, 8080, 40000, ACK, payload=100)),
]
SAMPLE = {"probe": {"t0_wall_ns": T0, "t0_mono_ns": 5_000_000_000, "clock_offset_change_ms": 0.0,
                    "first_response_from_cmd_start_ms": 1011.0},
          "fc_restore_clocks": {"loaded": {"mono_ns": 5_000_000_000 + 10_000_000, "wall_ns": T0 + 10_000_000}}}


class Summary(unittest.TestCase):
    def test_lost_arp_then_retry_is_told_apart(self):
        s = pcap_summary.summarize(capture(LOST_FIRST_ARP), LINKS, SAMPLE)
        self.assertTrue(s["clock_ok"])
        self.assertEqual(s["load_returned_ms"], 10.0)
        self.assertEqual(s["arp_requests_to_guest_ms"], [5.1, 1005.1])
        self.assertEqual(s["arp_replies_from_guest_ms"], [1006.0])
        self.assertEqual(s["syn_in"], {"connections": 1, "packets": 2, "retransmitted_connections": 1, "first_ms": 5.0})
        self.assertEqual(s["syn_to_guest"]["first_ms"], 1006.1)
        self.assertEqual(s["answered_connection"]["syn_in_ms"], [5.0, 1005.0])
        self.assertEqual(s["after_load_returned_ms"], {"first_packet_from_guest": 996.0, "first_arp_reply": 996.0,
                                                        "first_synack": 997.0, "first_http_data": 1000.0})

    def test_wall_clock_step_leaves_packets_unplaced(self):
        moved = {**SAMPLE, "probe": {**SAMPLE["probe"], "clock_offset_change_ms": -130.0}}
        s = pcap_summary.summarize(capture(LOST_FIRST_ARP), LINKS, moved)
        self.assertFalse(s["clock_ok"])
        self.assertNotIn("syn_in", s)
        # The packets are still counted, so measure.sh can tell an empty capture apart.
        self.assertEqual(s["packets"], len(LOST_FIRST_ARP))

    def test_empty_capture_counts_zero_packets(self):
        s = pcap_summary.summarize(capture([]), LINKS, SAMPLE)
        self.assertEqual(s["packets"], 0)

    def test_rejects_other_link_types(self):
        raw = bytearray(capture([]))
        raw[20:24] = struct.pack("<I", 1)
        with self.assertRaises(ValueError):
            pcap_summary.summarize(bytes(raw), LINKS, SAMPLE)


if __name__ == "__main__":
    unittest.main()
