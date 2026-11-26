"""Each check in checks.py, shown catching its bad case. A valid run (fixtures)
passes everything; each test spoils one field and asserts the check that must
catch it does, and that results which are findings stay outcomes."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import checks  # noqa: E402
import fixtures as fx  # noqa: E402


def analyse(recs):
    return checks.analyse(recs)


def outcomes(recs, kind, **match):
    _, rows = analyse(recs)
    if kind == "tcp":
        return [o for r, _, o in rows["tcp"] if all(r.get(k) == v for k, v in match.items())]
    return [(o, n) for r, o, n in rows["mptcp"] if all(r.get(k) == v for k, v in match.items())]


class Base(unittest.TestCase):
    def setUp(self):
        self.recs = fx.run()

    def assertFails(self, text, recs=None):
        rep, _ = analyse(recs or self.recs)
        self.assertTrue(any(text in f for f in rep.failed), f"no failed check with {text!r} in {rep.failed}")

    def assertMissing(self, text):
        rep, _ = analyse(self.recs)
        self.assertEqual(rep.failed, [])
        self.assertTrue(any(text in m for m in rep.missing), f"no missing reading with {text!r} in {rep.missing}")

    def assertClean(self):
        rep, _ = analyse(self.recs)
        self.assertEqual((rep.failed, rep.missing, rep.failed_copies, rep.lost_pins, rep.notes), ([], [], [], [], []))


class ValidRun(Base):
    def test_a_complete_valid_run_passes_every_check(self):
        self.assertClean()

    def test_a_run_without_its_config_record_fails(self):
        self.recs = [r for r in self.recs if r.get("kind") != "config"]
        self.assertFails("no config record")


class Window(Base):
    def cold(self):
        return fx.find(self.recs, kind="restore", group="single", mode="cold")

    def pool(self):
        return fx.find(self.recs, kind="restore", group="single", mode="pool")

    def test_a_cold_window_missing_a_setup_step_fails(self):
        self.cold()["times"]["steps"].pop()  # the NAT rule left out
        self.assertFails("the setup steps in the window are")

    def test_a_cold_restore_whose_setup_ran_before_the_window_fails(self):
        r = self.cold()
        r["probe"]["t0_mono_ns"] = r["times"]["steps"][-1]["end_ns"] + 1  # window opened after the setup
        self.assertFails("negative duration")

    def test_a_pool_entry_still_being_set_up_when_the_settle_starts_fails(self):
        r = self.pool()
        r["pool_entry"]["end_ns"] = r["settle"]["start_ns"]
        self.assertFails("settle start")
        self.assertFails("comes before pool entry set up")

    def test_a_settle_still_running_when_the_window_opens_fails(self):
        r = self.cold()
        r["settle"]["end_ns"] = r["probe"]["t0_mono_ns"] + 1
        self.assertFails("comes before settle end")

    def test_a_restore_without_a_settle_before_it_fails(self):
        del self.cold()["settle"]
        self.assertFails("no reading for settle start")

    def test_a_pool_restore_that_ran_setup_steps_in_its_window_fails(self):
        self.pool()["times"]["steps"] = self.cold()["times"]["steps"]
        self.assertFails("a pool restore ran setup steps in its window")

    def test_a_pool_restore_without_a_claim_fails(self):
        del self.pool()["times"]["claim"]
        self.assertFails("a pool restore has no claim")

    def test_a_pool_restore_from_an_incomplete_entry_fails(self):
        self.pool()["pool_entry"]["steps"].pop()
        self.assertFails("its pool entry was not fully set up")

    def test_a_cold_restore_that_claimed_a_pool_entry_fails(self):
        self.cold()["times"]["claim"] = {"start_ns": 1, "end_ns": 2}
        self.assertFails("a cold restore claimed a pool entry")

    def test_a_failed_setup_step_fails(self):
        self.cold()["times"]["steps"][3]["rc"] = 1
        self.assertFails("a setup step failed")

    def test_a_missing_clock_reading_fails(self):
        del self.cold()["times"]["loaded_ns"]
        self.assertFails("no reading for snapshot loaded")

    def test_a_snapshot_loaded_before_its_api_socket_existed_fails(self):
        t = self.cold()["times"]
        t["loaded_ns"] = t["socket_ns"] - 1
        self.assertFails("comes before API socket")

    def test_a_copy_answering_with_another_state_fails(self):
        self.cold()["probe"]["body"]["counter"] = 0  # a fresh boot, not the snapshot
        self.assertFails("not the snapshot's")

    def test_a_copy_answering_as_another_instance_fails(self):
        self.cold()["probe"]["body"]["instance"] = "other"  # the right count from another source
        self.assertFails("not the snapshot's")

    def test_an_unknown_network_mode_fails(self):
        self.cold()["mode"] = "warm"
        self.assertFails("unknown network mode 'warm'")

    def test_a_pool_entry_whose_setup_reported_an_error_fails(self):
        self.pool()["pool_entry"]["error"] = "step dnat failed"
        self.assertFails("its pool entry was not fully set up")

    def test_a_cold_probe_that_sent_before_the_setup_finished_fails(self):
        r = self.cold()
        r["probe"]["probe_start_mono_ns"] = r["times"]["steps"][-1]["end_ns"] - 1
        self.assertFails("went out before the copy's network was ready")

    def test_a_pool_probe_that_sent_before_the_claim_finished_fails(self):
        r = self.pool()
        r["probe"]["probe_start_mono_ns"] = r["times"]["claim"]["end_ns"] - 1
        self.assertFails("went out before the copy's network was ready")

    def test_a_restore_without_its_probe_start_fails(self):
        del self.pool()["probe"]["probe_start_mono_ns"]
        self.assertFails("no reading for probe start")

    def test_a_lost_pin_is_counted_not_failed(self):
        self.cold()["pin_held"] = False
        rep, _ = analyse(self.recs)
        self.assertEqual((rep.failed, rep.missing, len(rep.lost_pins)), ([], [], 1))

    def test_an_unread_pin_is_a_missing_reading(self):
        self.cold()["pin_held"] = None
        self.assertMissing("pinned neighbour entry was not read")


class ModeGap(Base):
    """Snapshot loaded to first answer follows the network in both modes."""

    def setUp(self):
        self.recs = fx.run(runs=checks.GAP_MIN_COPIES)

    def delay_cold_answers(self, ms):
        for r in self.recs:
            if r.get("kind") == "restore" and r.get("group") == "single" and r.get("mode") == "cold":
                r["probe"]["first_response_mono_ns"] += int(ms * fx.MS)

    def test_cold_answers_a_retransmission_later_than_pool_fails(self):
        self.delay_cold_answers(1000)  # the ARP retry the early probe caused
        self.assertFails("network single: snapshot loaded to first answer: median 1002.1 ms cold against 2.1 ms pool")

    def test_a_gap_over_half_the_retransmission_timer_fails(self):
        self.delay_cold_answers(600)
        self.assertFails("network single: snapshot loaded to first answer: median 602.1 ms cold")

    def test_a_gap_under_half_the_retransmission_timer_passes(self):
        self.delay_cold_answers(400)
        self.assertClean()

    def test_a_gap_with_too_few_copies_in_a_mode_is_a_note_not_a_failed_check(self):
        # A quick run has one single restore per mode: one slow copy is the median.
        self.recs = fx.run(runs=checks.GAP_MIN_COPIES - 1)
        self.delay_cold_answers(1000)
        rep, _ = analyse(self.recs)
        self.assertEqual(rep.failed, [])
        self.assertEqual(rep.notes, ["network single: snapshot loaded to first answer: median 1002.1 ms cold against "
                                     "2.1 ms pool; not judged with 2 cold and 2 pool copies (fewer than 3 in a mode)"])


class FailedCopies(Base):
    def unanswered(self, **kw):
        r = fx.find(self.recs, kind="restore", group="series", mode="cold", copy=2)
        ask = fx.unanswered(r, **kw)
        if ask:
            self.recs.insert(self.recs.index(r) + 1, ask)
        return analyse(self.recs)[0]

    def test_a_slow_copy_is_a_failed_copy_that_answered_when_asked_again(self):
        rep = self.unanswered(body=dict(fx.STATE))
        self.assertEqual(rep.failed, [])
        self.assertEqual(len(rep.failed_copies), 1)
        self.assertIn("answered when asked again (slow)", rep.failed_copies[0])

    def test_a_hung_copy_is_a_failed_copy_that_did_not_answer_again(self):
        rep = self.unanswered()
        self.assertEqual(rep.failed, [])
        self.assertIn("no answer when asked again (hung)", rep.failed_copies[0])

    def test_a_failed_copy_that_was_not_asked_again_fails(self):
        self.unanswered(asked_again=False)
        self.assertFails("a copy that did not answer was not asked again")

    def test_a_failed_copy_answering_another_state_when_asked_again_fails(self):
        self.unanswered(body={"counter": 0, "instance": "fresh"})
        self.assertFails("asked again, it answered with state")

    def test_a_failed_tcp_restore_is_matched_to_its_second_ask(self):
        r = fx.find(self.recs, kind="tcp", case="dbin")
        self.recs.append(fx.unanswered(r))
        rep, _ = analyse(self.recs)
        self.assertEqual(rep.failed, [])
        self.assertIn("hung", rep.failed_copies[0])

    def test_the_window_holds_the_network_setup_it_reports(self):
        _, rows = analyse(self.recs)
        r, d = next((r, d) for r, d in rows["restore"] if r["mode"] == "cold" and r["group"] == "single")
        steps = r["times"]["steps"]
        self.assertAlmostEqual(d["network_ms"], (steps[-1]["end_ns"] - steps[0]["start_ns"]) / 1e6)
        self.assertLess(d["network_ms"], d["total_ms"])


class Counts(Base):
    def drop(self, **match):
        self.recs.remove(fx.find(self.recs, **match))

    def test_a_missing_single_restore_fails(self):
        self.drop(kind="restore", group="single", mode="pool")
        self.assertFails("restore single pool: 1 records, 2 expected")

    def test_a_short_series_fails(self):
        self.drop(kind="restore", group="series", mode="cold", copy=2)
        self.assertFails("restore series cold 1: 1 records, 2 expected")

    def test_a_missing_godebug_variant_fails(self):
        self.recs = [r for r in self.recs if not (r.get("kind") == "mptcp" and r.get("variant") == "off")]
        self.assertFails("mptcp off: 0 records, 2 expected")

    def test_a_missing_tcp_variant_fails(self):
        self.recs = [r for r in self.recs if r.get("variant") != "retry"]
        self.assertFails("tcp dbext retry: 0 records, 2 expected")

    def test_a_run_without_its_end_record_fails(self):
        self.drop(kind="end")
        self.assertFails("no end record")

    def test_a_missing_snapshot_record_fails(self):
        self.drop(kind="snapshot", mode="dbin")
        self.assertFails("snapshot dbin: 0 records, 1 expected")

    def test_a_missing_tcp_source_record_fails(self):
        self.drop(kind="tcp_source", case="dbin")
        self.assertFails("tcp_source dbin: 0 records, 1 expected")

    def test_a_missing_independence_record_fails(self):
        self.drop(kind="tcp_independence")
        self.assertFails("tcp_independence: 0 records, 1 expected")


class HeldConnection(Base):
    def rec(self, case="dbext", variant="stale"):
        return fx.find(self.recs, kind="tcp", case=case, variant=variant)

    def test_a_stale_connection_fails_with_its_error_kind_as_the_outcome(self):
        self.assertEqual(outcomes(self.recs, "tcp", variant="stale"), ["reset", "reset"])

    def test_a_stale_call_reported_as_answered_without_the_fork_seeing_it_fails(self):
        r = self.rec()
        r["call"] |= {"ok": True, "reply": {"instance": r["fork_instance"], "conn_id": "c1", "value": fx.SNAP + 1}}
        self.assertFails("that the forked database's count does not back")

    def test_an_answer_from_the_source_database_fails(self):
        self.rec()["call"] |= {"ok": True, "reply": {"instance": "src", "conn_id": "c1", "value": fx.SNAP + 1}}
        self.assertFails("the fork is not isolated")

    def test_a_call_run_with_the_wrong_retry_setting_fails(self):
        self.rec()["call"]["retry"] = True
        self.assertFails("which is not the stale variant")

    def test_a_copy_not_holding_the_snapshot_connection_fails(self):
        self.rec()["call"]["conn_before"]["local_port"] = 1
        self.assertFails("did not hold the snapshot's connection")

    def test_a_call_without_retry_that_reconnected_fails(self):
        self.rec()["call"]["reconnects"] = 1
        self.assertFails("a call without retry reports a reconnect")

    def test_a_reconnect_that_kept_the_old_connection_fails(self):
        r = self.rec(variant="retry")
        r["call"]["conn_after"] = dict(r["call"]["conn_before"])
        self.assertFails("still holds the connection it started with")

    def test_ok_without_a_reply_fails(self):
        self.rec(variant="retry")["call"]["reply"] = None
        self.assertFails("ok and reply disagree")

    def test_a_fork_not_at_the_snapshot_point_fails(self):
        self.rec()["fork_before"]["value"] = 0
        self.assertFails("not at the snapshot point")

    def test_a_fork_that_had_accepted_a_connection_before_the_call_fails(self):
        self.rec()["fork_before"]["accepted"] = 1
        self.assertFails("not at the snapshot point")

    def test_a_fork_read_from_another_database_instance_fails(self):
        self.rec()["fork_before"]["instance"] = "fork-other"
        self.assertFails("not at the snapshot point")

    def test_an_answer_the_fork_did_not_accept_a_connection_for_fails(self):
        self.rec(variant="retry")["fork_after"]["accepted"] = 0
        self.assertFails("that the forked database's count does not back")

    def test_an_answer_whose_value_the_fork_does_not_hold_fails(self):
        self.rec(variant="retry")["fork_after"]["value"] = fx.SNAP
        self.assertFails("that the forked database's count does not back")

    def test_a_retry_answer_that_is_not_the_snapshot_plus_one_fails(self):
        r = self.rec(variant="retry")
        r["call"]["reply"]["value"] = r["fork_after"]["value"] = fx.SNAP
        self.assertFails("the forked database answered 3, not the snapshot's 3 + 1")

    def test_an_answer_without_reconnect_over_another_connection_fails(self):
        call = self.rec("dbin", "cosnap")["call"]
        call["reply"]["conn_id"] = "c2"  # the answer is not the held connection's
        self.assertFails("an answer with no reconnect came over a connection other than the one held")

    def test_a_source_database_not_at_the_snapshot_value_fails(self):
        fx.find(self.recs, kind="tcp_source", case="dbext")["source_db_stats"]["value"] = 0
        self.assertFails("is not at the snapshot's value")

    def test_a_source_database_reading_from_another_instance_fails(self):
        fx.find(self.recs, kind="tcp_source", case="dbext")["source_db_stats"]["instance"] = "other"
        self.assertFails("is not at the snapshot's value")

    def test_a_source_holding_no_connection_at_the_snapshot_fails(self):
        fx.find(self.recs, kind="tcp_source", case="dbin")["conn"] = None
        self.assertFails("tcp_source case=dbin: the source held no database connection at the snapshot")

    def test_a_failed_cosnapshot_call_is_an_outcome_named_by_its_error(self):
        r = self.rec("dbin", "cosnap")
        r["call"] |= {"ok": False, "reply": None, "attempts": [fx.attempt(fx.IN_CONN, "reset")]}
        self.assertEqual(outcomes(self.recs, "tcp", variant="cosnap"), ["failed_reset", "ok"])

    def test_no_answer_to_the_call_is_a_missing_reading(self):
        self.rec()["call"] = None
        self.assertMissing("no answer to POST /db")

    def test_an_unread_forked_database_state_is_a_missing_reading(self):
        self.rec()["fork_before"] = None
        self.assertMissing("tcp case=dbext variant=stale group=single mode=pool run=1 copy=1: the forked database's "
                           "state was not read")

    def test_a_retry_without_the_forks_count_after_the_call_is_not_judged(self):
        # A call applied twice cannot be ruled out, so it is not remedy_ok.
        self.rec(variant="retry")["fork_after"] = None
        self.assertEqual(outcomes(self.recs, "tcp", variant="retry"), [None, "remedy_ok"])
        self.assertMissing("the forked database's state was not read")

    def test_a_retry_without_the_forks_count_before_the_call_is_not_judged(self):
        self.rec(variant="retry")["fork_before"] = None
        self.assertEqual(outcomes(self.recs, "tcp", variant="retry"), [None, "remedy_ok"])

    def test_a_stale_failure_without_the_forks_count_after_the_call_is_not_judged(self):
        # A call the database applied although the guest saw an error cannot be ruled out.
        self.rec()["fork_after"] = None
        self.assertEqual(outcomes(self.recs, "tcp", variant="stale"), [None, "reset"])

    def test_cosnap_without_the_snapshots_database_value_is_not_judged(self):
        fx.find(self.recs, kind="tcp_source", case="dbin")["snapshot_value"] = None
        self.assertEqual(outcomes(self.recs, "tcp", variant="cosnap"), [None, None])
        self.assertMissing("tcp case=dbin variant=cosnap group=single mode=pool run=1 copy=1: the database's value "
                           "at the snapshot was not read")

    def test_side_by_side_copies_without_the_snapshots_database_value_are_not_judged(self):
        fx.find(self.recs, kind="tcp_independence")["snapshot_value"] = None
        _, rows = analyse(self.recs)
        self.assertIsNone(rows["independence"][0][1])
        self.assertMissing("tcp_independence case=dbin: the database's value at the snapshot was not read")

    def test_a_side_by_side_copy_without_an_answer_to_its_call_is_a_missing_reading(self):
        fx.find(self.recs, kind="tcp_independence")["copies"][1]["call"] = {"ok": False, "reply": None}
        self.assertMissing("copy 2 did not answer its database call")

    def test_the_retry_remedy_is_reported_when_it_works(self):
        self.assertEqual(outcomes(self.recs, "tcp", variant="retry"), ["remedy_ok", "remedy_ok"])

    def test_a_retry_that_applied_twice_is_an_outcome_not_hidden(self):
        r = self.rec(variant="retry")
        r["call"]["reply"]["value"] = fx.SNAP + 2
        r["fork_after"]["value"] = fx.SNAP + 2
        self.assertIn("double_applied", outcomes(self.recs, "tcp", variant="retry"))

    def test_a_failed_call_the_database_applied_anyway_is_reported(self):
        r = self.rec()
        r["fork_after"] = r["fork_after"] | {"value": fx.SNAP + 1, "accepted": 1}
        self.assertIn("applied_unseen", outcomes(self.recs, "tcp", variant="stale"))

    def test_the_cosnapshot_remedy_answers_from_the_database_in_the_snapshot(self):
        self.assertEqual(outcomes(self.recs, "tcp", variant="cosnap"), ["ok", "ok"])

    def test_a_cosnapshot_answer_with_the_wrong_value_fails(self):
        self.rec("dbin", "cosnap")["call"]["reply"]["value"] = fx.SNAP + 2
        self.assertFails("not the snapshot's 3 + 1")

    def test_a_cosnapshot_answer_from_another_database_fails(self):
        self.rec("dbin", "cosnap")["call"]["reply"]["instance"] = "src"
        self.assertFails("not the database inside the snapshot")

    def test_two_copies_sharing_one_database_fail(self):
        ind = fx.find(self.recs, kind="tcp_independence")
        ind["copies"][1]["call"]["reply"]["value"] = fx.SNAP + 2
        self.assertFails("they share a database")

    def test_an_independence_record_without_two_copies_fails(self):
        fx.find(self.recs, kind="tcp_independence")["copies"].pop()
        self.assertFails("1 copies, not 2")

    def test_the_windows_of_the_two_side_by_side_copies_are_checked(self):
        t = fx.find(self.recs, kind="tcp_independence")["copies"][1]["times"]
        t["loaded_ns"] = t["socket_ns"] - 1
        self.assertFails("tcp_independence case=dbin group=independence mode=pool run=1 copy=2: snapshot loaded")


class Mptcp(Base):
    def rec(self, variant):
        return fx.find(self.recs, kind="mptcp", variant=variant)

    def test_the_off_variant_run_without_its_godebug_setting_fails(self):
        self.rec("off")["godebug_env"] = ""
        self.assertFails("not multipathtcp=0")

    def test_the_default_variant_run_with_a_godebug_setting_fails(self):
        self.rec("default")["godebug_env"] = "multipathtcp=0"
        self.assertFails("the default variant ran with GODEBUG")

    def test_an_mptcp_listener_under_multipathtcp_0_fails(self):
        r = self.rec("off")
        r["listener_protocol"], r["ss_mptcp_listeners"] = 262, 1
        self.assertFails("an MPTCP listener although GODEBUG=multipathtcp=0")

    def test_ss_and_the_socket_protocol_disagreeing_fails(self):
        self.rec("default")["ss_mptcp_listeners"] = 0
        self.assertFails("but the socket's protocol is 262")

    def test_a_restored_service_with_the_wrong_counter_fails(self):
        self.rec("off")["restore"]["probe"]["body"]["counter"] = 0
        self.assertFails("the restored service answered counter 0")

    def test_a_default_listener_that_is_plain_tcp_is_noted_not_failed(self):
        r = self.rec("default")
        r["listener_protocol"], r["ss_mptcp_listeners"] = 6, 0
        rep, _ = analyse(self.recs)
        self.assertEqual(rep.failed, [])
        _, note = outcomes(self.recs, "mptcp", variant="default", rep=1)[0]
        self.assertIn("MPTCP not in effect", note)

    def test_a_dump_failure_is_an_outcome_with_its_error_lines(self):
        self.assertEqual(outcomes(self.recs, "mptcp", variant="default", rep=1), [("dump_failed", None)])

    def test_a_dump_failure_without_an_error_line_is_a_missing_reading(self):
        self.rec("default")["dump"]["errors"] = []
        self.assertMissing("criu dump failed without an error line")

    def test_a_restore_that_did_not_answer_is_an_outcome(self):
        self.rec("off")["restore"] = {"probe": {"ok": False}, "errors": ["Error (fixture)"]}
        self.assertEqual(outcomes(self.recs, "mptcp", variant="off", rep=1), [("restore_failed", None)])

    def test_a_restore_failure_without_an_error_line_is_a_missing_reading(self):
        self.rec("off")["restore"] = {"probe": {"ok": False}, "errors": [], "ss_mptcp_listeners": None}
        self.assertMissing("criu restore failed without an error line")

    def test_an_unread_listener_protocol_is_a_missing_reading(self):
        r = self.rec("off")
        r["listener_protocol"] = -1
        self.assertMissing("the listener's protocol was not read")

    def test_ss_unable_to_list_mptcp_sockets_is_a_missing_reading(self):
        self.rec("off")["ss_mptcp_listeners"] = None
        self.assertMissing("ss -M could not list MPTCP sockets")

    def test_a_tcp_listener_restored_as_tcp_works(self):
        self.assertEqual(outcomes(self.recs, "mptcp", variant="off", rep=1), [("works", None)])

    def restored_mptcp(self, ss_after):
        """The default variant with an MPTCP listener that CRIU dumped and restored."""
        r = self.rec("default")
        r["dump"] = {"rc": 0, "ms": 80.0, "errors": []}
        r["restore"] = {"probe": {"ok": True, "body": dict(fx.STATE)}, "errors": [], "ss_mptcp_listeners": ss_after}
        return outcomes(self.recs, "mptcp", variant="default", rep=1)[0][0]

    def test_an_mptcp_listener_restored_as_mptcp_works(self):
        self.assertEqual(self.restored_mptcp(1), "works")

    def test_an_mptcp_listener_restored_as_plain_tcp_is_its_own_outcome(self):
        # The service still reports MPTCP (read at its start, restored from
        # memory); only the kernel's listing shows the listener changed.
        self.assertEqual(self.restored_mptcp(0), "restored_as_tcp")

    def test_a_tcp_listener_restored_as_mptcp_is_its_own_outcome(self):
        self.rec("off")["restore"]["ss_mptcp_listeners"] = 1
        self.assertEqual(outcomes(self.recs, "mptcp", variant="off", rep=1)[0][0], "restored_as_mptcp")

    def test_an_unread_protocol_after_the_restore_is_a_missing_reading_not_works(self):
        self.assertEqual(self.restored_mptcp(None), "restored_protocol_unread")
        self.assertMissing("ss -M could not list MPTCP sockets after the restore")

    def test_without_the_services_protocol_reading_the_kernels_listing_before_the_dump_is_compared(self):
        # ss listed 1 MPTCP listener before the dump and 0 after the restore.
        self.rec("default")["listener_protocol"] = None
        self.assertEqual(self.restored_mptcp(0), "restored_as_tcp")
        self.assertMissing("the listener's protocol was not read")

    def test_with_neither_reading_before_the_dump_the_restored_protocol_is_not_judged(self):
        r = self.rec("default")
        r["listener_protocol"], r["ss_mptcp_listeners"] = None, None
        self.assertEqual(self.restored_mptcp(0), "restored_protocol_unread")


if __name__ == "__main__":
    unittest.main()
