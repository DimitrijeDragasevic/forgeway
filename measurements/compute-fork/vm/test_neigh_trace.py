"""Tests for neigh_trace.py: python3 -I test_neigh_trace.py (run from vm/).

Every trace line is a real one recorded in the VM: a Firecracker restore whose
first solicitation the tap dropped, whose unresolved entry Firecracker's
attach to the tap flushed, and whose next solicitation, sent after the queue
was activated, was answered; and, from a tap with no reader, the
retransmission timer. Only the timestamps of some lines are moved to build
the other scenarios."""
import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import neigh_trace  # noqa: E402

T0 = 874_890_000_000  # the restore command's start, monotonic clock
NEIGH = ("family 2 dev tap0 lladdr 000000000000 flags 00 nud_state {st} type 01 dead {dead} refcnt 2 "
         "primary_key4 172.16.0.2 primary_key6 ::ffff:172.16.0.2 confirmed 4295482187 updated 4295542187 "
         "used 4295542187 err {err}")
HEADER = ["# tracer: nop", "#", "#           TASK-PID     CPU#  |||||  TIMESTAMP  FUNCTION"]


def at(ts, line):
    return line.replace("@", ts)


CREATE = ("          mftool-27422   [000] .ls1.   @: neigh_create: family 2 dev tap0 entries 128 "
          "primary_key4 172.16.0.2 primary_key6 ::6d66:6832:3700:0:2 created 1 gc_exempt 0")
QUEUE = "          mftool-27422   [000] bls1.   @: net_dev_queue: dev=tap0 skbaddr=0000000025151152 len=42 net_cookie=3879"
DROP = ("          mftool-27422   [000] bls1.   @: kfree_skb: skbaddr=0000000025151152 rx_sk=0000000000000000 "
        "protocol=2054 location=__dev_xmit_skb+0x4c8/0x858 reason: QDISC_DROP")
SEND = "          mftool-27422   [000] .ls1.   @: neigh_event_send_done: " + NEIGH.format(st="incomplete", dead=0, err=1)
FLUSH = ("     firecracker-27434   [002] b..1.   @: neigh_cleanup_and_release: "
         + NEIGH.format(st="incomplete", dead=1, err=0))
ACTIVATE = '   kworker/u16:0-27128   [002] d....   @: dev_activate: (dev_activate+0x0/0x1b8) dev="tap0"'
TIMER = ("          <idle>-0       [003] .Ns1.   @: neigh_timer_handler: "
         + NEIGH.format(st="incomplete", dead=0, err=0))
REPLY = ("     firecracker-27434   [000] b....   @: neigh_update: family 2 dev tap0 lladdr 000000000000 flags 00 "
         "nud_state incomplete type 01 dead 0 refcnt 3 primary_key4 172.16.0.2 primary_key6 ::ffff:172.16.0.2 "
         "confirmed 4295482194 updated 4295542194 used 4295542221 new_lladdr 0600ac100002 new_state reachable "
         "update_flags 00 pid 0")
OTHER_AGES = ("       fc_vcpu 0-27332   [001] ..s1.   @: neigh_update: family 2 dev tap0 lladdr 0600ac100002 flags 00 "
              "nud_state reachable type 01 dead 0 refcnt 3 primary_key4 172.16.0.2 primary_key6 ::ffff:172.16.0.2 "
              "confirmed 4295506147 updated 4295501502 used 4295501502 new_lladdr 0600ac100002 new_state stale "
              "update_flags 00 pid 0")
OTHER_GC = ("       kworker/0:1-90   [000] .....   @: neigh_cleanup_and_release: family 2 dev tap0 lladdr 0600ac100002 "
            "flags 00 nud_state stale type 01 dead 1 refcnt 1 primary_key4 172.16.0.2 primary_key6 ::ffff:172.16.0.2 "
            "confirmed 4295506147 updated 4295501502 used 4295501502 err 0")
IPV6 = ("       fc_vcpu 0-27332   [001] .ls1.   @: neigh_create: family 10 dev tap0 entries 141 primary_key4 0.0.0.0 "
        "primary_key6 ff02::2 created 1 gc_exempt 0")


