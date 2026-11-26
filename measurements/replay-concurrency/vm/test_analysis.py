"""Offline tests of vm/analysis.py: each check the bench applies is shown to
catch its bad case, beside a control that differs only in that case.

    python3 -I vm/test_analysis.py
"""

import base64
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import analysis as A  # noqa: E402


def startup_payload(order):
    """A protocol-3 startup message body (after the length field) with the parameters in order."""
    body = (196608).to_bytes(4, "big")
    for k in order:
        body += k.encode() + b"\0" + b"v\0"
    return (body + b"\0").hex()


ORDER_1 = ("user", "database", "sslmode")
ORDER_2 = ("database", "user", "sslmode")


def obs(k, payload, m=1, state=("aa", 0, 0)):
    packet = (len(payload) // 2 + 4).to_bytes(4, "big").hex() + payload
    return {"k": k, "thread": 0, "tid": 100, "m": m, "state": list(state) if state else None, "packet": packet}


def startup_run(name, mode="replay", arm="observed", rec="rec0", payloads=None, observed=True, **kw):
    payloads = payloads or [startup_payload(ORDER_1)] * 16
    run = {"job": "startup", "build": "go", "arm": arm, "mode": mode, "rec": rec, "name": name,
           "payloads": payloads, "obs": [obs(k, p) for k, p in enumerate(payloads)] if observed else None,
           "ctl": {"wall_real": 0, "random_real": 0, "random_dev_opens": 0, "at_random": 1},
           "rec_sha": "h", "rec_sha_before": "h" if mode == "replay" else None, "rec_sha_after": "h"}
    run.update(kw)
    return run


class Shared(unittest.TestCase):
    def test_dir_sha_follows_content_and_names(self):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "a"), "w") as f:
                f.write("x")
            h1 = A.dir_sha(d)
            self.assertEqual(h1, A.dir_sha(d))
            with open(os.path.join(d, "a"), "w") as f:
                f.write("y")
            h2 = A.dir_sha(d)
            os.rename(os.path.join(d, "a"), os.path.join(d, "b"))
            self.assertEqual(len({h1, h2, A.dir_sha(d)}), 3)

    def test_replay_against_a_changed_recording_fails(self):
        self.assertIsNone(A.check_recording_unchanged(startup_run("r")))
        self.assertIn("rec_sha_before", A.check_recording_unchanged(startup_run("r", rec_sha_before="other")))
        self.assertIn("rec_sha_after", A.check_recording_unchanged(startup_run("r", rec_sha_after="other")))
        self.assertIsNotNone(A.check_recording_unchanged(startup_run("r", rec_sha=None, rec_sha_before=None,
                                                                     rec_sha_after=None)))

    def test_control_replay_with_real_values_fails(self):
        self.assertIsNone(A.check_control_replay(startup_run("r")))
        for k in ("wall_real", "random_real", "random_dev_opens"):
            bad = startup_run("r")
            bad["ctl"][k] = 1
            self.assertIn(k, A.check_control_replay(bad))
        self.assertIsNotNone(A.check_control_replay(startup_run("r", ctl=None)))

    def test_at_random_required_for_go_only(self):
        go = startup_run("r")
        go["ctl"]["at_random"] = 0
        self.assertIn("at_random", A.check_control_replay(go))
        go["build"] = "py"
        self.assertIsNone(A.check_control_replay(go))


