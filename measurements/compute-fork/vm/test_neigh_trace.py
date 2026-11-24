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


def other_namespace():
    """The fast restore with another copy's solicitation queued and dropped just after the flush, and a timer."""
    other_queue = QUEUE.replace("0000000025151152", "00000000aaaa0001")
    other_drop = DROP.replace("0000000025151152", "00000000aaaa0001")
    lines = fast()
    lines[5:5] = [at("874.897000", other_queue), at("874.897001", other_drop)]
    lines[-1:-1] = [at("874.910000", TIMER)]
    return lines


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
        traced = {"traced": True, "arp_retrans_ms": 1000, "missing_readings": []}
        # From the dropped solicitation to the entry becoming valid.
        self.assertEqual(neigh_trace.resolution_delay(traced | {"neigh_trace": s}), 1048.0 - 7.222)
        self.assertEqual(neigh_trace.resolution_delay(traced | {"neigh_trace": neigh_trace.summarise(slow(), T0)}),
                         1038.0 - 6.996)
        self.assertEqual(neigh_trace.resolution_delay(traced | {"neigh_trace": neigh_trace.summarise(fast(), T0)}), 0.0)

    def test_another_namespaces_drop_in_a_copys_window_leaves_its_delay_unknown_not_zero(self):
        # Every copy has a tap0 and the guest address, and the events carry no
        # namespace: another copy's solicitation, queued and dropped just after
        # this copy's flush, and its retransmission timer. This copy's own
        # solicitation is answered 28 ms after that drop, not one interval later,
        # so the drop cannot be told apart from this copy's: no reading, gap shown.
        s = neigh_trace.summarise(other_namespace(), T0)
        self.assertTrue(s["after_flush"]["next_arp_dropped"] and s["timer_while_incomplete_ms"])
        r = {"traced": True, "arp_retrans_ms": 1000, "missing_readings": [], "neigh_trace": s}
        self.assertEqual(neigh_trace.resolution(r), {"delay_ms": None, "gap_ms": 28.281,
                                                     "unread": [neigh_trace.GAP_OUTSIDE]})

    def test_no_solicitation_dropped_after_the_flush_is_a_zero_delay(self):
        r = {"traced": True, "arp_retrans_ms": 1000, "missing_readings": [],
             "neigh_trace": neigh_trace.summarise(fast(), T0)}
        self.assertEqual(neigh_trace.resolution(r), {"delay_ms": 0.0, "gap_ms": None, "unread": []})

    def test_the_interval_is_the_one_read_from_the_copys_namespace(self):
        r = {"traced": True, "missing_readings": [], "neigh_trace": neigh_trace.summarise(slow(), T0)}
        self.assertEqual(neigh_trace.resolution_delay(r | {"arp_retrans_ms": 600}), 1038.0 - 6.996)
        # 1,031 ms is two intervals of 500 ms or more: not one retransmission, so the delay is unknown.
        self.assertEqual(neigh_trace.resolution(r | {"arp_retrans_ms": 500}),
                         {"delay_ms": None, "gap_ms": 1031.004, "unread": [neigh_trace.GAP_OUTSIDE]})
        self.assertIsNone(neigh_trace.resolution_delay(r | {"arp_retrans_ms": None}))
        # A copy with a reading missing (here, lost trace events) is not flagged either way.
        self.assertIsNone(neigh_trace.resolution_delay(r | {"arp_retrans_ms": 1000,
                                                            "missing_readings": ["trace_events_lost"]}))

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
                "arp_retrans_ms": 1000 if traced else None, "missing_readings": [],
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

    def test_each_slow_copy_is_labelled_by_which_wait_taken_away_puts_it_under_1_s(self):
        F, S = neigh_trace.summarise(fast(), T0), neigh_trace.summarise(slow(), T0)
        d = 1038.0 - 6.996  # the slow trace's resolution delay
        rows = [self.row(9, 230.0, F, **self.waits(1.0)),
                self.row(11, 600.0, F, **self.waits(214.0)),
                # 1,040 less the delay is 9 ms; less the vCPU wait still 1,040
                self.row(1, 1040.0, S, **self.waits(0.3)),
                # no delay; 1,500 less the vCPU wait is 900
                self.row(4, 1500.0, F, **self.waits(600.0)),
                # either one alone is enough
                self.row(5, 1100.0, S, **self.waits(200.0)),
                # 1,469 and 1,500 alone, 469 with both taken away
                self.row(6, 2500.0, S, **self.waits(1000.0)),
                # entry valid early, the vCPU waited 16 s and 6.7 s remain
                self.row(3, 22870.0, F, **self.waits(16137.0, 2842.0),
                         firecracker_net_metrics={"no_rx_avail_buffer": 628}, net_drops={"tap0_tx_dropped": 6598}),
                # exactly 1,000 ms is slow
                self.row(7, 1000.0, F, **self.waits(0.5)),
                # traced, but no thread times: not labelled
                self.row(8, 1300.0, F),
                # a reading the label does not use is missing: labelled, and the missing reading counted
                self.row(10, 1300.0, F, missing_readings=["cpu_use"], **self.waits(0.5)),
                # traced, no answer to /state within the probe's limit
                self.row(12, None, F, no_state_answer=True, **self.waits(0.5)),
                # untraced, slow and with no answer: counted, not labelled
                self.row(2, 1100.0, None, traced=False),
                self.row(13, None, None, traced=False, no_state_answer=True)]
        md, summ = neigh_trace.report(rows)
        cls = summ["classification"]
        self.assertEqual(cls["fast_vcpu_wait_ms"], {"go": {"median": 107.5, "p99": 214.0, "largest": 214.0, "copies": 2}})
        c = cls["groups"]["go/during"]
        self.assertEqual((c["copies"], c["slow"], c["slow_traced"]), (13, 11, 9))
        by_copy = {x["copy"]: x for x in c["slow_traced_copies"]}
        self.assertEqual({k: x["label"] for k, x in by_copy.items()},
                         {1: "resolution delay", 4: "vCPU wait", 5: "either one", 6: "only both together",
                          3: "neither", 7: "vCPU wait", 8: "no reading", 10: "neither", 12: "no answer"})
        self.assertEqual(by_copy[1]["resolution_delay_ms"], d)
        self.assertEqual((by_copy[3]["remains_ms"], by_copy[3]["fast_median_ms"]), (22870.0 - 16137.0, 415.0))
        self.assertEqual((by_copy[3]["no_rx_avail_buffer"], by_copy[3]["tap0_tx_dropped"]), (628, 6598))
        self.assertIsNone(by_copy[8]["remains_ms"])
        self.assertEqual((c["no_reading_why"], c["other_readings_missing"]), ({"vCPU thread times": 1}, {"cpu_use": 1}))
        self.assertIn("| go | during | 13 | 11 | 9 | 1 | 2 | 1 | 1 | 2 | 1 | 1 | vCPU thread times: 1 | cpu use: 1 | 2 |",
                      md)
        self.assertIn("| no reading | vCPU thread times |", next(l for l in md if l.startswith("| go | during | 1 | 8 |")))
        self.assertIn("| neither | cpu use |", next(l for l in md if l.startswith("| go | during | 1 | 10 |")))
        self.assertTrue(any("go: median 107.5 ms, p99 214.0 ms, largest 214.0 ms over 2 copies" in line for line in md))
        header = next(line for line in md if line.startswith("| Build | Probe | Series | Copy | First answer | Resolution"))
        self.assertEqual(header.count("|"), md[md.index(header) + 1].count("|"))
        row3 = next(line for line in md if line.startswith("| go | during | 1 | 3 |"))
        self.assertTrue(row3.startswith("| go | during | 1 | 3 | 22,870 ms | 0.0 | 16,137.0 | 2,842.0 | 22,870.0 | "
                                        "6,733.0 | 6,733.0 | 415.0 | neither |"))
        self.assertEqual(row3.count("|"), header.count("|"))
        row12 = next(line for line in md if line.startswith("| go | during | 1 | 12 |"))
        self.assertTrue(row12.startswith("| go | during | 1 | 12 | no answer |"))
        self.assertIn("| no answer |", row12)
        self.assertIn("| /state |", row12)
        json.dumps(summ)

    def test_a_dropped_solicitation_answered_outside_the_window_is_no_reading_with_its_gap_shown(self):
        rows = [self.row(9, 230.0, neigh_trace.summarise(fast(), T0), **self.waits(1.0)),
                self.row(4, 1300.0, neigh_trace.summarise(other_namespace(), T0), **self.waits(0.5))]
        md, summ = neigh_trace.report(rows)
        c = summ["classification"]["groups"]["go/during"]
        x = c["slow_traced_copies"][0]
        self.assertEqual((x["label"], x["resolution_delay_ms"], x["resolution_gap_ms"]), ("no reading", None, 28.281))
        self.assertEqual(c["no_reading_why"], {neigh_trace.GAP_OUTSIDE: 1})
        row4 = next(l for l in md if l.startswith("| go | during | 1 | 4 |"))
        self.assertTrue(row4.startswith("| go | during | 1 | 4 | 1,300 ms | unknown: gap 28.3 ms |"))
        self.assertIn(f"| no reading | {neigh_trace.GAP_OUTSIDE} |", row4)

    def test_the_trace_cpu_and_diagnostics_sections_print_with_counts_when_no_traced_copy_answered(self):
        use = {"interval_ms": 120000.0, "cpus": 4, "machine_ms": {"idle": 1.0, "steal": 0.0}, "machine_busy_ms": 5.0,
               "other_copies_ms": 0.0, "other_copies_busy": 0, "other_processes_ms": 0.0,
               "not_in_a_process_alive_at_the_end_ms": 0.0}
        rows = [self.row(5, None, neigh_trace.summarise(slow(), T0), no_state_answer=True, cpu_use=use,
                         **self.waits(0.5)),
                self.row(7, None, {"error": "neigh_trace.py failed"}, no_state_answer=True, cpu_use=use,
                         missing_readings=["trace"], **self.waits(0.5)),
                self.row(2, 240.0, None, traced=False)]
        md, summ = neigh_trace.report(rows)
        self.assertEqual(summ["counts"], {"traced": 2, "answered": 0, "readable_trace": 1})
        counts = "Traced copies: 2, of which 0 answered /state and 1 have a readable trace."
        text = "\n".join(md)
        for heading in ("## Address resolution in the traced copies", "### What had the CPUs",
                        "### Per-copy diagnostics of the traced copies"):
            self.assertIn(f"{heading}\n\n{counts}", text)
        # The readable trace of the copy with no answer is its own group in the trace table.
        self.assertTrue(any(l.startswith("| go | during | no answer | 1 |") for l in md))
        # Both copies with no answer have a row in the CPU and diagnostics tables, marked as such.
        for copy in (5, 7):
            self.assertEqual(sum(l.startswith(f"| go | during | 1/{copy} | no answer |") for l in md), 2)

    def test_with_no_traced_copy_the_sections_still_print_their_counts(self):
        md, summ = neigh_trace.report([self.row(2, 240.0, None, traced=False)])
        self.assertEqual(summ["counts"], {"traced": 0, "answered": 0, "readable_trace": 0})
        self.assertEqual(sum("Traced copies: 0, of which 0 answered /state and 0 have a readable trace." in l
                             for l in md), 3)

    def test_a_slow_copys_console_stall_lines_and_second_ask_are_shown_beside_it(self):
        lockup = "[  123.456789] watchdog: BUG: soft lockup - CPU#0 stuck for 26s! [ksoftirqd/0:12]"
        of = {"kind": "copy", "method": "microvm", "build": "go", "variant": "warm", "run": 1, "copy": 45,
              "probe_mode": "during", "series": 1}
        rows = [self.row(9, 230.0, neigh_trace.summarise(fast(), T0), **self.waits(1.0)),
                self.row(45, 114740.0, neigh_trace.summarise(fast(), T0), **self.waits(79445.0, 5169.0), wedged=True),
                self.row(46, 1674.0, neigh_trace.summarise(fast(), T0), **self.waits(0.5)),
                {"kind": "second_ask", "of": of, "state_answered": True, "verify_answered": True},
                # the same copy in another series was asked too, and did not answer
                {"kind": "second_ask", "of": of | {"run": 2, "series": 2}, "state_answered": False,
                 "verify_answered": False},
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
        self.assertEqual((by_copy[45]["no_answer_to"], by_copy[45]["answered_when_asked_again"]), ("/verify", True))
        row45 = next(line for line in md if line.startswith("| go | during | 1 | 45 |"))
        self.assertTrue(row45.endswith("| /verify | yes | soft lockup - CPU#0 stuck for 26s! [ksoftirqd/0:12] |"))
        row46 = next(line for line in md if line.startswith("| go | during | 1 | 46 |"))
        self.assertTrue(row46.endswith("| - | - | none |"))

    def test_a_slow_pinned_copy_has_no_resolution_delay(self):
        # A pinned copy has no flush to race: its trace has no after_flush.
        t = neigh_trace.summarise([at("874.897218", ACTIVATE)], T0)
        rows = [self.row(1, 1300.0, t, probe_mode="pinned", pin_held=True, **self.waits(2.0)),
                self.row(2, 300.0, t, probe_mode="pinned", pin_held=True, **self.waits(5.0))]
        x = neigh_trace.report(rows)[1]["classification"]["groups"]["go/pinned"]["slow_traced_copies"][0]
        self.assertEqual((x["label"], x["resolution_delay_ms"], x["entry_valid_ms"]), ("neither", 0.0, 0.0))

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

    def test_slow_and_fast_copies_are_reported_apart(self):
        rows = [self.row(1, 1040.0, neigh_trace.summarise(slow(), T0)),
                self.row(3, 230.0, neigh_trace.summarise(fast(), T0)),
                self.row(2, 240.0, None, traced=False)]
        md, summ = neigh_trace.report(rows)
        self.assertEqual(summ["groups"]["go/during/slow"]["next_arp_before_activation"], [True])
        self.assertEqual(summ["groups"]["go/during/not slow"]["next_arp_before_activation"], [False])
        self.assertEqual(summ["groups"]["go/during/slow"]["timer_fired"], [1])
        self.assertEqual(len(summ["slow_copies"]), 1)
        self.assertTrue(any("__dev_xmit_skb (QDISC_DROP)" in line for line in md))
        header = next(line for line in md if line.startswith("| Build | Probe | Copies"))
        rule = md[md.index(header) + 1]
        self.assertEqual(header.count("|"), rule.count("|"))


if __name__ == "__main__":
    unittest.main()