def fast():
    """The recorded restore: next solicitation 0.3 ms after the queue was activated."""
    return [at("874.890612", CREATE), at("874.890619", QUEUE), at("874.890624", DROP), at("874.890627", SEND),
            at("874.896986", FLUSH), at("874.897218", ACTIVATE), at("874.897517", CREATE),
            at("874.897523", QUEUE), at("874.925282", REPLY)]


def slow():
    """The same restore with the next solicitation sent between the flush and the activation."""
    return [at("874.890612", CREATE), at("874.890619", QUEUE), at("874.890624", DROP), at("874.890627", SEND),
            at("874.896986", FLUSH), at("874.896990", CREATE), at("874.896993", QUEUE), at("874.896996", DROP),
            at("874.897218", ACTIVATE), at("875.917000", TIMER), at("875.917010", QUEUE),
            at("875.928000", REPLY)]


def racing():
    """Seen in a hunt: the next solicitation queued 3 µs after the dev_activate kprobe fired, still dropped, because
    the kprobe marks the function's entry and the queueing discipline is swapped in later."""
    return [at("874.890612", CREATE), at("874.890619", QUEUE), at("874.890624", DROP), at("874.890627", SEND),
            at("874.896986", FLUSH), at("874.897218", ACTIVATE), at("874.897219", CREATE),
            at("874.897221", QUEUE), at("874.897222", DROP), at("875.927000", TIMER), at("875.927010", QUEUE),
            at("875.938000", REPLY)]


class Summarise(unittest.TestCase):
    def test_fast_copy_next_solicitation_after_the_queue_is_activated(self):
        s = neigh_trace.summarise(HEADER + fast(), T0, 874_896_500_000)
        self.assertEqual(s["created_ms"], [0.612, 7.517])
        self.assertTrue(s["first_arp_queued_was_dropped"])
        self.assertEqual(s["arp_dropped"][0]["location"], "__dev_xmit_skb+0x4c8/0x858")
        self.assertEqual(s["arp_dropped"][0]["reason"], "QDISC_DROP")
        self.assertEqual(s["after_flush"], {"flushed_ms": 6.986, "flushed_by": "firecracker",
                                            "qdisc_activated_ms": 7.218, "next_arp_queued_ms": 7.523,
                                            "next_arp_dropped": False, "next_arp_before_activation": False})
        self.assertEqual(s["timer_while_incomplete_ms"], [])
        self.assertEqual(s["resolved"]["ms"], 35.282)
        self.assertEqual(s["resolved_by"], "ARP reply")
        self.assertEqual(s["load_returned_ms"], 6.5)

    def test_slow_copy_next_solicitation_before_the_queue_is_activated(self):
        s = neigh_trace.summarise(slow(), T0)
        a = s["after_flush"]
        self.assertTrue(a["next_arp_before_activation"])
        self.assertTrue(a["next_arp_dropped"])
        self.assertEqual(s["timer_while_incomplete_ms"], [1027.0])
        self.assertEqual(s["resolved"]["ms"], 1038.0)

    def test_a_solicitation_dropped_just_after_the_activation_kprobe_is_still_address_resolution(self):
        # Flagging by "queued before the kprobe" called this copy neither.
        s = neigh_trace.summarise(racing(), T0)
        self.assertFalse(s["after_flush"]["next_arp_before_activation"])
        self.assertTrue(s["after_flush"]["next_arp_dropped"])
        traced = {"traced": True}
        self.assertTrue(neigh_trace.arp_delayed(traced | {"neigh_trace": s}))
        self.assertTrue(neigh_trace.arp_delayed(traced | {"neigh_trace": neigh_trace.summarise(slow(), T0)}))
        self.assertFalse(neigh_trace.arp_delayed(traced | {"neigh_trace": neigh_trace.summarise(fast(), T0)}))

    def test_other_copies_entries_are_neither_the_flush_nor_the_resolution(self):
        # Other copies' entries for the same address, on their own tap0, age
        # from reachable to stale and can be garbage-collected meanwhile.
        lines = fast()
        lines[4:4] = [at("874.893000", OTHER_AGES), at("874.894000", OTHER_GC), at("874.894500", IPV6)]
        s = neigh_trace.summarise(lines, T0)
        self.assertEqual(s["after_flush"]["flushed_ms"], 6.986)
        self.assertEqual(s["resolved"]["ms"], 35.282)
        self.assertEqual(len(s["updates"]), 2)

    def test_entry_learned_from_a_guest_frame_counts_as_stale_resolution(self):
        stale = REPLY.replace("new_state reachable", "new_state stale")
        s = neigh_trace.summarise(fast()[:-1] + [at("874.905000", stale)], T0)
        self.assertEqual(s["resolved_by"], "frame from the guest")

    def test_no_flush_when_the_probe_starts_after_the_restore(self):
        s = neigh_trace.summarise([at("874.897218", ACTIVATE), at("874.990000", CREATE),
                                   at("874.990010", QUEUE), at("874.991000", REPLY)], T0)
        self.assertIsNone(s["after_flush"])
        self.assertFalse(s["first_arp_queued_was_dropped"])
        self.assertEqual(s["qdisc_activated_ms"], [7.218])