class Startup(unittest.TestCase):
    def test_parse_startup_log(self):
        text = "W -1 1 2\nS 0 3 105 2 0aff 7 12 00000008\nS 1 3 105 -1 - - - 00000008\n"
        got = A.parse_startup_log(text)
        self.assertEqual(got[0], {"k": 0, "thread": 3, "tid": 105, "m": 2, "state": ["0aff", 7, 12],
                                  "packet": "00000008"})
        self.assertEqual((got[1]["m"], got[1]["state"]), (-1, None))
        with self.assertRaises(ValueError):
            A.parse_startup_log("S 0 3 105 2 0aff 7 00000008\n")

    def test_proxy_startups_in_conn_order_without_ssl_requests(self):
        def line(conn, payload_hex, typ="startup"):
            return json.dumps({"conn": conn, "dir": "C", "type": typ,
                               "payload": base64.b64encode(bytes.fromhex(payload_hex)).decode()})
        ssl = (80877103).to_bytes(4, "big").hex()
        p1, p2 = startup_payload(ORDER_1), startup_payload(ORDER_2)
        lines = [line(2, p2), line(1, ssl), line(1, p1), line(1, "00", "Q"),
                 json.dumps({"conn": 1, "dir": "S", "type": "ssl-reply", "payload": "Tg=="})]
        self.assertEqual(A.proxy_startups(lines), [p1, p2])
        self.assertEqual(A.param_order(p2), ORDER_2)

    def test_startup_count(self):
        self.assertIsNone(A.check_startup_count(startup_run("r")))
        self.assertIn("15 startup", A.check_startup_count(startup_run("r", payloads=[startup_payload(ORDER_1)] * 15)))

    def test_observer_misaligned_fails(self):
        self.assertIsNone(A.check_observer_aligned(startup_run("r")))
        short = startup_run("r")
        short["obs"] = short["obs"][:15]
        self.assertIn("15 startup writes", A.check_observer_aligned(short))
        swapped = startup_run("r")
        swapped["obs"][3] = obs(3, startup_payload(ORDER_2))
        self.assertIn("write 3 is not", A.check_observer_aligned(swapped))
        unread = startup_run("r")
        unread["obs"][5] = obs(5, unread["payloads"][5], m=-1, state=None)
        self.assertIn("write 5 has no readable", A.check_observer_aligned(unread))

    def test_locked_arm_on_two_ms_fails(self):
        run = startup_run("rep", arm="locked")
        self.assertIsNone(A.check_held_fixed(run))
        run["obs"][7]["m"] = 9
        self.assertIn("2 Ms [1, 9]", A.check_held_fixed(run))

    def _pair(self, k=4, m=None, state=None, observed=True):
        rec = startup_run("rec", mode="record", observed=observed)
        rep = startup_run("rep", observed=observed)
        rep["payloads"] = list(rep["payloads"])
        rep["payloads"][k] = startup_payload(ORDER_2)
        if observed:
            rep["obs"][k] = obs(k, rep["payloads"][k], m=m if m is not None else 1,
                                state=state or rec["obs"][k]["state"])
        return rec, rep

    def test_attribution_per_source(self):
        rec = startup_run("rec", mode="record")
        same = A.attribute_replay(rec, startup_run("rep"))
        self.assertEqual((same["differing"], same["labels"]), ([], ["identical"]))
        self.assertEqual(A.attribute_replay(*self._pair(m=2))["labels"], ["thread"])
        self.assertEqual(A.attribute_replay(*self._pair(state=("bb", 0, 0)))["labels"], ["draws"])
        # differing order with neither the M nor the state differing: no source
        self.assertEqual(A.attribute_replay(*self._pair())["labels"], ["unattributed"])
        # the plain arm observes nothing, so a differing replay has no source either
        self.assertEqual(A.attribute_replay(*self._pair(observed=False))["labels"], ["unattributed"])

    def test_two_sources_are_mixed_not_two_labels(self):
        rec, rep = self._pair(k=4, m=2)
        rep["payloads"][9] = startup_payload(ORDER_2)
        rep["obs"][9] = obs(9, rep["payloads"][9], state=("bb", 0, 0))
        at = A.attribute_replay(rec, rep)
        self.assertEqual((at["differing"], at["labels"]), ([4, 9], ["mixed"]))
        self.assertIn("order-differs m-differs state-same", at["contingency"])
        self.assertIn("order-differs m-same state-differs", at["contingency"])
        self.assertEqual(at["contingency"].count("order-same m-same state-same"), 14)

    def test_tally_rejects_none_two_or_wrong_labels(self):
        good = [("a", {"differing": [], "labels": ["identical"]}), ("b", {"differing": [1], "labels": ["thread"]})]
        tally, failures = A.tally_attribution(good)
        self.assertEqual((tally["identical"], tally["thread"], failures), (1, 1, []))
        for bad, want in [
            ({"differing": [1], "labels": []}, "0 labels"),
            ({"differing": [1], "labels": ["thread", "draws"]}, "2 labels"),
            ({"differing": [1], "labels": ["identical"]}, "labelled identical"),
            ({"differing": [], "labels": ["draws"]}, "identical but labelled draws"),
        ]:
            _, failures = A.tally_attribution(good + [("c", bad)])
            self.assertTrue(any(want in f for f in failures), (bad, failures))


