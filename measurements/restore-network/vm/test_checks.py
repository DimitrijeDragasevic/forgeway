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
        self.assertEqual((rep.failed, rep.missing, rep.failed_copies), ([], [], []))


class ValidRun(Base):
    def test_a_complete_valid_run_passes_every_check(self):
        self.assertClean()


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

    def test_a_pool_entry_still_being_set_up_when_the_window_opens_fails(self):
        r = self.pool()
        r["pool_entry"]["end_ns"] = r["probe"]["t0_mono_ns"]
        self.assertFails("comes before pool entry set up")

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

    def test_a_copy_that_never_answered_is_a_failed_copy_not_a_failed_check(self):
        self.cold()["probe"] = {"ok": False, "error": "timed out"}
        rep, _ = analyse(self.recs)
        self.assertEqual(rep.failed, [])
        self.assertEqual(len(rep.failed_copies), 1)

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

    def test_a_source_database_not_at_the_snapshot_value_fails(self):
        fx.find(self.recs, kind="tcp_source", case="dbext")["source_db_stats"]["value"] = 0
        self.assertFails("is not at the snapshot's value")

    def test_no_answer_to_the_call_is_a_missing_reading(self):
        self.rec()["call"] = None
        self.assertMissing("no answer to POST /db")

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

    def test_an_unread_listener_protocol_is_a_missing_reading(self):
        r = self.rec("off")
        r["listener_protocol"] = -1
        self.assertMissing("the listener's protocol was not read")


if __name__ == "__main__":
    unittest.main()