class Report(unittest.TestCase):
    def row(self, copy, first_ms, trace, traced=True, **extra):
        return {"kind": "copy", "method": "microvm", "build": "go", "variant": "warm", "probe_mode": "during",
                "series": 1, "run": 1, "copy": copy, "traced": traced, "neigh_trace": trace,
                "probe": {"first_response_from_cmd_start_ms": first_ms, "answered_attempt": 51,
                          "answered_sent_ms": 100.0}} | extra

    def test_prediction_is_the_mean_window_over_the_mean_request_interval(self):
        # Both traces: flush at 6.986 ms, activation at 7.218 ms, so a 0.232 ms
        # window; 51st request sent at 100 ms, so 2 ms between requests.
        rows = [self.row(1, 1040.0, neigh_trace.summarise(slow(), T0)),
                self.row(3, 230.0, neigh_trace.summarise(fast(), T0)),
                self.row(2, 240.0, None, traced=False)]
        p = neigh_trace.report(rows)[1]["prediction"]["go"]
        self.assertAlmostEqual(p["predicted"], 0.116)
        self.assertEqual((p["slow"], p["copies"]), (1, 3))
        self.assertEqual((p["before_activation"], p["next_arp_dropped"], p["traced_with_flush"]), (1, 1, 2))

    def test_diagnostics_set_a_slow_copy_beside_the_others_and_serialise(self):
        net = {"rx_packets_count": 40, "no_rx_avail_buffer": 0, "rx_tap_event_count": 41, "rx_queue_event_count": 1,
               "tap_read_fails": 0, "tx_packets_count": 38}
        stuck = net | {"rx_packets_count": 2, "no_rx_avail_buffer": 3800}
        threads = [{"thread": "firecracker", "state": "S", "on_cpu_ms": 12.5, "runqueue_wait_ms": 0.4, "timeslices": 30},
                   {"thread": "fc_vcpu 0", "state": "S", "on_cpu_ms": 80.0, "runqueue_wait_ms": 1.0, "timeslices": 90}]
        drops = lambda n: {"tap0_tx_dropped": n}
        rows = [self.row(1, 10866.0, neigh_trace.summarise(fast(), T0), firecracker_net_metrics=stuck,
                         firecracker_threads_at_first_answer=threads, net_drops=drops(3813),
                         firecracker_faults_at_first_answer={"minor": 900, "major": 7},
                         pressure_stall_ms={"cpu_some": 950.0, "io_some": 0.0, "memory_some": 0.0}),
                self.row(3, 230.0, neigh_trace.summarise(fast(), T0), firecracker_net_metrics=net,
                         firecracker_threads_at_first_answer=threads, net_drops=drops(1))]
        md, summ = neigh_trace.report(rows)
        d = summ["diagnostics"]
        self.assertEqual(d["go/during/slow"]["no_rx_avail_buffer"], [3800])
        self.assertEqual(d["go/during/not slow"]["tap0_tx_dropped"], [1])
        self.assertEqual(d["go/during/slow"]["fc_vcpu 0.on_cpu_ms"], [80.0])
        self.assertEqual(d["go/during/slow"]["firecracker_faults_at_first_answer.major"], [7])
        self.assertEqual(d["go/during/slow"]["pressure_stall_ms.cpu_some"], [950.0])
        self.assertEqual(d["go/during/not slow"]["pressure_stall_ms.cpu_some"], [])
        json.dumps(summ)
        header = next(line for line in md if line.startswith("| Build | Probe | Copy | First answer"))
        rule = md[md.index(header) + 1]
        self.assertEqual(header.count("|"), rule.count("|"))
        self.assertIn("| go | during | 1/1 | 10,866 ms | 2 | 3,800 |", md[md.index(header) + 3])
        self.assertTrue(md[md.index(header) + 3].endswith("| 7 | 900 | 950.0 | 0.0 | 0.0 |"))

    @staticmethod
    def waits(vcpu, vmm=0.5):
        return {"firecracker_threads_at_first_answer": [
            {"thread": "fc_vcpu 0", "on_cpu_ms": 50.0, "runqueue_wait_ms": vcpu},
            {"thread": "firecracker", "on_cpu_ms": 10.0, "runqueue_wait_ms": vmm}]}

    def test_slow_copies_carry_two_flags_against_the_runs_longest_vcpu_wait_under_1_s(self):
        rows = [# under 1 s: the reference is the longest of their vCPU waits, 214 ms
                self.row(9, 230.0, neigh_trace.summarise(fast(), T0), **self.waits(1.0)),
                self.row(11, 600.0, neigh_trace.summarise(fast(), T0), **self.waits(214.0)),
                # address resolution, vCPU barely waited
                self.row(1, 1040.0, neigh_trace.summarise(slow(), T0), **self.waits(0.3)),
                # entry valid early, the vCPU waited 16 s: vCPU kept waiting; 6.7 s not accounted for by either wait
                self.row(3, 22870.0, neigh_trace.summarise(fast(), T0), **self.waits(16137.0, 2842.0),
                         firecracker_net_metrics={"no_rx_avail_buffer": 628}, net_drops={"tap0_tx_dropped": 6598}),
                # both flags
                self.row(5, 1500.0, neigh_trace.summarise(slow(), T0), **self.waits(500.0)),
                # a wait equal to the reference is not longer than it: neither
                self.row(7, 1200.0, neigh_trace.summarise(fast(), T0), **self.waits(214.0)),
                # traced, no thread times: not neither, counted apart
                self.row(8, 1300.0, neigh_trace.summarise(fast(), T0)),
                self.row(2, 1100.0, None, traced=False)]
        md, summ = neigh_trace.report(rows)
        cls = summ["classification"]
        self.assertEqual((cls["vcpu_wait_reference_ms"], cls["reference_copies"]), (214.0, 2))
        c = cls["groups"]["go/during"]
        self.assertEqual((c["copies"], c["slow"], c["slow_traced"]), (8, 6, 5))
        self.assertEqual((c["address_resolution"], c["vcpu_waiting"], c["both"], c["neither"],
                          c["no_vcpu_wait_reading"]), (2, 2, 1, 1, 1))
        by_copy = {x["copy"]: x for x in c["slow_traced_copies"]}
        self.assertEqual({k: (x["address_resolution"], x["vcpu_waiting"]) for k, x in by_copy.items()},
                         {1: (True, False), 3: (False, True), 5: (True, True), 7: (False, False), 8: (False, None)})
        self.assertEqual(by_copy[3]["not_accounted_for_by_either_wait_ms"], 22870.0 - 16137.0)
        self.assertEqual((by_copy[3]["no_rx_avail_buffer"], by_copy[3]["tap0_tx_dropped"]), (628, 6598))
        self.assertIsNone(by_copy[8]["not_accounted_for_by_either_wait_ms"])
        self.assertIn("| go | during | 8 | 6 | 5 | 2 | 2 | 1 | 1 | 1 | 1 |", md)
        self.assertTrue(any("214.0 ms over 2 copies" in line for line in md))
        row3 = next(line for line in md if line.startswith("| go | during | 1 | 3 | vCPU kept waiting |"))
        self.assertIn("| 6,733.0 |", row3)
        json.dumps(summ)

    def test_without_a_traced_copy_under_1_s_no_copy_is_flagged_as_kept_waiting(self):
        rows = [self.row(3, 22870.0, neigh_trace.summarise(fast(), T0), **self.waits(16137.0))]
        md, summ = neigh_trace.report(rows)
        c = summ["classification"]
        self.assertIsNone(c["vcpu_wait_reference_ms"])
        self.assertEqual((c["groups"]["go/during"]["vcpu_waiting"], c["groups"]["go/during"]["neither"],
                          c["groups"]["go/during"]["no_vcpu_wait_reading"]), (0, 0, 1))
        self.assertTrue(any("no such copy, so the flag cannot be set" in line for line in md))

    def test_a_slow_copys_console_stall_lines_and_wedging_are_shown_beside_it(self):
        lockup = "[  123.456789] watchdog: BUG: soft lockup - CPU#0 stuck for 26s! [ksoftirqd/0:12]"
        rows = [self.row(9, 230.0, neigh_trace.summarise(fast(), T0), **self.waits(1.0)),
                self.row(45, 114740.0, neigh_trace.summarise(fast(), T0), **self.waits(79445.0, 5169.0), wedged=True),
                self.row(46, 1674.0, neigh_trace.summarise(fast(), T0), **self.waits(0.5)),
                {"kind": "console", "method": "microvm", "build": "go", "copy_kind": "copy", "variant": "warm",
                 "run": 1, "copy": 45, "probe_mode": "during", "file": "go-copy-warm-series1-copy45-during.log",
                 "stall_lines": [lockup]},
                {"kind": "console", "method": "microvm", "build": "go", "copy_kind": "copy", "variant": "warm",
                 "run": 1, "copy": 46, "probe_mode": "during", "file": "go-copy-warm-series1-copy46-during.log",
                 "stall_lines": []},
                # the same copy number in another series is another copy
                {"kind": "console", "method": "microvm", "build": "go", "copy_kind": "copy", "variant": "warm",
                 "run": 2, "copy": 46, "probe_mode": "during", "file": "go-copy-warm-series2-copy46-during.log",
                 "stall_lines": ["[  9.0] rcu: INFO: rcu_sched self-detected stall on CPU"]}]
        md, summ = neigh_trace.report(rows)
        by_copy = {x["copy"]: x for x in summ["classification"]["groups"]["go/during"]["slow_traced_copies"]}
        self.assertEqual(by_copy[45]["guest_stall_lines"], [lockup])
        self.assertTrue(by_copy[45]["wedged"])
        row45 = next(line for line in md if line.startswith("| go | during | 1 | 45 |"))
        self.assertTrue(row45.endswith("| yes | soft lockup - CPU#0 stuck for 26s! [ksoftirqd/0:12] |"))
        row46 = next(line for line in md if line.startswith("| go | during | 1 | 46 |"))
        self.assertTrue(row46.endswith("| no | none |"))

    def test_a_slow_pinned_copy_is_never_address_resolution(self):
        # A pinned copy has no flush to race: its trace has no after_flush.
        t = neigh_trace.summarise([at("874.897218", ACTIVATE)], T0)
        rows = [self.row(1, 1300.0, t, probe_mode="pinned", **self.waits(2.0)),
                self.row(2, 300.0, t, probe_mode="pinned", **self.waits(5.0))]
        c = neigh_trace.report(rows)[1]["classification"]["groups"]["go/pinned"]
        self.assertEqual((c["address_resolution"], c["neither"]), (0, 1))
        self.assertEqual(c["slow_traced_copies"][0]["entry_valid_ms"], 0.0)

    def test_what_had_the_cpus_is_tabled_per_slow_copy_and_steal_at_zero_is_called_invisible(self):
        def use(this_vcpu, others):
            return {"interval_ms": 2000.0, "cpus": 4,
                    "machine_ms": {"user": 3000.0, "nice": 0.0, "system": 2000.0, "idle": 2900.0, "iowait": 0.0,
                                   "irq": 0.0, "softirq": 100.0, "steal": 0.0},
                    "machine_busy_ms": 5100.0, "this_copy_ms": {"copy": 45, "ms": this_vcpu + 3, "vcpu": this_vcpu,
                                                                "vmm": 3.0},
                    "other_copies": len(others), "other_copies_ms": sum(o["ms"] for o in others),
                    "other_copies_busy": sum(o["ms"] >= 1 for o in others), "other_copies_top": others,
                    "other_processes_top_ms": {"kworker": 40.0, "python3": 12.5}, "other_processes_ms": 52.5,
                    "not_in_a_process_alive_at_the_end_ms": 20.0}
        busy = [{"copy": 40, "ms": 1900.0, "vcpu": 1850.0, "vmm": 50.0}, {"copy": 44, "ms": 0.4, "vcpu": 0.3}]
        rows = [{"kind": "config", "kvm_halt_poll_ns": 200000},
                self.row(9, 230.0, neigh_trace.summarise(fast(), T0), cpu_use=use(40.0, busy[1:])),
                self.row(45, 3000.0, neigh_trace.summarise(fast(), T0), cpu_use=use(30.0, busy),
                         probe={"first_response_from_cmd_start_ms": 3000.0, "answered_attempt": 51,
                                "answered_sent_ms": 100.0, "probe_cpu_ms": 80.0, "command_cpu_ms": 15.0})]
        md = neigh_trace.report(rows)[0]
        self.assertIn("Steal read 0 in every reading, so the sharing of the host's CPUs with other machines cannot be "
                      "seen from inside this machine.\n", md)
        self.assertTrue(any("halt_poll_ns in this machine: 200000" in line for line in md))
        header = next(line for line in md if line.startswith("| Build | Probe | Copy | First answer | Interval"))
        rule = md[md.index(header) + 1]
        self.assertEqual(header.count("|"), rule.count("|"))
        slow_row = md[md.index(header) + 3]
        self.assertEqual(slow_row.count("|"), header.count("|"))
        self.assertTrue(slow_row.startswith("| go | during | 1/45 | 3,000 ms | 2,000.0 | 5,100.0 | 2,900.0 | 0.0 | "
                                            "30.0 | 3.0 | 1,900.4 | 1 | 80.0 | 15.0 | 52.5 | 20.0 |"))
        self.assertTrue(slow_row.endswith("| 40: 1,900 (1,850 vCPU), 44: 0 (0 vCPU) | kworker 40, python3 12 |"))

    def test_slow_and_fast_copies_are_reported_apart_with_the_untraced_ones_for_overhead(self):
        rows = [self.row(1, 1040.0, neigh_trace.summarise(slow(), T0)),
                self.row(3, 230.0, neigh_trace.summarise(fast(), T0)),
                self.row(2, 240.0, None, traced=False)]
        md, summ = neigh_trace.report(rows)
        self.assertEqual(summ["groups"]["go/during/slow"]["next_arp_before_activation"], [True])
        self.assertEqual(summ["groups"]["go/during/not slow"]["next_arp_before_activation"], [False])
        self.assertEqual(summ["groups"]["go/during/slow"]["timer_fired"], [1])
        self.assertEqual(summ["overhead"]["go/during"], {"traced": [230.0], "not_traced": [240.0]})
        self.assertEqual(len(summ["slow_copies"]), 1)
        self.assertTrue(any("__dev_xmit_skb (QDISC_DROP)" in line for line in md))
        header = next(line for line in md if line.startswith("| Build | Probe | Copies"))
        rule = md[md.index(header) + 1]
        self.assertEqual(header.count("|"), rule.count("|"))


if __name__ == "__main__":
    unittest.main()