class Load(unittest.TestCase):
    def test_max_in_flight_counts_touching_requests_once(self):
        self.assertEqual(A.max_in_flight([(0, 10), (10, 20), (20, 30)]), 1)
        self.assertEqual(A.max_in_flight([(0, 10), (5, 20), (9, 11), (12, 13)]), 3)

    def test_in_flight_other_than_claimed_fails(self):
        self.assertIsNone(A.check_in_flight({"name": "r", "clients": 16, "in_flight": 16}))
        self.assertIn("15 requests in flight measured, 16 claimed",
                      A.check_in_flight({"name": "r", "clients": 16, "in_flight": 15}))
        self.assertIsNotNone(A.check_in_flight({"name": "r", "clients": 16, "in_flight": 17}))

    def test_keyed_arm_without_keyed_reads_fails(self):
        self.assertIsNone(A.check_keyed({"name": "r", "key": "client", "ctl": {"keyed_reads": 40}}))
        self.assertIn("no keyed reads", A.check_keyed({"name": "r", "key": "client", "ctl": {"keyed_reads": 0}}))
        self.assertIsNone(A.check_keyed({"name": "r", "key": "global", "ctl": {"keyed_reads": 0}}))
        self.assertIn("made 3 keyed", A.check_keyed({"name": "r", "key": "global", "ctl": {"keyed_reads": 3}}))

    def test_bad_recording_fails(self):
        ok = {"name": "r", "load": {"errors": 0}, "rows": 7, "expected_rows": 7}
        self.assertIsNone(A.check_recording(ok))
        self.assertIn("2 load errors", A.check_recording({**ok, "load": {"errors": 2}}))
        self.assertIn("6 rows", A.check_recording({**ok, "rows": 6}))

    def test_replay_reaching_the_real_downstream_fails(self):
        self.assertIsNone(A.check_offline({"name": "r", "real_downstream_listening": False}))
        self.assertIsNotNone(A.check_offline({"name": "r", "real_downstream_listening": True}))

    def test_request_kinds(self):
        lines = [json.dumps({"idx": 0, "method": "POST", "path": "/orders"}),
                 json.dumps({"idx": 1, "method": "GET", "path": "/orders/recent?limit=5"}),
                 json.dumps({"idx": 2, "method": "GET", "path": "/stats"})]
        self.assertEqual(A.request_kinds(lines), {0: "create", 1: "recent", 2: "stats"})


def create(seq, oid, wh="w1"):
    return {"seq": seq, "order_id": oid, "customer": "c", "item": "i", "qty": 1, "warehouse": wh, "quote_id": "q",
            "unit_cents": 1, "total_cents": 1, "created_at": "t", "quoted_at": "t"}


def resp(body, status=200):
    return (status, json.dumps(body).encode(), 0, 0, 1)


class Compare(unittest.TestCase):
    kinds = {0: "create", 1: "create", 2: "recent", 3: "stats"}

    def rec(self):
        return {0: resp(create(1, "a")), 1: resp(create(2, "b")), 2: resp([1, 2]), 3: resp({"orders": 2})}

    def test_identical(self):
        rows = [create(1, "a"), create(2, "b")]
        c = A.compare_replay(self.kinds, self.rec(), self.rec(), rows, rows)
        self.assertTrue(c["identical"])
        self.assertEqual(c["create_fields"]["order_id"]["same"], 2)

    def test_interleaving_differences_are_classified(self):
        rep = self.rec()
        rep[0] = resp(create(2, "a"))  # seq swapped: the inserts ran in the other order
        rep[1] = resp(create(1, "b"))
        rep[2] = resp([2, 1])
        c = A.compare_load(self.kinds, self.rec(), rep)
        self.assertEqual((c["differing"], c["creates_same_except_seq"], c["recent_differs"], c["stats_differs"]),
                         (3, 2, 1, 0))
        self.assertEqual(c["create_fields"]["seq"], {"same": 0, "changed": 2, "moved": 0, "new": 0})

    def test_field_kinds(self):
        many = {json.dumps(str(i)) for i in range(A.FEW_VALUES)}
        self.assertEqual(A.field_kind(many, "3"), "moved")
        self.assertEqual(A.field_kind(many, "zz"), "new")
        self.assertEqual(A.field_kind({json.dumps("w1")}, "w2"), "changed")

    def test_missing_response_counts_as_status_difference(self):
        rep = self.rec()
        del rep[3]
        c = A.compare_load(self.kinds, self.rec(), rep)
        self.assertEqual((c["differing"], c["status"]), (1, 1))

    def test_rows_identical_except_seq(self):
        rec = [create(1, "a"), create(2, "b")]
        rep = [create(1, "b"), create(2, "a")]
        self.assertEqual(A.compare_rows(rec, rep), {"identical": False, "identical_except_seq": True})
        self.assertFalse(A.compare_rows(rec, [create(1, "a"), create(2, "c")])["identical_except_seq"])

    def test_keyed_c1_must_be_identical(self):
        self.assertIsNone(A.check_sanity_identical({"name": "r", "arm": "keyed-c1", "comparison": {"identical": True}}))
        self.assertIsNotNone(A.check_sanity_identical({"name": "r", "arm": "keyed-c1",
                                                       "comparison": {"identical": False, "differing": 3}}))
        self.assertIsNone(A.check_sanity_identical({"name": "r", "arm": "keyed-c16",
                                                    "comparison": {"identical": False, "differing": 3}}))


class Evaluate(unittest.TestCase):
    """evaluate() applies each check to the runs it is meant for and tallies per arm."""

    def runs(self):
        rows = [create(1, "a"), create(2, "b")]
        kinds = {0: "create", 1: "create"}
        rec_resps = {0: resp(create(1, "a")), 1: resp(create(2, "b"))}
        load_base = {"job": "load", "build": "py", "arm": "keyed-c16", "key": "client", "clients": 16,
                     "in_flight": 16, "load": {"errors": 0}, "rows": 2, "expected_rows": 2,
                     "ctl": {"wall_real": 0, "random_real": 0, "random_dev_opens": 0, "keyed_reads": 5},
                     "real_downstream_listening": False, "rec": "lrec", "rec_sha": "h", "rec_sha_after": "h"}
        diff_rep = startup_run("srep1")
        diff_rep["payloads"] = list(diff_rep["payloads"])
        diff_rep["payloads"][2] = startup_payload(ORDER_2)
        diff_rep["obs"][2] = obs(2, diff_rep["payloads"][2], m=4)
        return [
            startup_run("srec", mode="record"), startup_run("srep0"), diff_rep,
            {**load_base, "mode": "record", "name": "lrec", "rec_sha_before": None},
            {**load_base, "mode": "replay", "name": "lrep", "rec_sha_before": "h",
             "comparison": A.compare_replay(kinds, rec_resps, rec_resps, rows, rows)},
        ]

    def test_clean_runs_pass_and_are_tallied(self):
        summary, failures = A.evaluate(self.runs())
        self.assertEqual(failures, [])
        s = summary["startup"]["observed"]
        self.assertEqual((s["replays"], s["differing_replays"], s["labels"]["identical"], s["labels"]["thread"]),
                         (2, 1, 1, 1))
        self.assertEqual(s["parameter_orders"], 2)
        self.assertEqual(summary["load"]["keyed-c16"]["identical"], 1)

    def test_each_bad_case_reaches_the_failures(self):
        cases = [
            (2, "rec_sha_after", "other", "rec_sha_after"),
            (4, "in_flight", 9, "9 requests in flight"),
            (3, "in_flight", 9, "9 requests in flight"),
            (4, "real_downstream_listening", True, "real downstream"),
            (3, "rows", 1, "1 rows after"),
            (1, "payloads", [startup_payload(ORDER_1)] * 15, "15 startup messages"),
        ]
        for i, key, value, want in cases:
            runs = self.runs()
            runs[i][key] = value
            _, failures = A.evaluate(runs)
            self.assertTrue(any(want in f for f in failures), (key, failures))
        runs = self.runs()
        runs[2]["rec"] = "missing"
        _, failures = A.evaluate(runs)
        self.assertTrue(any("not among the runs" in f for f in failures), failures)

    def test_locked_arm_checks_the_thread_in_records_and_replays(self):
        for i in (0, 1):
            runs = [startup_run("lrec", mode="record", arm="locked", rec="lr"),
                    startup_run("lrep", arm="locked", rec="lr")]
            self.assertEqual(A.evaluate(runs)[1], [])
            runs[i]["obs"][0]["m"] = 3
            _, failures = A.evaluate(runs)
            self.assertTrue(any(f.startswith(runs[i]["name"] + ": locked arm") for f in failures), failures)


if __name__ == "__main__":
    unittest.main(verbosity=1)
