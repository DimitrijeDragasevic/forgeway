"""Offline tests of stages C and D (guest/stage_cd.py and guest/pg_standin.py).

  python3 -I tests/test_stage_cd.py

Every acceptance rule of the two stages is a function of stage_cd.py, tested here with
a passing case and one failing case per condition. The stand-in for the database is
tested over real sockets. Both stages then run their own phases against stand-ins (a
boundary that writes a recording and waits for its TERM, a server that writes the clock
and random control's counts, a stage_d.cjs that writes what the real one writes), which
proves that their checks pass on a good run, that their summaries read the fields their
phases write, and that every word of their outputs is in the vocabulary. Each helper a
stage starts (the boundary, the stand-in, the server, the database, stage_d.cjs's
process group and its config file) is proved to be ended when a phase fails.
"""
import ast
import base64
import hashlib
import json
import os
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import types
import unittest
from unittest import mock

# bench.py is in slice 3's folder: loading it must leave no bytecode cache there.
sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
SLICE = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(SLICE, "guest"))
sys.path.insert(0, HERE)
import test_stage as ts  # noqa: E402
import mf  # noqa: E402
import pg_standin  # noqa: E402
import stage_cd  # noqa: E402

BENCH = os.path.join(os.path.dirname(SLICE), "record-replay", "vm", "bench.py")
SAMPLE_PROFILE = os.path.join(SLICE, "sample", "profile", "profile.json")
REAL_SLEEP = time.sleep
CREDS = {"LOGIN": "visitor@example.invalid", "PASSWORD": "pw", "VISITOR_ID": "1"}


def real_bench():
    """Slice 3's bench.py; psycopg2, which it imports and these tests never use, is a stub."""
    sys.modules.setdefault("psycopg2", types.ModuleType("psycopg2"))
    return stage_cd.load_bench(BENCH)


def sample_session():
    with open(SAMPLE_PROFILE) as f:
        p = json.load(f)
    return {k: p[k] for k in ("session", "ready_path", "login_tables")}


def stats_bytes(**counts):
    names = real_bench().STAT_NAMES
    return struct.pack("<16Q", *([counts.get(n, 0) for n in names] + [0] * (16 - len(names))))


# ---------------------------------------------------------------- the acceptance rules

class Rules(unittest.TestCase):
    """Each rule passes on a good case and fails when any one of its conditions fails."""

    def fails_each(self, rule, good, bad):
        self.assertTrue(rule(**good))
        for name, value in bad.items():
            with self.subTest(condition=name):
                self.assertFalse(rule(**{**good, name: value}))

    def test_a_recording_is_whole_and_no_request_went_through_the_inbound_proxy(self):
        self.fails_each(stage_cd.recording_ok,
                        {"ended": True, "ready_status": 200, "inbound": 0, "requested": 5, "pg_client": 9},
                        {"ended": False, "ready_status": 503, "inbound": 5, "requested": 0, "pg_client": 0})

    def test_a_recording_with_the_control_has_its_reads_and_its_log(self):
        good = {"wall_reads": 3, "random_calls": 0}
        base = (True, 200, 0, 5, 9)
        self.assertTrue(stage_cd.recording_ok(*base, ctl=(good, 10)))
        self.assertTrue(stage_cd.recording_ok(*base, ctl=({"wall_reads": 0, "random_calls": 2}, 10)))
        self.assertFalse(stage_cd.recording_ok(*base, ctl=({}, 10)), "stats unreadable")
        self.assertFalse(stage_cd.recording_ok(*base, ctl=({"wall_reads": 0, "random_calls": 0}, 10)), "no reads")
        self.assertFalse(stage_cd.recording_ok(*base, ctl=(good, 0)), "empty log")
        self.assertFalse(stage_cd.recording_ok(False, 200, 0, 5, 9, ctl=(good, 10)), "the base rule still holds")

    def test_a_recording_arm_got_what_the_arm_with_no_boundary_got(self):
        def rec(step, status, *cookies):
            return {"step": step, "status": status, "headers": [("Set-Cookie", f"{c}=v{i}; Path=/") for i, c in enumerate(cookies)]
                    + [("Date", step)]}
        direct = [rec("A", 200, "sid"), rec("B", 302), rec("C", 200)]
        # cookie values and other headers may differ; statuses and cookie names may not
        same = [{**rec("A", 200, "sid"), "headers": [("set-cookie", "sid=other")]}, rec("B", 302), rec("C", 200)]
        self.assertTrue(stage_cd.passed_on_ok(direct, same))
        for name, recs in (("a redirect followed", [rec("A", 200, "sid"), rec("B", 200), rec("C", 200)]),
                           ("a cookie not passed on", [rec("A", 200), rec("B", 302), rec("C", 200)]),
                           ("another cookie", [rec("A", 200, "sid", "x"), rec("B", 302), rec("C", 200)]),
                           ("a step missing", direct[:2]),
                           ("steps out of order", [direct[0], direct[2], direct[1]]),
                           ("another step with the same answer", [rec("A", 200, "sid"), rec("B", 302), rec("D", 200)])):
            with self.subTest(name=name):
                self.assertFalse(stage_cd.passed_on_ok(direct, recs))
        self.assertFalse(stage_cd.passed_on_ok([], []), "no session")

    def test_a_full_control_replay_answered_every_read_from_the_recording(self):
        good = {"wall_replayed": 2, "wall_real": 0, "wall_exhausted": 0, "random_replayed": 0, "random_real": 0,
                "random_exhausted": 0, "random_dev_opens": 0}
        for arm in ("fresh_ctl", "no_db_ctl"):
            self.assertTrue(stage_cd.replay_controlled_ok(good, arm, True))
            self.assertTrue(stage_cd.replay_controlled_ok({**good, "wall_replayed": 0, "random_replayed": 1}, arm, True))
            for bad in ({"wall_replayed": 0}, {"random_dev_opens": 1}, {"random_exhausted": 8}, {"random_exhausted": 1},
                        {"wall_real": 1}, {"random_real": 16}, {"wall_exhausted": stage_cd.CLOCK_PAST_END_BOUND + 1}):
                with self.subTest(arm=arm, bad=bad):
                    self.assertFalse(stage_cd.replay_controlled_ok({**good, **bad}, arm, True))
            self.assertFalse(stage_cd.replay_controlled_ok({}, arm, True))

    def test_a_full_control_replay_with_up_to_two_clock_reads_past_its_recording_passes_and_a_third_fails(self):
        # a runtime timer on real time (Node's HTTP Date header) moves a session's clock
        # reads by one or two; past the bound the control is lost
        self.assertEqual(stage_cd.CLOCK_PAST_END_BOUND, 2)
        good = {"wall_replayed": 181, "wall_real": 0, "wall_exhausted": 0, "random_replayed": 592, "random_real": 0,
                "random_exhausted": 0, "random_dev_opens": 0}
        for arm in ("fresh_ctl", "no_db_ctl"):
            for past, ok in ((1, True), (2, True), (3, False)):
                with self.subTest(arm=arm, past=past):
                    self.assertEqual(stage_cd.replay_controlled_ok({**good, "wall_exhausted": past}, arm, True), ok)
            self.assertFalse(stage_cd.replay_controlled_ok({**good, "wall_exhausted": 1, "random_exhausted": 1}, arm, True),
                             "random past the end fails whatever the clock did")

    def test_the_clock_alignment_counts_reads_past_the_end_and_recorded_reads_left_unused(self):
        st = {"wall_replayed": 179, "wall_exhausted": 0}
        self.assertEqual(stage_cd.clock_alignment(st, 181), {"past_end": 0, "unused": 2})
        self.assertEqual(stage_cd.clock_alignment({**st, "wall_replayed": 181, "wall_exhausted": 1}, 181),
                         {"past_end": 1, "unused": 0})
        self.assertEqual(stage_cd.clock_alignment({**st, "wall_replayed": 181}, 181), {"past_end": 0, "unused": 0})
        self.assertIsNone(stage_cd.clock_alignment({}, 181), "no counts written")
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "ctl.log")
            with open(path, "wb") as f:
                f.write(b"W 1764000000 1\nR 00ff\nW 1764000000 2\nR 01\nW 1764000001 0\n")
            self.assertEqual(stage_cd.log_wall_reads(path), 3, "clock lines only, random lines left out")

    def test_a_canary_is_held_to_no_real_read_of_the_source_it_still_controls(self):
        # the clock canary reads the real clock (wall_real) and must replay every random read
        clock = {"wall_replayed": 0, "wall_real": 9, "wall_exhausted": 0, "random_replayed": 4, "random_real": 0,
                 "random_exhausted": 0, "random_dev_opens": 0}
        self.assertTrue(stage_cd.replay_controlled_ok(clock, "canary_clock", True))
        self.assertFalse(stage_cd.replay_controlled_ok({**clock, "random_real": 1}, "canary_clock", True))
        self.assertTrue(stage_cd.replay_controlled_ok({**clock, "random_exhausted": 1}, "canary_clock", True),
                        "a canary's read past the end is reported, not judged")
        self.assertFalse(stage_cd.replay_controlled_ok(clock, "fresh_ctl", True),
                         "with full control, a real clock read fails")
        rnd = {**clock, "wall_replayed": 9, "wall_real": 0, "random_replayed": 0, "random_real": 4}
        self.assertTrue(stage_cd.replay_controlled_ok(rnd, "canary_random", True))
        self.assertFalse(stage_cd.replay_controlled_ok({**rnd, "wall_real": 1}, "canary_random", True))
        self.assertTrue(stage_cd.replay_controlled_ok({**rnd, "wall_exhausted": 1}, "canary_random", True))

    def test_a_clock_canary_whose_application_reads_no_random_passes(self):
        # no random read at all, so none replayed: not a real read of the source it controls
        clock = {"wall_replayed": 0, "wall_real": 9, "wall_exhausted": 0, "random_replayed": 0, "random_real": 0,
                 "random_exhausted": 0, "random_dev_opens": 0}
        self.assertTrue(stage_cd.replay_controlled_ok(clock, "canary_clock", True))
        self.assertFalse(stage_cd.replay_controlled_ok({**clock, "wall_real": 0}, "fresh_ctl", True),
                         "a full-control replay that answered nothing from the recording still fails")

    def test_a_random_canary_that_opens_the_random_devices_passes_and_a_clock_canary_that_does_fails(self):
        # an open of the random devices is a real read of the random source: allowed where
        # the random source is left real, a failure where it is controlled
        rnd = {"wall_replayed": 9, "wall_real": 0, "wall_exhausted": 0, "random_replayed": 0, "random_real": 4,
               "random_exhausted": 0, "random_dev_opens": 1}
        self.assertTrue(stage_cd.replay_controlled_ok(rnd, "canary_random", True))
        clock = {**rnd, "wall_replayed": 0, "wall_real": 9, "random_replayed": 4, "random_real": 0}
        self.assertFalse(stage_cd.replay_controlled_ok(clock, "canary_clock", True))

    def test_a_replay_that_did_not_serve_every_step_fails(self):
        ref = [{"step": "A"}, {"step": "B"}]
        self.assertTrue(stage_cd.served_ok(ref, ref))
        for name, steps in (("none reached", []), ("the login only", ref[:1])):
            with self.subTest(case=name):
                self.assertFalse(stage_cd.served_ok(ref, steps))
        self.assertFalse(stage_cd.served_ok([], []), "no reference session")
        good = {"wall_replayed": 2, "wall_real": 0, "wall_exhausted": 0, "random_replayed": 4, "random_real": 0,
                "random_exhausted": 0, "random_dev_opens": 0}
        for arm in ("fresh_ctl", "no_db_ctl", "canary_clock", "canary_random"):
            with self.subTest(arm=arm):
                self.assertFalse(stage_cd.replay_controlled_ok(good, arm, False))
        for arm, counter in stage_cd.CANARY_COUNTER.items():
            with self.subTest(arm=arm):
                self.assertFalse(stage_cd.canary_ok(arm, {counter: 1}, False))

    def test_a_canary_left_its_source_real(self):
        for arm, counter in stage_cd.CANARY_COUNTER.items():
            with self.subTest(arm=arm):
                self.assertTrue(stage_cd.canary_ok(arm, {counter: 1}, True))
                self.assertFalse(stage_cd.canary_ok(arm, {counter: 0}, True))
                self.assertFalse(stage_cd.canary_ok(arm, {}, True))
        # each canary reads its own source's counter, not the other one's
        self.assertFalse(stage_cd.canary_ok("canary_clock", {"random_real": 5, "wall_real": 0}, True))
        self.assertFalse(stage_cd.canary_ok("canary_random", {"wall_real": 5, "random_real": 0}, True))

    def test_the_comparison_notices_a_real_clock(self):
        self.assertTrue(stage_cd.clock_canary_noticed(28, 12))
        self.assertFalse(stage_cd.clock_canary_noticed(12, 12), "a real clock that changes nothing proves nothing")
        self.assertFalse(stage_cd.clock_canary_noticed(11, 12))
        self.assertFalse(stage_cd.clock_canary_noticed(None, 12), "the canary did not run")
        self.assertFalse(stage_cd.clock_canary_noticed(28, None), "the full control did not run")

    def test_the_control_ran_in_one_process(self):
        def watch(pids, error=None, overflow=False):
            return types.SimpleNamespace(pids=set(pids), error=error, overflow=overflow)
        self.assertTrue(stage_cd.control_one_process_ok(watch([41])))
        for name, w in (("npm start: npm and the server", watch([41, 57])), ("no process loaded it", watch([])),
                        ("the watch could not run", watch([41], error=OSError(38, "fanotify_init"))),
                        ("events were lost", watch([41], overflow=True))):
            with self.subTest(name=name):
                self.assertFalse(stage_cd.control_one_process_ok(w))

    def test_a_replay_with_no_database_ran_with_none(self):
        good = {"sstats": {"threads_left": 0, "connections": 2}, "nodb": {"pg_listening": 0, "postgres_running": 0}}
        self.assertTrue(stage_cd.no_database_ok(**good))
        for bad in ({"sstats": None}, {"nodb": None},
                    {"sstats": {"threads_left": 1, "connections": 2}},
                    {"sstats": {"threads_left": 0, "connections": 0}},
                    {"nodb": {"pg_listening": 1, "postgres_running": 0}},
                    {"nodb": {"pg_listening": 0, "postgres_running": 1}}):
            with self.subTest(bad=bad):
                self.assertFalse(stage_cd.no_database_ok(**{**good, **bad}))

    def test_every_planned_replay_finished(self):
        self.assertTrue(stage_cd.replays_complete(12, 12))
        self.assertFalse(stage_cd.replays_complete(12, 6))
        self.assertFalse(stage_cd.replays_complete(0, 0))

    def test_a_page_loads_live(self):
        good = {"title": "T", "body_chars": 4, "login_ok": 1, "off_target": 0}
        self.assertTrue(stage_cd.page_ok(good))
        for bad in ({"title": ""}, {"body_chars": 0}, {"login_ok": 0}, {"off_target": 1}, {"off_target": None}):
            with self.subTest(bad=bad):
                self.assertFalse(stage_cd.page_ok({**good, **bad}))
        self.assertFalse(stage_cd.page_ok({}), "a page discover did not report")

    def test_the_pages_load_live(self):
        self.fails_each(stage_cd.pages_ok, {"rc": 0, "pages": 2, "failing": 0, "unresolved": 0},
                        {"rc": None, "pages": 0, "failing": 1, "unresolved": 1})
        self.assertFalse(stage_cd.pages_ok(1, 2, 0, 0))

    def test_every_page_has_a_recording(self):
        rec = {"pages": {"A": {"chosen": ["r1"]}, "B": {"chosen": ["r1", "r2"]}}}
        self.assertTrue(stage_cd.recordings_made_ok(0, ["A", "B"], rec))
        self.assertFalse(stage_cd.recordings_made_ok(1, ["A", "B"], rec))
        self.assertFalse(stage_cd.recordings_made_ok(0, [], rec))
        self.assertFalse(stage_cd.recordings_made_ok(0, ["A", "B", "C"], rec))
        self.assertFalse(stage_cd.recordings_made_ok(0, ["A"], {"pages": {"A": {"chosen": []}}}))
        self.assertFalse(stage_cd.recordings_made_ok(0, ["A"], None))

    def test_the_tryout_settles(self):
        self.assertTrue(stage_cd.tryout_ok(0, False))
        self.assertFalse(stage_cd.tryout_ok(0, True))
        self.assertFalse(stage_cd.tryout_ok(1, False))
        self.assertFalse(stage_cd.tryout_ok(None, False))

    def test_every_long_cell_ran_every_run(self):
        self.fails_each(stage_cd.runs_complete, {"rc": 0, "cells": 4, "expected": 4, "short": 0},
                        {"rc": 1, "cells": 3, "expected": None, "short": 1})
        self.assertFalse(stage_cd.runs_complete(0, 0, 0, 0))


class Comparison(unittest.TestCase):
    def rec(self, step, status=200, headers=(), body=b"x"):
        return {"step": step, "status": status, "headers": list(headers), "body": body}

    def test_the_proxys_own_headers_are_left_out(self):
        a = self.rec("A", headers=[("Connection", "close"), ("Content-Length", "1"), ("Date", "d1")])
        b = self.rec("A", headers=[("connection", "keep-alive"), ("Transfer-Encoding", "chunked"), ("Date", "d1")])
        (s,) = stage_cd.compare_session([a], [b], [[]])
        self.assertEqual((s["identical"], s["units"]), (1, 0))

    def test_every_kind_of_difference_counts_and_breaks_identical(self):
        ref = self.rec("A", headers=[("Date", "d1"), ("X-Other", "1")], body=b'{"t": 1, "u": 1}')
        cases = {"status": self.rec("A", status=500, headers=ref["headers"], body=ref["body"]),
                 "listed header": self.rec("A", headers=[("Date", "d2"), ("X-Other", "1")], body=ref["body"]),
                 "other header": self.rec("A", headers=[("Date", "d1")], body=ref["body"]),
                 "declared part": self.rec("A", headers=ref["headers"], body=b'{"t": 2, "u": 1}'),
                 "unexplained": self.rec("A", headers=ref["headers"], body=b'{"t": 1, "u": 2}')}
        for name, got in cases.items():
            with self.subTest(difference=name):
                (s,) = stage_cd.compare_session([ref], [got], [[{"json": "t"}]])
                self.assertEqual(s["identical"], 0)
                self.assertGreater(s["units"], 0)

    def test_a_step_the_replay_did_not_reach_is_left_out_not_counted_as_a_difference(self):
        ref = [self.rec("A"), self.rec("B")]
        out = stage_cd.compare_session(ref, [self.rec("A")], [[], []])
        self.assertEqual([(s["step"], s["identical"], s["units"]) for s in out], [("A", 1, 0)])
        self.assertFalse(stage_cd.served_ok(ref, out))
        # a replay whose steps came back out of place is not matched by position alone
        self.assertEqual(stage_cd.compare_session(ref, [self.rec("B"), self.rec("A")], [[], []]), [])


# ---------------------------------------------------------------- the stand-in

def startup(payload=b"\x00\x03\x00\x00user\x00app\x00\x00"):
    return struct.pack("!I", len(payload) + 4) + payload


def typed(t, payload):
    return t + struct.pack("!I", len(payload) + 4) + payload


def entry(conn, d, typ, payload):
    return {"conn": conn, "dir": d, "type": typ, "payload": base64.b64encode(payload).decode()}


class Standin(unittest.TestCase):
    """The stand-in answers each connection from the recorded one it follows."""

    def start(self, entries):
        root = tempfile.mkdtemp(prefix="mf-standin-test.")
        self.addCleanup(shutil.rmtree, root)
        path = os.path.join(root, "pg.jsonl")
        with open(path, "w") as f:
            for e in entries:
                f.write(json.dumps(e) + "\n")
        s = pg_standin.Standin(pg_standin.load(path), 0).start()
        self.addCleanup(s.stop, 2)
        return s

    def connect(self, s):
        c = socket.create_connection(s.sock.getsockname(), timeout=5)
        self.addCleanup(c.close)
        return c

    def read_all(self, c):
        out = b""
        while True:
            chunk = c.recv(4096)
            if not chunk:
                return out
            out += chunk

    def test_a_connection_gets_the_recorded_answers_and_ends_after_the_recording(self):
        body = startup()[4:]
        s = self.start([entry(1, "C", "startup", body), entry(1, "S", "R", b"\x00\x00\x00\x00"), entry(1, "S", "Z", b"I"),
                        entry(1, "C", "Q", b"select 1\x00"), entry(1, "S", "Z", b"I")])
        c = self.connect(s)
        c.sendall(startup())
        want = typed(b"R", b"\x00\x00\x00\x00") + typed(b"Z", b"I")
        got = b""
        while len(got) < len(want):
            got += c.recv(4096)
        self.assertEqual(got, want)
        c.sendall(typed(b"Q", b"select 2\x00"))  # differs from the recording, answered all the same
        c.sendall(typed(b"Q", b"select 3\x00"))  # past the recording's end: the connection closes
        self.assertEqual(self.read_all(c), typed(b"Z", b"I"))
        st = s.stop(2)
        self.assertEqual({k: st[k] for k in ("connections", "client_identical", "client_differing", "client_beyond",
                                             "server_sent", "threads_left")},
                         {"connections": 1, "client_identical": 1, "client_differing": 1, "client_beyond": 1,
                          "server_sent": 3, "threads_left": 0})

    def test_the_ssl_request_is_answered_and_the_startup_after_it_is_untyped(self):
        ssl = struct.pack("!I", 80877103)
        s = self.start([entry(1, "C", "startup", ssl), entry(1, "S", "ssl-reply", b"N"),
                        entry(1, "C", "startup", startup()[4:]), entry(1, "S", "Z", b"I")])
        c = self.connect(s)
        c.sendall(struct.pack("!I", 8) + ssl)
        self.assertEqual(c.recv(1), b"N")
        c.sendall(startup())
        got = b""
        while len(got) < 6:
            got += c.recv(4096)
        self.assertEqual(got, typed(b"Z", b"I"))
        c.close()
        st = s.stop(2)
        self.assertEqual((st["client_identical"], st["client_differing"]), (2, 0))

    def test_a_connection_follows_the_recorded_one_with_its_first_message(self):
        one, two = startup(b"\x00\x03\x00\x00user\x00a\x00\x00"), startup(b"\x00\x03\x00\x00user\x00b\x00\x00")
        s = self.start([entry(1, "C", "startup", one[4:]), entry(1, "S", "Z", b"1"),
                        entry(2, "C", "startup", two[4:]), entry(2, "S", "Z", b"2")])
        c = self.connect(s)
        c.sendall(two)
        self.assertEqual(c.recv(6), typed(b"Z", b"2"))

    def test_a_connection_with_no_recorded_one_left_is_closed_and_counted(self):
        s = self.start([entry(1, "C", "startup", startup()[4:]), entry(1, "S", "Z", b"I")])
        first, second = self.connect(s), self.connect(s)
        first.sendall(startup())
        self.assertEqual(first.recv(6), typed(b"Z", b"I"))
        second.sendall(startup())
        self.assertEqual(self.read_all(second), b"")
        st = s.stop(2)
        self.assertEqual((st["connections"], st["connections_unmatched"], st["threads_left"]), (2, 1, 0))

    def test_stop_ends_a_connection_that_is_still_open(self):
        s = self.start([entry(1, "C", "startup", startup()[4:]), entry(1, "S", "Z", b"I"),
                        entry(1, "C", "Q", b"x\x00"), entry(1, "S", "Z", b"I")])
        c = self.connect(s)
        c.sendall(startup())
        self.assertEqual(c.recv(6), typed(b"Z", b"I"))
        t0 = time.monotonic()
        st = s.stop(5)  # the stand-in's thread waits for the client's next message
        self.assertEqual(st["threads_left"], 0)
        self.assertLess(time.monotonic() - t0, 3)
        with self.assertRaises(OSError):
            socket.create_connection(s.sock.getsockname() if s.sock.fileno() >= 0 else ("127.0.0.1", 1), timeout=1)


# ---------------------------------------------------------------- stages: fixtures

class Fakes(ts.Machine):
    """A stage over a scratch folder, with stand-ins for what the VM runs."""

    def setUp(self):
        super().setUp()
        self.secrets = os.path.join(self.root, "secrets")
        os.makedirs(self.secrets)
        self.env = {}
        self.fail_start = False
        self.pids = [41]  # the processes the control watch sees on each server start
        self.events = []
        self.sessions = []
        self.alter = None  # alter(recs, pgport): changes a session's records
        self.clock_matters = True
        self.stats_extra = {}  # counts the fake server adds to a replay's stats
        for p in (mock.patch.object(stage_cd, "app_ids", lambda: (os.getuid(), os.getgid())),
                  mock.patch.object(stage_cd, "ControlWatch", lambda path=None: FakeWatch(self)),
                  mock.patch.object(stage_cd, "D_CONFIG", os.path.join(self.secrets, "stage-d.json")),
                  mock.patch.object(stage_cd, "P_PG", 0),
                  mock.patch.object(mf, "write_counters", lambda pg: {}),
                  mock.patch.object(mf, "settle", lambda: None),
                  mock.patch.object(mf, "note", lambda msg: None)):
            p.start()
            self.addCleanup(p.stop)

    def stage(self, cls, mode="quick"):
        prof = ts.make_profile(self.root, **sample_session())
        st = cls(prof, mode, "r1")
        for d in (st.out, st.private, st.bulk, os.path.join(prof.app_root, "golden")):
            os.makedirs(d, exist_ok=True)
        st.creds = dict(CREDS)
        st.pg = mock.Mock()
        st.reset = lambda cold, pg_source=None: None
        st.after_run = lambda where, written: 0
        st.new_server = lambda **kw: self.server(st, **kw)
        self.addCleanup(st.cleanup)
        return st

    def server(self, st, port=None, pgport=None, extra_env=None):
        st.server = FakeServer(self, st, port, extra_env)
        self.pgport = pgport
        return st.server

    def bench(self):
        b = real_bench()

        def wait_listen(port, proc, timeout):
            # the fake boundary writes "ready" once it waits for its TERM
            t0 = time.monotonic()
            while not os.path.exists(os.path.join(proc.args[-1], "ready")):
                if proc.poll() is not None or time.monotonic() - t0 > timeout:
                    raise RuntimeError("fake boundary did not start")
                REAL_SLEEP(0.01)
        return types.SimpleNamespace(read_stats=b.read_stats, pg_messages=b.pg_messages,
                                     sym_diff_by_type=b.sym_diff_by_type, TEARDOWN=b.TEARDOWN,
                                     listening=lambda port: False, wait_listen=wait_listen)

    def session(self, profile, base_url, creds):
        """The session's records: identical on every run with full control; the clock
        changes a declared body part, the random source a listed header."""
        env = self.env
        self.sessions.append((profile, base_url))
        controlled = "CTL_MODE" in env
        clock = 1 if controlled and (env.get("CTL_CLOCK") != "pass" or not self.clock_matters) else 2
        date = "d1" if controlled and env.get("CTL_RANDOM") != "pass" else "d2"
        if not controlled:
            clock, date = 3, "d3"
        replay = env.get("CTL_MODE") == "replay" or (not controlled and self.replaying)
        recs = []
        for i in range(1 + len(profile["session"]["steps"])):
            body = json.dumps({"computedAt": clock, "requestId": clock, "token": clock, "gadgets": []}).encode()
            hdrs = [("Date", date), ("Connection", "keep-alive" if replay else "close"),
                    ("Content-Length", str(len(body)))]
            recs.append({"step": "ABCDEFG"[i], "status": 200, "ms": 4.0 + i, "t_end": 0.0, "headers": hdrs, "body": body,
                         "expect_status": 200, "expect_items": None, "items": None, "bytes": len(body), "sha256": ""})
        if self.alter:
            self.alter(recs, self.pgport)
        return recs


class FakeWatch(stage_cd.ControlWatch):
    """The control watch, seeing the test's processes; it notes when it starts, so that
    a test can see that it runs before the server starts."""

    def __init__(self, t):
        super().__init__("/nonexistent")
        self.t = t

    def start(self):
        self.t.events.append("watch")
        self.pids = set(self.t.pids)
        return self

    def stop(self):
        return self


class FakeServer:
    """The application's server: writes the control's counts and log as the preload
    would, and opens one connection to a running stand-in, as the application's pool
    would."""

    def __init__(self, t, st, port, env):
        self.t, self.st, self.env = t, st, env or {}
        self.base_url = f"http://127.0.0.1:{port or 3000}"
        self.proc = mock.Mock()
        self.proc.poll.return_value = None
        self.stopped = False

    def start(self):
        if self.t.fail_start:
            raise RuntimeError("the server did not start")
        self.t.env = self.env
        self.t.events.append("server")
        env = self.env
        if env.get("CTL_MODE") == "record":
            with open(env["CTL_STATS"], "wb") as f:
                f.write(stats_bytes(wall_reads=10, random_calls=3))
            with open(env["CTL_LOG"], "wb") as f:
                f.write(b"W 1 0\n" * 10 + b"R 00ff\n")  # one line per clock read, as the library writes
        elif env.get("CTL_MODE") == "replay":
            clock, rnd = env.get("CTL_CLOCK") == "pass", env.get("CTL_RANDOM") == "pass"
            with open(env["CTL_STATS"], "wb") as f:
                f.write(stats_bytes(**{"wall_reads": 10, "wall_replayed": 0 if clock else 10, "wall_real": 10 if clock else 0,
                                       "random_calls": 3, "random_replayed": 0 if rnd else 3,
                                       "random_real": 3 if rnd else 0, **self.t.stats_extra}))
        for s in self.st.standins:
            c = socket.create_connection(s.sock.getsockname(), timeout=5)
            c.sendall(startup())
            c.recv(64)
            c.close()

    def wait_ready(self, path):
        pass

    def stop(self):
        self.stopped = True


FAKE_BOUNDARY = """
import base64, json, os, signal, sys, time
args = sys.argv[1:]
d = args[-1]
pg = [{"conn": 1, "dir": "C", "type": "startup", "payload": "%s"},
      {"conn": 1, "dir": "S", "type": "Z", "payload": "SQ=="}]
def done(*_):
    with open(os.path.join(d, "pg.jsonl"), "w") as f:
        f.write("".join(json.dumps(e) + "\\n" for e in pg))
    if args[0] == "record" and os.environ["FAKE_INBOUND"] != "0":
        with open(os.path.join(d, "inbound.jsonl"), "w") as f:
            f.write("{}\\n" * int(os.environ["FAKE_INBOUND"]))
    sys.exit(0)
signal.signal(signal.SIGTERM, done)
open(os.path.join(d, "ready"), "w").close()
while True:
    time.sleep(1)
""" % base64.b64encode(startup()[4:]).decode()

FAKE_NODE = """
import json, os, sys
fake = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake.json")))
cfg = json.load(open(sys.argv[1]))
cmd, rest = sys.argv[2], sys.argv[3:]
letters = [p["letter"] for p in cfg["pages"]]
logins = int(cmd == "discover" and any(p.get("target") for p in cfg["pages"]))  # the stage's one browser login
with open(cfg["login_log"], "a") as f:
    for _ in range(logins):
        f.write(json.dumps({"cmd": cmd, "visit": -1, "t": 1000, "status": 200}) + "\\n")
if cmd == "discover":
    json.dump([{"letter": x, "title": "Page", "body_chars": 40, "login_ok": 1, "off_target": 0, "password_fields": 0}
               for x in letters], open(rest[0], "w"))
elif cmd == "record":
    if "record_failed" in fake:
        open(cfg["record_failed"], "w").write(fake["record_failed"])
    har = rest[0]
    for x in letters:
        os.makedirs(os.path.join(har, x), exist_ok=True)
        open(os.path.join(har, x, "r1.har"), "w").write("{}")
    json.dump({"visits": cfg["visits"], "pages": {x: {"visits": cfg["visits"], "orders": [{"rec": "r1", "visits": [0]}],
              "chosen": ["r1"], "classes": {"none": cfg["visits"] - 1, "R": 1}} for x in letters},
               "icons": {x: {"full": [{"rec": "r1", "before_target": 1, "total": 1, "other_type": 1}],
                             "shell": [{"visit": 1, "before_target": 0, "total": 0, "other_type": 0}]} for x in letters}},
              open(os.path.join(har, "recordings.json"), "w"))
elif cmd == "run":
    if rest[0] == "tryout" and fake.get("stop"):
        open(rest[rest.index("--stop-out") + 1], "w").write("stop")
elif cmd == "table":
    stats = {s: {"first": fake["runs"], "largest": fake["runs"], "distinct": 1} for s in ("shot", "dom", "requests", "console", "all")}
    cells = []
    # beside the real cells: one of an unknown page, of an unknown mode and of an unknown class
    for x in letters + ["Z"]:
        for mode, rec, cls in ((fake["modes"][0], None, None), (fake["modes"][-1], "r1", "R"),
                               *(((fake["modes"][0], "r2", "Q"), ("zz", None, None)) if x == letters[0] else ())):
            cells.append({"page": x, "mode": mode, "rec": rec, "class": cls, "runs": fake["runs"], "failed": 1,
                          "kinds": {"passed": fake["runs"] - 1, "stall": 1}, "stats": stats, "off_target": 0,
                          "icons": {"runs": fake["runs"], "answered": 1 if rec else 0, "with": 1 if rec else 0,
                                    "max": 1 if rec else 0, "fulfil_failed": 0,
                                    "matched": {"13": 1} if rec else {}, "passed": {"3": 1} if rec else {}}})
    json.dump({"modes": fake["modes"], "pages": letters, "cells": cells, "expected_cells": 2 * len(letters),
               "tryout": {"cells": 2 * len(letters), "left_out": 0, "stops": 0, "tried_twice": 1,
                          "verdicts": {"passed": 2 * len(letters) - 1, "stalled": 1},
                          "kinds": {"passed": 5, "stall": 1, "unrecorded": 1, "fulfil": 1, "error": 1, "odd": 1},
                          "groups": [{"page": x, "mode": fake["modes"][0], "cells": 1, "left_out": 0, "stops": 1,
                                      "verdicts": {"stalled": 1}, "kinds": {"stall": 2},
                                      "failures": [{"cause": 1, "net": 0, "type": 13, "part": 0, "icon": 1, "tries": 2}],
                                      "icons": {"runs": 4, "answered": 3, "with": 2, "max": 2, "fulfil_failed": 1,
                                                "matched": {"13": 3}, "passed": {}}}
                                     for x in letters + ["Z"]]}},
              open(rest[3], "w"))
sys.exit(fake.get("exit", {}).get(cmd, 0))
"""

# slice 4's mode keys (lib.js MODE_LIST), each of which can reach the summary
MODE_KEYS = ["1", "2", "2o", "2ot", "3h", "3", "1s", "2os", "3s", "4v", "4f", "4", "5", "5h"]


def write_script(root, name, text):
    path = os.path.join(root, name)
    with open(path, "w") as f:
        f.write(f"#!{sys.executable} -I\n" + text)
    os.chmod(path, 0o755)
    return path


class StageCFlow(Fakes):
    def setUp(self):
        super().setUp()
        self.replaying = False
        for p in (mock.patch.object(stage_cd, "BOUNDARY", write_script(self.root, "boundary", FAKE_BOUNDARY)),
                  mock.patch.object(stage_cd.session_http, "run_session", self.session),
                  mock.patch.dict(os.environ, {"FAKE_INBOUND": "0"}),
                  mock.patch.object(stage_cd.time, "sleep", lambda s: None),
                  mock.patch.object(mf, "run", self.machine_run)):
            p.start()
            self.addCleanup(p.stop)
        self.st = self.stage(stage_cd.StageC)
        self.st.bench = self.bench()
        self.st.wait_ready_once = lambda srv: (1, 200)

    @staticmethod
    def machine_run(cmd, check=True, capture=False, **k):
        if cmd[0] == "pgrep":  # no database process runs
            return types.SimpleNamespace(returncode=1, stdout="", stderr="")
        return ts.fake_run(cmd, check, capture, **k)

    def run_stage(self):
        self.st.phase_record()
        self.replaying = True
        self.st.phase_replay()

    def test_a_good_run_passes_every_check_and_the_summary_reads_its_samples(self):
        self.run_stage()
        st = self.st
        failed = [c for c in st.checks if not c["ok"]]
        self.assertEqual(failed, [])
        counts = {cid: sum(1 for c in st.checks if c["check"] == cid) for cid in st.CHECK_IDS}
        # two recordings; per recording two arms through the boundary, one of them with the
        # control, and four replays with the control, two of them canaries
        self.assertEqual({k: n for k, n in counts.items() if n and k != "session_steps"},
                         {"recording_complete": 4, "recording_passed_on": 4, "control_one_process": 2 + 8,
                          "replay_served": 8, "replay_controlled": 8, "canaries_live": 4, "clock_canary_noticed": 2,
                          "replay_no_database": 4, "runs_complete": 1})
        # every session, recorded or replayed, went to the application itself with the
        # profile unchanged, so its requests are the same bytes in every arm
        self.assertEqual(len(self.sessions), 6 + 12)
        self.assertEqual({(id(p), u) for p, u in self.sessions}, {(id(st.prof.p), f"http://127.0.0.1:{stage_cd.P_APP}")})
        # the watch starts before each server it watches
        self.assertEqual(self.events.count("watch"), 10)
        self.assertEqual([i for i, e in enumerate(self.events) if e == "watch" and self.events[i + 1] != "server"], [])
        # the arms take turns at going first
        order = [s["arm"] for s in st.samples if s["kind"] == "recording"]
        self.assertEqual(order, ["direct", "record", "record_ctl", "record", "record_ctl", "direct"])
        identical = {}
        for s in st.samples:
            if s["kind"] == "replay":
                identical[s["arm"]] = identical.get(s["arm"], 0) + s["identical"]
        self.assertEqual(identical, {"fresh": 0, "fresh_ctl": 10, "canary_clock": 0, "canary_random": 0, "no_db": 0,
                                     "no_db_ctl": 10})
        summary = stage_cd.summary_c(st.samples, st.checks, "quick")
        self.assertIn("| fresh ctl | 2 | 2 | 10 of 10 | 0 |", summary)
        self.assertIn("| fresh ctl | 0 of 2 | 0 | 0 |", summary, "replays in line with their clock recording")
        self.assertNotIn("| canary clock | 0 of 2", summary, "no clock alignment figure for a canary")
        self.assertEqual(sorted({s["arm"] for s in st.samples if s["kind"] == "replay" and "clock_unused" in s}),
                         ["fresh_ctl", "no_db_ctl"], "a canary leaves a source real, so it has no alignment figure")

    def test_a_recording_the_boundary_did_not_write_on_its_term_fails(self):
        self.st.end_proc = lambda p, timeout=30.0: (stage_cd.end_process(p, timeout), False)[1]
        self.st.phase_record()
        rc = [c["ok"] for c in self.st.checks if c["check"] == "recording_complete"]
        self.assertEqual(rc, [False] * 4)
        self.assertEqual(self.st.recordings, {})

    def test_a_replay_with_no_recording_is_not_finished(self):
        self.st.phase_record()
        del self.st.recordings[2]
        self.replaying = True
        self.st.phase_replay()
        (c,) = [c for c in self.st.checks if c["check"] == "runs_complete"]
        self.assertEqual((c["ok"], c["planned"], c["finished"]), (False, 12, 6))

    def test_a_canary_that_is_not_real_fails(self):
        self.st.phase_record()
        self.replaying = True
        with mock.patch.object(stage_cd, "REPLAY_ARMS", (("canary_clock", True, {}),)):
            self.st.phase_replay()
        self.assertEqual([c["ok"] for c in self.st.checks if c["check"] == "canaries_live"], [False, False])

    def test_a_request_through_the_boundarys_inbound_proxy_fails_the_recording(self):
        os.environ["FAKE_INBOUND"] = "1"
        self.st.phase_record()
        self.assertEqual([c["ok"] for c in self.st.checks if c["check"] == "recording_complete"], [False] * 4)
        self.assertEqual(self.st.recordings, {})

    def test_a_control_in_more_than_one_process_gives_no_recording(self):
        # npm start: npm loads the library, then the server it starts as its child
        self.pids = [41, 57]
        self.st.phase_record()
        self.assertEqual([(c["ok"], c["processes"]) for c in self.st.checks if c["check"] == "control_one_process"],
                         [(False, 2)] * 2)
        self.assertEqual([c["ok"] for c in self.st.checks if c["check"] == "recording_complete"], [True] * 4)
        self.assertEqual(self.st.recordings, {})

    def test_a_replay_with_the_control_in_more_than_one_process_fails(self):
        self.st.phase_record()
        self.pids = [41, 57]
        self.replaying = True
        self.st.phase_replay()
        one = [c["ok"] for c in self.st.checks if c["check"] == "control_one_process"]
        self.assertEqual(one, [True] * 2 + [False] * 8)

    def test_a_recording_arm_that_got_another_answer_than_the_direct_arm_gives_no_recording(self):
        def through_boundary(change):
            def alter(recs, pgport):
                if pgport == stage_cd.P_PG:
                    change(recs[1])
            return alter
        for name, change in (("a redirect followed", lambda r: r.update(status=302)),
                             ("a cookie not passed on", lambda r: r["headers"].append(("Set-Cookie", "sid=1")))):
            with self.subTest(name=name):
                self.st.checks.clear()
                self.st.recordings.clear()
                self.alter = through_boundary(change)
                self.st.phase_record()
                passed = [(c["arm"], c["ok"], c["steps_differing"]) for c in self.st.checks
                          if c["check"] == "recording_passed_on"]
                self.assertEqual(passed, [("record", False, 1), ("record_ctl", False, 1)] * 2)
                self.assertEqual(self.st.recordings, {})

    def test_a_full_control_replay_past_the_clock_bound_or_with_random_past_its_recording_or_a_device_open_fails(self):
        self.st.phase_record()
        self.replaying = True
        for counts in ({"wall_exhausted": stage_cd.CLOCK_PAST_END_BOUND + 1}, {"random_exhausted": 1},
                       {"random_dev_opens": 1}):
            with self.subTest(counts=counts):
                self.st.checks.clear()
                self.stats_extra = counts
                with mock.patch.object(stage_cd, "REPLAY_ARMS", (("fresh_ctl", True, {}), ("no_db_ctl", False, {}))):
                    self.st.phase_replay()
                self.assertEqual([(c["arm"], c["ok"]) for c in self.st.checks if c["check"] == "replay_controlled"],
                                 [("fresh_ctl", False), ("no_db_ctl", False)] * 2)

    def test_full_control_replays_out_of_line_with_their_clock_recording_pass_and_the_summary_gives_their_share(self):
        # recording 1's replays read one clock read past the end, recording 2's leave two
        # recorded reads unused; both are out of line, within the bound
        self.st.phase_record()
        self.replaying = True
        replay_arm = self.st.replay_arm

        def out_of_line(rep, *a):
            self.stats_extra = {"wall_exhausted": 1} if rep == 1 else {"wall_replayed": 8}
            return replay_arm(rep, *a)
        self.st.replay_arm = out_of_line
        with mock.patch.object(stage_cd, "REPLAY_ARMS", (("fresh_ctl", True, {}), ("no_db_ctl", False, {}))):
            self.st.phase_replay()
            summary = stage_cd.summary_c(self.st.samples, self.st.checks, "quick")
        self.assertEqual([(c["arm"], c["rec"], c["ok"]) for c in self.st.checks if c["check"] == "replay_controlled"],
                         [("fresh_ctl", 1, True), ("no_db_ctl", 1, True), ("fresh_ctl", 2, True), ("no_db_ctl", 2, True)])
        rp = [(s["arm"], s["rec"], s["clock_recorded"], s["clock_past_end"], s["clock_unused"])
              for s in self.st.samples if s["kind"] == "replay"]
        self.assertEqual(rp, [("fresh_ctl", 1, 10, 1, 0), ("no_db_ctl", 1, 10, 1, 0),
                              ("fresh_ctl", 2, 10, 0, 2), ("no_db_ctl", 2, 10, 0, 2)])
        for arm in ("fresh ctl", "no db ctl"):
            with self.subTest(arm=arm):
                self.assertIn(f"| {arm} | 2 of 2 | 1 | 2 |", summary)

    def test_a_canary_with_one_real_read_of_the_source_it_controls_fails(self):
        self.st.phase_record()
        self.replaying = True
        for arm, counts in (("canary_clock", {"random_real": 1}), ("canary_random", {"wall_real": 1})):
            with self.subTest(arm=arm):
                self.st.checks.clear()
                self.stats_extra = counts
                with mock.patch.object(stage_cd, "REPLAY_ARMS", ((arm, True, {a: c for a, _, c in stage_cd.REPLAY_ARMS}[arm]),)):
                    self.st.phase_replay()
                self.assertEqual([c["ok"] for c in self.st.checks if c["check"] == "replay_controlled"], [False] * 2)

    def test_a_canary_with_only_reads_past_its_recording_passes_and_its_summary_reports_them(self):
        self.st.phase_record()
        self.replaying = True
        self.stats_extra = {"wall_exhausted": 1, "random_exhausted": 4}
        with mock.patch.object(stage_cd, "REPLAY_ARMS", tuple(a for a in stage_cd.REPLAY_ARMS if a[0].startswith("canary"))):
            self.st.phase_replay()
        self.assertEqual([(c["arm"], c["ok"]) for c in self.st.checks if c["check"] == "replay_controlled"],
                         [("canary_clock", True), ("canary_random", True)] * 2)
        summary = stage_cd.summary_c(self.st.samples, self.st.checks, "quick")
        self.assertIn("Canary clock: 8 random bytes past the recording's end, answered with zero bytes "
                      "(recording 1: 4, recording 2: 4).", summary)
        self.assertIn("Canary random: 2 clock reads past the recording's end, answered with the time zero "
                      "(recording 1: 1, recording 2: 1).", summary)

    def test_a_real_clock_that_changes_nothing_fails_the_clock_canary(self):
        self.st.phase_record()
        self.replaying = True
        self.clock_matters = False
        self.st.phase_replay()
        noticed = [(c["ok"], c["units_clock_real"], c["units_full_control"]) for c in self.st.checks
                   if c["check"] == "clock_canary_noticed"]
        self.assertEqual(noticed, [(False, 0, 0)] * 2)

    def test_a_missing_clock_canary_fails_its_check(self):
        self.st.phase_record()
        self.replaying = True
        with mock.patch.object(stage_cd, "REPLAY_ARMS", (("fresh_ctl", True, {}),)):
            self.st.phase_replay()
        noticed = [(c["ok"], c["units_clock_real"]) for c in self.st.checks if c["check"] == "clock_canary_noticed"]
        self.assertEqual(noticed, [(False, -1)] * 2)

    def test_an_application_that_dies_on_its_first_request_fails_its_replay_and_is_compared_with_nothing(self):
        # In the clock canary's replay the application starts, reads its random bytes from
        # the recording and the real clock, then dies on the first request.
        session = self.session

        def dies_in_the_clock_canary(profile, base_url, creds):
            if self.env.get("CTL_MODE") == "replay" and self.env.get("CTL_CLOCK") == "pass":
                raise ConnectionResetError("the application died")
            return session(profile, base_url, creds)
        self.st.phase_record()
        self.replaying = True
        with mock.patch.object(stage_cd.session_http, "run_session", dies_in_the_clock_canary):
            self.st.phase_replay()
        checks = self.st.checks

        def oks(cid, arm="canary_clock"):
            return [c["ok"] for c in checks if c["check"] == cid and c.get("arm", arm) == arm]
        for cid in ("replay_served", "replay_controlled", "canaries_live", "clock_canary_noticed"):
            with self.subTest(check=cid):
                self.assertEqual(oks(cid), [False, False])
        self.assertEqual(oks("replay_served", "fresh_ctl"), [True, True], "the other arms still served")
        self.assertEqual([c["units_clock_real"] for c in checks if c["check"] == "clock_canary_noticed"], [-1, -1])
        # its missing steps are no difference: none is sampled, and its units are nought
        self.assertEqual([s for s in self.st.samples if s["kind"] == "replay_step" and s["arm"] == "canary_clock"], [])
        rp = [s for s in self.st.samples if s["kind"] == "replay" and s["arm"] == "canary_clock"]
        self.assertEqual([(s["served"], s["steps"], s["units"]) for s in rp], [(0, 0, 0)] * 2)
        summary = stage_cd.summary_c(self.st.samples, checks, "quick")
        self.assertIn("Clock control: not compared, since no recording has its replay with full control and its canary "
                      "served in full.", summary)
        self.assertIn("Random control: leaving it out adds 10 difference units (0 with it, 10 without it, over 2 "
                      "recordings).", summary, "the replays that served are still compared")

    def run_with_an_application_that_exits_at_startup_with_no_database(self, with_control):
        """A full run in which, in the replays with no database (the stand-in) and with or
        without the control, the application connects to the stand-in at startup, finds
        no database it can use and exits: it never answers."""
        self.st.phase_record()
        self.replaying = True
        ready = self.st.wait_ready_once

        def exits_with_no_database(srv):
            if self.st.standins and bool(srv.env) == with_control:
                raise RuntimeError("server exited before it listened")
            return ready(srv)
        self.st.wait_ready_once = exits_with_no_database
        self.st.phase_replay()
        return self.st.checks

    def test_a_replay_with_no_control_that_cannot_serve_is_reported_and_fails_nothing(self):
        checks = self.run_with_an_application_that_exits_at_startup_with_no_database(with_control=False)
        self.assertEqual([c for c in checks if not c["ok"]], [], "the run is accepted")
        self.assertEqual({c["arm"] for c in checks if c["check"] == "replay_served"},
                         {"fresh_ctl", "canary_clock", "canary_random", "no_db_ctl"})
        self.assertEqual([c["ok"] for c in checks if c["check"] == "replay_no_database"], [True] * 4)
        rp = [s for s in self.st.samples if s["kind"] == "replay" and s["arm"] == "no_db"]
        self.assertEqual([(s["served"], s["steps"], s["reference_steps"]) for s in rp], [(0, 0, 5)] * 2)
        summary = stage_cd.summary_c(self.st.samples, checks, "quick")
        for line in ("- no db, recording 1: served 0 of 5 steps.", "- no db, recording 2: served 0 of 5 steps.",
                     "- fresh, recording 1: served 5 of 5 steps."):
            with self.subTest(line=line):
                self.assertIn(line, summary)

    def test_a_replay_with_the_control_that_cannot_serve_fails(self):
        checks = self.run_with_an_application_that_exits_at_startup_with_no_database(with_control=True)
        failed = {(c["check"], c["arm"]) for c in checks if not c["ok"]}
        self.assertEqual(failed, {("replay_served", "no_db_ctl"), ("replay_controlled", "no_db_ctl")})
        summary = stage_cd.summary_c(self.st.samples, checks, "quick")
        self.assertIn("- no db, recording 1: served 5 of 5 steps.", summary)

    def test_a_replay_with_a_database_running_fails_the_no_database_check(self):
        self.st.phase_record()
        self.replaying = True
        self.st.bench.listening = lambda port: port == mf.PGPORT
        with mock.patch.object(stage_cd, "REPLAY_ARMS", (("no_db", False, None),)):
            self.st.phase_replay()
        self.assertEqual([c["ok"] for c in self.st.checks if c["check"] == "replay_no_database"], [False, False])

    def test_the_outputs_are_in_the_vocabulary_and_name_no_recording(self):
        self.run_stage()
        st = self.st
        with mock.patch.object(mf.StageA, "write_versions", lambda s: None):
            st.write_outputs()
        rc, out = ts.vocab_files(st.out)
        self.assertEqual(rc, 0, out)
        self.assertEqual(sorted(os.listdir(st.out)), ["checks.txt", "samples.jsonl", "summary.md"])
        # every recording and control file is in the bulk folder
        written = {os.path.relpath(os.path.join(r, f), self.root) for r, _, fs in os.walk(self.root) for f in fs
                   if f in ("pg.jsonl", "inbound.jsonl", "ctl.log", "ctl.stats")}
        self.assertTrue(written)
        self.assertEqual({w for w in written if not os.path.join(self.root, w).startswith(st.bulk + os.sep)}, set())

    def test_the_summary_variants_run_every_line_of_its_writer(self):
        self.run_stage()
        variants = [(self.st.samples, self.st.checks), ([], [])]
        self.assertEqual(missed_lines(stage_cd.summary_c, variants), [])


class StageDFlow(Fakes):
    def setUp(self):
        super().setUp()
        self.fake = {"runs": 2, "modes": MODE_KEYS, "exit": {}, "stop": False}
        node_dir = os.path.join(self.root, "node")
        os.makedirs(node_dir)
        self.node_script = write_script(node_dir, "stage_d.py", FAKE_NODE)
        self.node_calls = []
        self.node_envs = []
        for p in (mock.patch.object(stage_cd, "STAGE_D_JS", self.node_script),
                  mock.patch.object(stage_cd.session_http, "run_session", self.session),
                  mock.patch.object(stage_cd.time, "sleep", lambda s: None)):
            p.start()
            self.addCleanup(p.stop)
        self.replaying = False
        self.st = self.stage(stage_cd.StageD)
        start_proc = self.st.start_proc

        def node_as_python(cmd, logpath, env=None, cwd=None):
            if cmd[0] == "node":
                self.node_calls.append((cmd, cwd))
                self.node_envs.append(env)
                with open(os.path.join(node_dir, "fake.json"), "w") as f:
                    json.dump(self.fake, f)
                cmd = [sys.executable, "-I"] + cmd[1:]
            return start_proc(cmd, logpath, env=env, cwd=cwd)
        self.st.start_proc = node_as_python

    def run_stage(self):
        for ph in (self.st.phase_pages, self.st.phase_visits, self.st.phase_tryout, self.st.phase_long):
            ph()

    def test_a_good_run_passes_every_check_and_leaves_no_config(self):
        self.run_stage()
        st = self.st
        self.assertEqual([c for c in st.checks if not c["ok"]], [])
        self.assertEqual([c["check"] for c in st.checks if c["check"] != "session_steps"],
                         ["pages_load_live", "recordings_made", "tryout_settled", "runs_complete"])
        self.assertEqual([p["letter"] for p in st.pages], ["A", "B"])
        cells = [s for s in st.samples if s["kind"] == "cell"]
        self.assertEqual([(c["page"], c["rec"], c["rec_class"]) for c in cells],
                         [("A", "live", "live"), ("A", "r1", "R"), ("B", "live", "live"), ("B", "r1", "R")])
        # each cell's icon requests answered outside the recorded order, as stage_d.cjs's table counts them
        self.assertEqual([tuple(c["icon_" + k] for k in stage_cd.ICON_COUNTS) for c in cells],
                         [(2, 0, 0, 0, 0), (2, 1, 1, 1, 0)] * 2)
        self.assertEqual([tuple(s["icon_" + k] for k in stage_cd.ICON_COUNTS) for s in st.samples if s["kind"] == "tryout_group"],
                         [(4, 3, 2, 2, 1)] * 2)
        self.assertEqual([(s["page"], s["build"], s["number"], s["before_target"], s["total"])
                          for s in st.samples if s["kind"] == "recording_icons"],
                         [("A", "full", 1, 1, 1), ("A", "shell", 1, 0, 0), ("B", "full", 1, 1, 1), ("B", "shell", 1, 0, 0)])
        self.assertFalse(os.path.exists(stage_cd.D_CONFIG))
        self.assertTrue(st.server.stopped)
        st.pg.stop.assert_called()

    def test_stage_d_node_gets_a_temporary_folder_of_its_own_user(self):
        # node and its browsers run as the stage's own user (root on the VM), not through
        # mf.as_app_user, so their TMPDIR must be that user's: a folder of another user, 0700,
        # is one Chromium cannot make its shared memory in (stage A's browser defect).
        self.run_stage()
        self.assertTrue(self.node_calls)
        self.assertEqual({cmd[0] for cmd, _ in self.node_calls}, {"node"})
        for tmp in {e["TMPDIR"] for e in self.node_envs}:
            st = os.stat(tmp)
            self.assertEqual((st.st_uid, st.st_mode & 0o777), (os.getuid(), 0o700))

    def test_every_path_stage_d_cjs_is_given_is_in_the_bulk_folder(self):
        self.run_stage()
        self.assertEqual({c for _, c in self.node_calls}, {self.st.bulk})
        # its temporary folders, the browsers' profiles among them, are made beside the private folders, where the
        # scrub removes them
        tmp = os.path.join(os.path.dirname(os.path.dirname(self.st.bulk)), ".tmp")
        self.assertEqual({e["TMPDIR"] for e in self.node_envs}, {tmp})
        self.assertTrue(os.path.isdir(tmp))
        paths = [a for cmd, _ in self.node_calls for a in cmd[3:] if a.startswith("/")]
        self.assertTrue(paths)
        self.assertEqual([p for p in paths if not p.startswith(self.st.bulk + os.sep)], [])
        hars = [os.path.join(r, f) for r, _, fs in os.walk(self.root) for f in fs if f.endswith(".har")]
        self.assertTrue(hars)
        self.assertEqual([h for h in hars if not h.startswith(self.st.bulk + os.sep)], [])

    def test_every_command_is_followed_by_the_count_of_logins_so_far(self):
        # the stage's own HTTP login and the browser's one login in discovery, counted
        # after each command; a session file for the later commands is in the config
        self.run_stage()
        got = [(s["command"], s["attempts"], s["refused"]) for s in self.st.samples if s["kind"] == "login"]
        self.assertEqual(got, [("discover", 2, 0), ("record", 2, 0), ("tryout", 2, 0), ("long", 2, 0), ("table", 2, 0)])

    def test_a_failed_recording_names_its_page_and_visit_by_letter_and_number_only(self):
        # what the command's message would say stays in the bulk folder; the sample holds the page's letter, the
        # visits of that page recorded before the failing one, and the exit code
        def failed(written):
            self.st.samples.clear()
            self.fake["exit"] = {"record": 3}
            self.fake["record_failed"] = written
            with self.assertRaises(mf.Abort):
                self.st.phase_visits()
            return [{k: v for k, v in s.items() if k != "kind"} for s in self.st.samples
                    if s["kind"] in ("record_failed", "record_failed_request")]
        self.st.phase_pages()
        self.assertEqual(failed('{"page": "B", "visit": 1}\n'),
                         [{"page": "B", "visits_before": 1, "exit": 3, "failed_requests": 0}])
        # each failed request becomes numbers only; anything else it holds (a URL) is not echoed, and one that is
        # not numbers is counted with -1 in every field
        req = {"app": 1, "type": 9, "error": -3, "ms": 2400, "closing": 1, "leaving": 1, "url": "http://127.0.0.1:1/x"}
        self.assertEqual(failed(json.dumps({"page": "B", "visit": 1, "requests": [req, {"app": "x"}]})),
                         [{"page": "B", "visits_before": 1, "exit": 3, "failed_requests": 2},
                          {"app": 1, "type": 9, "error": -3, "ms": 2400, "at_close": 1, "leaving": 1},
                          {"app": -1, "type": -1, "error": -1, "ms": -1, "at_close": -1, "leaving": -1}])
        # more failed requests than samples are counted, and only the first ones become samples
        many = failed(json.dumps({"page": "B", "visit": 1, "requests": [req] * (stage_cd.FAILED_REQUESTS_MAX + 3)}))
        self.assertEqual((many[0]["failed_requests"], len(many)), (stage_cd.FAILED_REQUESTS_MAX + 3,
                                                                   stage_cd.FAILED_REQUESTS_MAX + 1))
        # a page that is not one of the stage's letters, or a file that is not what record writes, is not echoed
        self.assertEqual(failed('{"page": "/some/path", "visit": 0}\n'),
                         [{"page": "other", "visits_before": 0, "exit": 3, "failed_requests": 0}])
        self.assertEqual(failed('not json'), [{"page": "other", "visits_before": -1, "exit": 3, "failed_requests": 0}])
        self.assertEqual(failed('[1]'), [{"page": "other", "visits_before": -1, "exit": 3, "failed_requests": 0}])

    def test_a_recording_that_does_not_fail_names_no_visit(self):
        self.run_stage()
        self.assertEqual([s for s in self.st.samples if s["kind"] == "record_failed"], [])

    def test_a_page_that_does_not_load_stops_the_stage(self):
        self.fake["exit"] = {"discover": 1}
        with self.assertRaises(mf.Abort):
            self.st.phase_pages()
        self.assertEqual([c["ok"] for c in self.st.checks if c["check"] == "pages_load_live"], [False])

    def test_a_tryout_with_a_stopping_cell_stops_the_stage_with_its_counts(self):
        self.fake["stop"] = True
        self.st.phase_pages()
        self.st.phase_visits()
        with self.assertRaises(mf.Abort):
            self.st.phase_tryout()
        self.assertEqual([c["ok"] for c in self.st.checks if c["check"] == "tryout_settled"], [False])
        self.assertEqual(len([s for s in self.st.samples if s["kind"] == "tryout"]), 1)
        # per page and mode, with the failed tries by cause, even though the tryout stopped (the stand-in's page Z
        # is not one of the stage's pages and is left out)
        letters = [p["letter"] for p in self.st.pages]
        self.assertEqual([(s["page"], s["stops"], s["tries_stall"]) for s in self.st.samples if s["kind"] == "tryout_group"],
                         [(x, 1, 2) for x in letters])
        self.assertEqual([(s["page"], s["cause"], s["type"], s["tries"]) for s in self.st.samples if s["kind"] == "tryout_failed"],
                         [(x, 1, 13, 2) for x in letters])

    def test_a_cell_short_of_runs_fails_runs_complete(self):
        self.st.phase_pages()
        self.st.phase_visits()
        self.st.phase_tryout()
        self.st.n["runs"] = 3  # the table reports 2 runs per cell
        self.st.phase_long()
        (c,) = [c for c in self.st.checks if c["check"] == "runs_complete"]
        self.assertEqual((c["ok"], c["cells_short"]), (False, 4))

    def test_a_cell_names_its_recording_by_number_only(self):
        # a recording name that is not r<number> (a file name of the bulk folder, say)
        # never reaches a sample
        st = self.st
        st.pages = [{"letter": "A"}]
        stats = {s: {"first": 1, "largest": 1, "distinct": 1} for s in stage_cd.SIGNALS}
        cells = [{"page": "A", "mode": "1", "rec": rec, "class": None, "runs": 1, "failed": 0, "kinds": {}, "stats": stats}
                 for rec in ("r12", None, "visit-a.har", "r", "r1x")]

        def node(label, args, timeout=None):
            with open(args[-1], "w") as f:
                json.dump({"modes": ["1"], "cells": cells}, f)
            return 0
        st.node = node
        st.table()
        self.assertEqual([s["rec"] for s in st.samples if s["kind"] == "cell"], ["r12", "live", "live", "live", "live"])

    def test_a_cells_runs_off_their_target_reach_its_sample_and_a_count_that_is_not_a_number_is_minus_one(self):
        st = self.st
        st.pages = [{"letter": "A"}]
        stats = {s: {"first": 1, "largest": 1, "distinct": 1} for s in stage_cd.SIGNALS}
        cells = [{"page": "A", "mode": "1", "rec": "r1", "class": "R", "runs": 3, "failed": 2, "kinds": {"error": 2},
                  "stats": stats, **x} for x in ({"off_target": 2}, {"off_target": "a word"}, {})]

        def node(label, args, timeout=None):
            with open(args[-1], "w") as f:
                json.dump({"modes": ["1"], "cells": cells}, f)
            return 0
        st.node = node
        st.table()
        self.assertEqual([s["failed_off_target"] for s in st.samples if s["kind"] == "cell"], [2, -1, -1])

    def test_the_tryout_groups_reach_samples_as_numbers_of_known_pages_and_modes_only(self):
        st = self.st
        ok = {"cause": 1, "net": -3, "type": 8, "part": 1, "icon": 0, "match": 1, "wait": 2, "error": 3, "tries": 2}
        many = [ok] * (stage_cd.TRYOUT_FAILED_MAX + 3)
        st.tryout_groups([{"page": "A", "mode": "1", "cells": "x", "verdicts": {"passed": 1}, "kinds": {"stall": 2},
                           "icons": {"runs": 2, "answered": 1, "with": "a word", "max": 1, "fulfil_failed": 0},
                           "failures": [ok, {"cause": "a word", "tries": None}, "not a row"]},
                          {"page": "A", "mode": "zz", "failures": [ok]},       # a mode outside the table's
                          {"page": "visit-a.har", "mode": "1", "failures": [ok]},  # not a page letter
                          "not a group",
                          {"page": "B", "mode": "1", "failures": many}], ["A", "B"], ["1"])
        groups = [s for s in st.samples if s["kind"] == "tryout_group"]
        self.assertEqual([(s["page"], s["cells"], s["verdict_passed"], s["tries_stall"], s["stops"]) for s in groups],
                         [("A", -1, 1, 2, -1), ("B", -1, 0, 0, -1)])
        # the icon counts as numbers; a group with none has -1 for each
        self.assertEqual([tuple(s["icon_" + k] for k in stage_cd.ICON_COUNTS) for s in groups],
                         [(2, 1, -1, 1, 0), (-1, -1, -1, -1, -1)])
        rows = [s for s in st.samples if s["kind"] == "tryout_failed"]
        self.assertEqual(len(rows), stage_cd.TRYOUT_FAILED_MAX)
        self.assertEqual([{k: s[k] for k in ok} for s in rows[:3]],
                         [ok, {k: -1 for k in ok}, {k: -1 for k in ok}])
        self.assertEqual({s["page"] for s in rows[3:]}, {"B"})

    def test_each_recordings_and_shell_visits_icon_requests_reach_samples_as_numbers_of_known_pages_only(self):
        st = self.st
        st.pages = [{"letter": "A"}, {"letter": "B"}, {"letter": "C"}]
        many = [{"visit": 1, "before_target": 0, "total": 0, "other_type": 0}] * 250  # no cap: one row each
        st.recording_icons({"A": {"full": [{"rec": "r2", "before_target": 1, "total": 2, "other_type": 1},
                                           {"rec": "x", "total": "a word"}, "no"],
                                  "shell": [{"visit": 1, "before_target": -1, "total": -1, "other_type": 0}]},
                            "visit-a.har": {"full": [{"rec": "r1", "before_target": 1, "total": 1}]},  # not a page letter
                            "B": "not a page's counts",
                            "C": {"shell": many}})
        rows = [(s["page"], s["build"], s["number"], s["before_target"], s["total"], s["other_type"])
                for s in st.samples if s["kind"] == "recording_icons"]
        self.assertEqual(rows[:5], [("A", "full", 2, 1, 2, 1), ("A", "full", -1, -1, -1, -1), ("A", "full", -1, -1, -1, -1),
                                    ("A", "shell", 1, -1, -1, 0), ("C", "shell", 1, 0, 0, 0)])
        self.assertEqual(len(rows), 4 + 250)
        self.assertEqual({r[0] for r in rows}, {"A", "C"})

    def test_the_icon_requests_per_resource_type_reach_samples_as_numbers_and_the_summary_tables_them(self):
        st = self.st
        self.assertEqual(stage_cd.icon_types({"matched": {"13": 3, "x": 1}, "passed": {"3": "a word"}}),
                         [(1, -1, 1), (1, 13, 3), (0, 3, -1)])
        self.assertEqual(stage_cd.icon_types({"matched": "not a map"}), [])
        self.assertEqual(stage_cd.icon_types(None), [])
        st.icon_type_samples("long", "A", "1", "r2", {"matched": {"13": 2}, "passed": {"3": 1}})
        self.assertEqual([(s["set"], s["rec"], s["matched"], s["type"], s["requests"])
                          for s in st.samples if s["kind"] == "icon_type"], [("long", "r2", 1, 13, 2), ("long", "r2", 0, 3, 1)])

    def test_the_outputs_are_in_the_vocabulary(self):
        self.run_stage()
        with mock.patch.object(mf.StageA, "write_versions", lambda s: None):
            self.st.write_outputs()
        rc, out = ts.vocab_files(self.st.out)
        self.assertEqual(rc, 0, out)

    def test_the_summary_variants_run_every_line_of_its_writer(self):
        self.run_stage()
        variants = [(self.st.samples, self.st.checks), ([], [])]
        self.assertEqual(missed_lines(stage_cd.summary_d, variants, helpers=[stage_cd._icon_table, stage_cd._known_count,
                                                                             stage_cd._fields_found, stage_cd._landing_check]), [])
        text = stage_cd.summary_d(self.st.samples, self.st.checks, "quick")
        # the fake's long cell of a recording: one icon answered as type 13 (other), one of type 3 (image) passed on;
        # a tryout group: three answered as type 13, none passed on
        self.assertIn(f"| long | A | {MODE_KEYS[-1]} | r1 | 2 | 1 | 1 | 1 | 0 | 13: 1 | 3: 1 |", text)
        self.assertIn(f"| tryout | A | {MODE_KEYS[0]} | all | 4 | 3 | 2 | 2 | 1 | 13: 3 | none |", text)


class SummaryPages(unittest.TestCase):
    def test_the_pages_table_says_how_each_target_is_checked_and_shows_a_missing_count_as_unknown(self):
        # the landing check compares password fields only where discovery counted none at the target; elsewhere the
        # URL alone is checked, and a count discovery did not take (-1, missing, not a number) is unknown, not "no"
        page = lambda letter, logged_in, **k: {"kind": "page", "page": letter, "logged_in": logged_in, "body_chars": 5, **k}
        samples = [page("A", 0, off_target=0, password_fields=1), page("B", 1, off_target=0, password_fields=0),
                   page("C", 1, off_target=1, password_fields=2), page("D", 1, off_target=-1, password_fields=-1),
                   page("E", 1), page("F", 1, off_target=True, password_fields="0")]
        text = stage_cd.summary_d(samples, [], "quick")
        rows = [line.split(" | ")[:5] for line in text.splitlines() if line[:4] in ("| A ", "| B ", "| C ", "| D ", "| E ", "| F ")]
        self.assertEqual(rows, [["| A", "no", "no target", "none", "no"],
                                ["| B", "yes", "0", "URL and password field", "no"],
                                ["| C", "yes", "2", "URL only", "yes"],
                                ["| D", "yes", "unknown", "unknown", "unknown"],
                                ["| E", "yes", "unknown", "unknown", "unknown"],
                                ["| F", "yes", "unknown", "unknown", "unknown"]])
        self.assertIn("A signed-out view that keeps the target's URL and shows no password field passes either check", text)


def missed_lines(fn, variants, helpers=()):
    """Lines of fn and of the helpers it calls (and of the functions defined in them) that
    no variant runs."""
    code = fn.__code__
    codes = set(ts.code_objects(code)).union(*(ts.code_objects(h.__code__) for h in helpers))
    hit = set()

    def tracer(frame, event, arg):
        if frame.f_code not in codes:
            return None
        if event == "line":
            hit.add(frame.f_lineno)
        return tracer
    old = sys.gettrace()
    sys.settrace(tracer)
    try:
        for samples, checks in variants:
            fn(samples, checks, "quick")
    finally:
        sys.settrace(old)
    return sorted(set().union(ts.code_lines(code), *(ts.code_lines(h.__code__) for h in helpers)) - hit)


# ---------------------------------------------------------------- what each stage builds on

class RawServer:
    """An HTTP server that keeps each request's bytes as they arrived and answers every
    one with a cookie and an empty JSON body."""

    def __init__(self):
        self.sock = socket.socket()
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(8)
        self.base = f"http://127.0.0.1:{self.sock.getsockname()[1]}"
        self.got = []
        self.thread = threading.Thread(target=self.serve, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.sock.close()
        self.thread.join(5)

    def serve(self):
        while True:
            try:
                c, _ = self.sock.accept()
            except OSError:
                return
            with c:
                data = b""
                while b"\r\n\r\n" not in data:
                    data += c.recv(65536)
                head = data.split(b"\r\n\r\n", 1)[0].decode("latin-1").lower()
                length = int(next((h.split(":", 1)[1] for h in head.split("\r\n") if h.startswith("content-length:")), 0))
                while len(data.split(b"\r\n\r\n", 1)[1]) < length:
                    data += c.recv(65536)
                self.got.append(data)
                c.sendall(b"HTTP/1.1 200 OK\r\nSet-Cookie: sid=s1; Path=/\r\nContent-Length: 2\r\n"
                          b"Connection: close\r\n\r\n{}")

    def take(self):
        got, self.got = self.got, []
        return got


class Pieces(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-cd-test.")
        self.addCleanup(shutil.rmtree, self.root)

    def stage(self, cls, **extra):
        prof = ts.make_profile(self.root, **{**sample_session(), **extra})
        st = cls(prof, "quick", "r1")
        st.creds = dict(CREDS)
        return st

    def test_a_step_is_a_page_unless_it_counts_or_asks_for_json(self):
        self.assertEqual(stage_cd.step_kind({"items": {"regex": "x"}}), "page")
        self.assertEqual(stage_cd.step_kind({}), "page")
        self.assertEqual(stage_cd.step_kind({"items": {"json": "a"}}), "api")
        self.assertEqual(stage_cd.step_kind({"accept": "application/json"}), "api")

    def test_the_pages_are_the_login_and_every_page_step_with_its_captured_path(self):
        # Made-up paths: the sample's own are names the leak check keeps out of the slice.
        session = sample_session()["session"]
        session["steps"] = [{"path": "/p"},
                            {"path": "/q", "items": {"json": "rows", "expect": 5}, "capture": {"ROW_ID": "rows.3.id"}},
                            {"path": "/r/{ROW_ID}"},
                            {"path": "/s/{NEVER_CAPTURED}"}]
        st = self.stage(stage_cd.StageD, session=session)
        recs = [{"body": b"{}"}, {"body": b"<html>"}, {"body": json.dumps({"rows": [{"id": i} for i in range(5)]}).encode()},
                {"body": b""}, {"body": b""}]
        pages = st.page_list(recs)
        self.assertEqual([(p["letter"], p["target"]) for p in pages],
                         [("A", None), ("B", "/p"), ("D", "/r/3"), ("E", None)])
        self.assertEqual([p.get("unresolved") for p in pages], [None, 0, 0, 1])
        self.assertTrue(all(p["path"] == session["login"]["browser"]["path"] for p in pages))

    def test_the_login_the_page_sends_leaves_out_what_the_browser_sets(self):
        session = sample_session()["session"]
        session["login"]["http"]["headers"] = {"Origin": "x", "Cookie": "c", "X-Csrf": "{LOGIN}"}
        st = self.stage(stage_cd.StageD, session=session)
        spec = st.login_spec()
        self.assertEqual(spec["headers"], {"X-Csrf": CREDS["LOGIN"], "Content-Type": "application/json"})
        http = session["login"]["http"]
        self.assertEqual(json.loads(spec["body"]), {k: CREDS[v.strip("{}")] for k, v in http["json"].items()})
        self.assertEqual((spec["method"], spec["path"], spec["expect_status"]), ("POST", http["path"], 200))
        session["login"]["http"] = {"path": "/f", "form": {"a": "{LOGIN}"}, "expect_status": 303}
        spec = self.stage_again(session).login_spec()
        self.assertEqual((spec["body"], spec["headers"]["Content-Type"], spec["expect_status"]),
                         ("a=visitor%40example.invalid", "application/x-www-form-urlencoded", 303))

    def stage_again(self, session):
        shutil.rmtree(self.root)
        os.makedirs(self.root)
        return self.stage(stage_cd.StageD, session=session)

    def test_two_runs_of_the_session_to_the_same_base_send_the_same_bytes(self):
        # Stage C runs the session against the application itself in every arm (the good
        # flow test proves the base), so a replay sends what its recording sent.
        profile = {"session": sample_session()["session"]}
        with RawServer() as a, RawServer() as b:
            runs = []
            for srv in (a, a, b):
                recs = stage_cd.session_http.run_session(profile, srv.base, CREDS)
                runs.append(srv.take())
                self.assertEqual(len(runs[-1]), sum(1 for r in recs if r["ms"] is not None))
        self.assertGreater(len(runs[0]), 1)
        self.assertTrue(all(b"Cookie: sid=s1" in r for r in runs[0][1:]), "the login's cookie is sent on")
        self.assertEqual(runs[0], runs[1])
        # the bytes name the base, so a run to another one (the boundary's inbound port,
        # as before) does not send the same bytes
        self.assertNotEqual(runs[0], runs[2])

    def test_the_watch_counts_the_processes_that_open_the_library_and_closes_each_events_file(self):
        # the kernel's events as fanotify writes them, read here from a pipe
        r, w = os.pipe()
        os.set_blocking(r, False)
        files = [os.open(os.devnull, os.O_RDONLY) for _ in range(3)]
        ev = stage_cd.FAN_EVENT
        os.write(w, b"".join(ev.pack(ev.size, 3, 0, ev.size, stage_cd.FAN_OPEN, fd, pid)
                             for fd, pid in zip(files, (41, 41, 57))))
        watch = stage_cd.ControlWatch("/nonexistent")
        watch.fd = r
        watch.stop()
        self.assertEqual((watch.pids, watch.overflow, watch.fd), ({41, 57}, False, None))
        for fd in files + [r]:
            with self.assertRaises(OSError, msg="closed"):
                os.fstat(fd)
        # a queue that overflowed lost events: the count cannot be trusted
        r, w2 = os.pipe()
        os.set_blocking(r, False)
        os.write(w2, ev.pack(ev.size, 3, 0, ev.size, stage_cd.FAN_Q_OVERFLOW, -1, 0))
        watch = stage_cd.ControlWatch("/nonexistent")
        watch.fd = r
        watch.stop()
        self.assertTrue(watch.overflow)
        self.assertFalse(stage_cd.control_one_process_ok(watch))
        os.close(w)
        os.close(w2)

    def test_a_watch_that_cannot_start_says_so(self):
        watch = stage_cd.ControlWatch("/nonexistent").start()
        # on this Mac there is no fanotify; in the VM the file does not exist
        self.assertIsNotNone(watch.error)
        self.assertEqual(watch.facts(), {"processes": 0, "watch_ran": 0, "watch_overflow": 0})
        self.assertFalse(stage_cd.control_one_process_ok(watch))

    def test_the_server_writes_its_output_in_the_bulk_folder(self):
        st = self.stage(stage_cd.StageC)
        st.bulk = os.path.join(self.root, "private.bulk")
        st.sec = {}
        srv = st.new_server(port=stage_cd.P_APP)
        self.assertEqual(os.path.dirname(srv.logpath), st.bulk)
        self.assertTrue(os.path.isdir(st.bulk))

    def test_the_database_log_of_stages_c_and_d_stays_in_the_bulk_folder_and_never_reaches_the_host(self):
        # run.sh fetches the run's output and private folders to the host. The database's
        # log can hold a row's values, so it is written in the bulk folder, which the VM
        # keeps, and made for postgres before the database starts.
        top = self.root
        for cls in (stage_cd.StageC, stage_cd.StageD):
            with self.subTest(stage=cls.__name__):
                self.root = os.path.join(top, cls.__name__)
                st = self.stage(cls)
                calls = []

                def run(cmd, check=True, capture=False, **k):
                    calls.append(cmd)
                    return ts.fake_run(cmd, check, capture, **k)
                with mock.patch.object(mf, "run", run), mock.patch.object(mf, "SOCK", os.path.join(self.root, "sock")):
                    st.pg.start(os.path.join(self.root, "pgdata"))
                (i,) = [i for i, c in enumerate(calls) if any(a.endswith("/pg_ctl") for a in c)]
                log = calls[i][calls[i].index("-l") + 1]
                self.assertEqual(log, os.path.join(st.bulk, "postgres.log"))
                self.assertTrue(os.path.isfile(log))
                self.assertIn(["chown", "postgres:postgres", log], calls[:i])
                for fetched in (st.out, st.private):
                    self.assertFalse((log + "/").startswith(fetched + "/"))
                    self.assertEqual([f for _, _, fs in os.walk(fetched) for f in fs if f == "postgres.log"], [])

    def test_the_bulk_folder_is_beside_the_private_notes_and_never_in_the_outputs(self):
        # the VM's real folders: the scrub removes everything under /data/private, and
        # run.sh fetches only the run's output and private folders, never the bulk one
        st = self.stage(stage_cd.StageC)
        del st.prof.run_dirs
        st = stage_cd.StageC(st.prof, "quick", "r1")
        out, private = st.prof.run_dirs("r1")
        self.assertEqual(st.bulk, private + ".bulk")
        self.assertTrue(st.bulk.startswith("/data/private/"))
        for kept in (out, private):
            self.assertFalse((st.bulk + "/").startswith(kept + "/"))
        self.assertFalse(stage_cd.D_CONFIG.startswith("/data/out"))

    def test_chromiums_socket_path_fits_with_any_profile_and_run(self):
        # Chromium aborts at launch ("Socket path too long") when TMPDIR/org.chromium.Chromium.XXXXXX/SingletonSocket
        # is longer than 107 bytes; with TMPDIR in the bulk folder a run id of 33 characters was enough
        st = self.stage(stage_cd.StageD)
        del st.prof.run_dirs
        st.prof.name = "p" * 60
        st = stage_cd.StageD(st.prof, "quick", "r" * 80)
        tmp = stage_cd.node_tmp(st.bulk)
        self.assertEqual(tmp, "/data/private/.tmp")  # scrubbed, and checked empty by net.sh open
        self.assertLessEqual(len(tmp) + stage_cd.CHROMIUM_SOCKET_TAIL, stage_cd.SOCKET_PATH_MAX)

    def test_bench_stats_that_are_missing_or_short_read_as_none(self):
        b = real_bench()
        p = os.path.join(self.root, "ctl.stats")
        self.assertEqual(stage_cd.ctl_stats(b, p), {})
        open(p, "w").close()
        self.assertEqual(stage_cd.ctl_stats(b, p), {})
        with open(p, "wb") as f:
            f.write(stats_bytes(wall_reads=4))
        self.assertEqual(stage_cd.ctl_stats(b, p)["wall_reads"], 4)
        # the counters stage C reads are the ones the preload writes
        self.assertEqual([n for n in stage_cd.CTL_COUNTERS if n not in b.STAT_NAMES], [])

    def stage_d_cjs(self, probe, lib=None, command="discover", modules=None, **cfg_extra):
        """Runs PROBE under node with stage_d.cjs loaded as m, running COMMAND, against a
        stand-in harness (LIB, its lib.js, if given, and MODULES, more of its files by
        name); returns the JSON of its last line."""
        h = os.path.join(self.root, "harness")
        os.makedirs(h)
        for name, text in (modules or {}).items():
            with open(os.path.join(h, name), "w") as f:
                f.write(text)
        with open(os.path.join(h, "lib.js"), "w") as f:
            f.write(lib or "module.exports={PAGES:{},BASE:'http://b',NAV_VT_MS:1,launchOptions:()=>({}),"
                    "chromium:{launch:async()=>({close:async()=>{}})}};\n")
        cfg = os.path.join(self.root, "cfg.json")
        with open(cfg, "w") as f:
            json.dump({"base": "http://127.0.0.1:1", "harness": h, "pages": [], **cfg_extra}, f)
        head = """
const [cfg, out, js] = process.argv.slice(1);
process.argv = [process.argv[0], js, cfg, '%s', out, out + '.work'];
const m = require(js);
"""
        r = subprocess.run(["node", "-e", head % command + probe, cfg, os.path.join(self.root, "out.json"),
                            os.path.join(SLICE, "guest", "stage_d.cjs")], capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout.strip().splitlines()[-1])

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_record_names_the_visit_that_failed_and_exits_with_its_kind(self):
        # the visits are interleaved (A0, B0, A1, B1, ...); the fourth fails, so record must name page B, visit 1
        # earlier visits saw a failed request each; the fourth fails before its context is made, so it names no
        # request, and none of an earlier visit
        failed = os.path.join(self.root, "record-failed.json")
        lib = ("const { EventEmitter } = require('events');\n"
               "module.exports = { PAGES: {}, BASE: 'http://b', NAV_VT_MS: 1, launchOptions: () => ({}),"
               " chromium: { launch: async () => ({ close: async () => {}, newContext: async () => {"
               " const c = new EventEmitter(); c.close = async () => {}; return c; } }) } };\n")
        got = self.stage_d_cjs("""
process.exit = c => console.log(JSON.stringify({ exit: c, failed: require('fs').readFileSync(%r, 'utf8') }));
""" % failed, lib=lib, command="record", visits=3, record_failed=failed,
            pages=[{"letter": "A", "path": "/login"}, {"letter": "B", "path": "/login", "target": "/b"}],
            modules={"record-har.js": "const L = require('./lib'); let n = 0; module.exports = { recordVisit: async name => {"
                                      " if (++n === 4) throw new Error(name + ': request failed during the recording: GET u');"
                                      " const c = await (await L.chromium.launch()).newContext();"
                                      " c.emit('requestfailed', { url: () => 'http://b/', resourceType: () => 'other',"
                                      " failure: () => ({ errorText: 'net::ERR_ABORTED' }) }); return { log: { entries: [] } }; } };\n",
                     "recordings.js": "module.exports = { FEATURES: [], choose: () => ({ orders: [] }) };\n"})
        self.assertEqual(got["exit"], 3)
        self.assertEqual(json.loads(got["failed"]), {"page": "B", "visit": 1, "requests": []})

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_record_counts_the_icon_requests_of_each_recording_and_of_shell_visits_made_after_it(self):
        # the recorded visits (full build) are chosen as before, each recording kept as it was recorded; then every
        # page is visited twice with the shell build, for its icon requests only: those visits are not chosen, and one
        # that fails counts -1 without failing the recording or naming a failed visit
        failed = os.path.join(self.root, "record-failed.json")
        u = "http://127.0.0.1:1"
        fake = """
const fs = require('fs'), u = %r;
const e = (a, t, p) => ({ _arrival: a, _resourceType: t, request: { method: 'GET', url: u + p }, response: { content: {} } });
const icon = { ...e(0, 'document', '/in'), response: { content: { text: '<link rel=icon href=/i.png>' } } };
const hars = {  // per page, build and visit: the recorded entries, out of arrival order on purpose
  'A full 0': [e(1, 'other', '/favicon.ico'), e(0, 'document', '/in')], 'A full 1': [],
  // the page's own image at its declared icon's URL is not an icon request
  'B full 0': [e(5, 'image', '/i.png'), e(4, 'other', '/favicon.ico'), e(3, 'document', '/b'), e(2, 'other', '/i.png'),
    e(1, 'other', '/favicon.ico'), icon],
  'B full 1': [icon, e(1, 'other', '/i.png')],  // no target document
  'A shell 0': [e(0, 'document', '/in')], 'A shell 1': [e(0, 'document', '/in')],
  'B shell 0': [icon, e(1, 'document', '/b')] };
const n = { full: 0, shell: 0 }, calls = [];
module.exports = { calls, recordVisit: async (name, file, o = {}) => {
  const build = o.build || 'full', k = name + ' ' + build + ' ' + Math.floor(n[build]++ / 2);
  calls.push(k);
  if (!hars[k]) throw new Error(name + ': request failed during the recording: GET u');
  const har = { log: { entries: hars[k] } };
  fs.writeFileSync(file, JSON.stringify(har));
  return har;
} };
""" % u
        # the stand-in choice records each visit's order (by _arrival) as it sees it
        got = self.stage_d_cjs("""
process.exit = c => console.log(JSON.stringify({ exit: c }));
m.ran.then(() => {
  const H = JSON.parse(require('fs').readFileSync(cfg, 'utf8')).harness, p = require('path');
  const file = f => JSON.parse(require('fs').readFileSync(p.join(out, f), 'utf8'));
  console.log(JSON.stringify({ calls: require(p.join(H, 'record-har')).calls, chose: require(p.join(H, 'recordings')).seen,
    rec: file('recordings.json'), b1: file('B/r1.har').log.entries.map(e => [e._arrival, e.request.url.slice(%d)]),
    failed: require('fs').existsSync(%r) }));
});
""" % (len(u), failed), command="record", visits=2, record_failed=failed,
            pages=[{"letter": "A", "path": "/in"}, {"letter": "B", "path": "/in", "target": "/b"}],
            modules={"record-har.js": fake,
                     "recordings.js": "const seen = []; module.exports = { seen, FEATURES: [], choose: vs => {"
                                      " seen.push(vs.map(v => v.har.log.entries.slice().sort((a, b) => a._arrival - b._arrival)"
                                      ".map(e => new URL(e.request.url).pathname)));"
                                      " return { orders: vs.filter(v => v.har.log.entries.length)"
                                      ".map(v => ({ rec: 'r' + (v.visit + 1), visits: [v.visit] })) }; } };\n"})
        self.assertEqual(got["calls"], ["A full 0", "B full 0", "A full 1", "B full 1",
                                        "A shell 0", "B shell 0", "A shell 1", "B shell 1"])
        # only the recorded visits are chosen from, each in its recorded order
        self.assertEqual(got["chose"], [[["/in", "/favicon.ico"], []],
                                        [["/in", "/favicon.ico", "/i.png", "/b", "/favicon.ico", "/i.png"], ["/in", "/i.png"]]])
        # the chosen recording's file is the recorded one, unchanged
        self.assertEqual(got["b1"], [[5, "/i.png"], [4, "/favicon.ico"], [3, "/b"], [2, "/i.png"], [1, "/favicon.ico"], [0, "/in"]])
        self.assertFalse(got["failed"])
        c = lambda before, total, other=0, **k: {**k, "before_target": before, "total": total, "other_type": other}
        self.assertEqual(got["rec"]["icons"], {
            # A has no target: every icon request counts as before it; A's second visit recorded nothing, so the
            # stand-in's choice gives it no recording
            "A": {"full": [c(1, 1, rec="r1")], "shell": [c(0, 0, visit=1), c(0, 0, visit=2)]},
            # B, counted on the recorded order: the default and the declared icon before the target, the
            # default once more after it, and the image at the declared icon's URL apart; its second recording has
            # no target document; its second shell visit failed
            "B": {"full": [c(2, 3, 1, rec="r1"), c(-1, 1, rec="r2")],
                  "shell": [c(0, 0, visit=1), c(-1, -1, -1, visit=2)]}})

    def stand_in_browser(self):
        """A stand-in harness lib.js for stage_d_cjs: slice 4's own orderedReplay (its lib.js,
        Playwright stubbed; also as slice4Replay, which stage D does not replace), and a browser
        whose pages try their routes as Playwright's do (the one registered last first,
        route.fallback() to the one before). page.ask(path, after, type) sends a request of
        resource type TYPE (other by default) through them (and the context's request
        events) and runs AFTER once it is answered; page.log holds each answer and abort,
        page.answers each answer given with a body (path, status, headers, body in base64);
        with page.fulfilFails true, every answer fails, set to a path, that path's. page.url() is page.at (set it on a
        navigation; the base's root before one), and page.evaluate answers
        page.passwordFields (0 unless set): the landing check's two reads."""
        lib_js = os.path.join(SLICE, "..", "browser-determinism", "harness", "lib.js")
        return """
const fs = require('fs'), { EventEmitter } = require('events'), Module = require('module'), load = Module._load;
Module._load = function (r, ...a) { return r === 'playwright' ? { chromium: {} } : load.call(this, r, ...a); };
const R = require(%r), BASE = 'http://127.0.0.1:1';
function newPage(ctx) {
  const routes = [], page = { context: () => ctx, log: [], answers: [], at: null, passwordFields: 0 };
  page.url = () => page.at || BASE + '/';
  page.evaluate = async () => page.passwordFields;
  page.route = async (url, handler) => { routes.push(handler); };
  page.routeFromHAR = async file => {  // answers a recorded URL at once, aborts any other
    const urls = JSON.parse(fs.readFileSync(file, 'utf8')).log.entries.map(e => e.request.url);
    routes.push(r => (urls.includes(r.request().url()) ? r.fulfill({ status: 200 }) : r.abort()));
  };
  page.ask = (p, after, type = 'other') => {
    const req = { method: () => 'GET', url: () => BASE + p, resourceType: () => type, redirectedFrom: () => null,
      failure: () => ({ errorText: 'net::ERR_ABORTED' }), frame: () => ({ page: () => page }) };
    ctx.emit('request', req);
    const at = i => routes[i]({ request: () => req, fallback: async () => at(i - 1),
      fulfill: async a => { if (page.fulfilFails === true || page.fulfilFails === p) throw new Error('closed'); page.log.push(p);
        if (a && a.body !== undefined) page.answers.push([p, a.status, a.headers, Buffer.from(a.body).toString('base64')]); ctx.emit('requestfinished', req); if (after) after(); },
      abort: async () => { page.log.push('abort ' + p); ctx.emit('requestfailed', req); } }, req);
    at(routes.length - 1);
  };
  return page;
}
module.exports = { PAGES: {}, BASE, NAV_VT_MS: 1, launchOptions: () => ({}), orderedReplay: R.orderedReplay,
  slice4Replay: R.orderedReplay, ORDER_WAIT_MS: R.ORDER_WAIT_MS,
  chromium: { launch: async () => ({ close: async () => {}, newContext: async () => {
    const c = new EventEmitter(); c.close = async () => {}; c.addCookies = async () => {}; c.newPage = async () => newPage(c); return c; } }) } };
""" % lib_js

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_icon_requests_are_answered_outside_the_order_so_a_login_page_that_waits_for_its_icon_does_not_deadlock(self):
        # slice 4's own ordered replay (its lib.js, on a stepped clock as its tests use) behind stage D's page routes,
        # on a stand-in page whose routes are tried as Playwright's are (the one registered last first, fallback to the
        # one before); the flow is stage D's own (sessionFlow: untilQuiet, then the target). The full-build page asks
        # for its login icon as the login page loads; the shell page never asks for it.
        # - a12885b's order (the icon moved after the target) with no icon route: the icon answer waits for the target,
        #   and the flow asks for the target only once the icon is done, so the replay stalls on the target, never
        #   requested until the stall aborts the held icon
        # - the recorded order with no icon route (before a12885b): the shell page never asks for the icon the order
        #   waits for, and stalls on it
        # - with stage D's routes, in either order and with Playwright's HAR replay: every request answered, the icon
        #   at once by stage D's route and counted, nothing for the shell page to count
        session = os.path.join(self.root, "session.json")
        with open(session, "w") as f:
            json.dump([], f)
        lib = self.stand_in_browser()
        got = self.stage_d_cjs("""
process.exit = () => {}; // the discover command, run at load, has no driver in this stand-in harness
const fs = require('fs'), L = require(require('path').join(JSON.parse(fs.readFileSync(cfg, 'utf8')).harness, 'lib'));
const e = (a, t, p, text) => ({ _arrival: a, _resourceType: t, time: 10, request: { method: 'GET', url: L.BASE + p },
  response: { status: 200, headers: [], content: text ? { text } : {} } });
const login = e(0, 'document', '/in', '<link rel=icon href=/i.png>');
// logo: the login page declares /logo.png as its icon and shows it as an image too; recorded in the full build, the
// image (which took 3 s) before the script, the browser's icon fetch after it
const logo = e(0, 'document', '/in', '<link rel=icon href=/logo.png><img src=/logo.png>');
const orders = { recorded: [login, e(1, 'other', '/i.png'), e(2, 'script', '/app.js'), e(3, 'document', '/b')],
  a12885b: [login, e(1, 'script', '/app.js'), e(2, 'document', '/b'), e(3, 'other', '/i.png')],
  logo: [logo, { ...e(1, 'image', '/logo.png'), time: 3000 }, e(2, 'script', '/app.js'), e(3, 'other', '/logo.png'), e(4, 'document', '/b')] };
function steppedClock() {  // as slice 4's test/replay-queue.js
  let now = 0, ids = 0; const timers = new Map();
  const clock = { now: () => now, setTimeout: (fn, ms) => { const id = ++ids; timers.set(id, { at: now + Math.max(0, ms || 0), fn, id }); return id; }, clearTimeout: id => timers.delete(id) };
  const settle = () => new Promise(r => setImmediate(r));
  async function run(ms) {
    const end = now + ms; await settle();
    for (let t; (t = [...timers.values()].filter(x => x.at <= end).sort((a, b) => a.at - b.at || a.id - b.id)[0]); ) { timers.delete(t.id); now = t.at; t.fn(); await settle(); }
    now = end;
  }
  return { clock, run };
}
// one visit: the login page, then its script (and, in the full build, its icon), then the target once it is quiet;
// the logo page's script and then its image, and in the full build the browser's icon fetch first. With failIcon,
// the answer to the full build's icon fetch fails, and endedAt is the stepped clock's time when the flow ended.
async function visit(build, order, how, failIcon) {
  const f = out + '.har'; fs.writeFileSync(f, JSON.stringify({ log: { entries: orders[order] } }));
  const k = steppedClock(), counts = { answered: 0, fulfil_failed: 0, matched: {}, passed: {} };
  const page = await (await (await L.chromium.launch()).newContext()).newPage();
  if (failIcon) page.fulfilFails = '/i.png';
  let replay = null;
  await m.iconRun.run(counts, async () => {
    if (how === 'har') await page.routeFromHAR(f, { url: /127\\.0\\.0\\.1/ });
    else { replay = (how === 'fix' ? L.orderedReplay : L.slice4Replay)(f, { clock: k.clock }); await page.route(/127\\.0\\.0\\.1/, replay.handler); }
  });
  let imageAt = null;  // the stepped clock's time when the image was answered, asked for at 0
  page.ask('/in', () => {
    if (order === 'logo') {
      if (build === 'full') page.ask('/logo.png');
      const asked = k.clock.now();
      page.ask('/logo.png', () => { imageAt = k.clock.now() - asked; }, 'image');
      page.ask('/app.js', null, 'script');
    } else { if (build === 'full') page.ask('/i.png'); page.ask('/app.js', null, 'script'); }
  }, 'document');
  let done = false, error = null, endedAt = null;
  const flow = L.PAGES.B.flow(page, { nav: async u => { page.at = u; page.ask(new URL(u).pathname, null, 'document'); } })
    .catch(e => { error = e.name; }).then(() => { done = true; endedAt = k.clock.now(); });
  for (let i = 0; i < 200 && !done; i++) { await k.run(100); await new Promise(r => setTimeout(r, 5)); }
  await flow; await k.run(1000);
  if (replay) replay.stop();
  return { kind: replay ? replay.failureKind() : null, failure: replay && replay.failure() ? replay.failure().split(L.BASE).join('') : null,
    log: page.log, answered: counts.answered, matched: counts.matched, passed: counts.passed, fulfil_failed: counts.fulfil_failed,
    ...(error ? { error } : {}), ...(order === 'logo' ? { imageAt } : {}), ...(failIcon ? { endedAt } : {}) };
}
(async () => {
  const r = {};
  for (const [build, order, how, failIcon] of [['full', 'a12885b', 'slice4'], ['shell', 'a12885b', 'slice4'], ['shell', 'recorded', 'slice4'],
    ['full', 'recorded', 'fix'], ['full', 'a12885b', 'fix'], ['shell', 'recorded', 'fix'], ['full', 'recorded', 'har'],
    ['full', 'logo', 'fix'], ['shell', 'logo', 'fix'], ['full', 'recorded', 'fix', 'fails'], ['full', 'recorded', 'har', 'fails']])
    r[[build, order, how, ...(failIcon ? [failIcon] : [])].join(' ')] = await visit(build, order, how, failIcon);
  console.log(JSON.stringify(r));
})();
""", lib=lib, session_file=session,
            pages=[{"letter": "A", "path": "/in"}, {"letter": "B", "path": "/in", "target": "/b"}])
        stall = "replay: GET %s (%s), next in recorded order, was not requested within 5000 ms while 1 answer(s) waited for it"
        none = {"answered": 0, "matched": {}, "passed": {}, "fulfil_failed": 0}
        one = {"answered": 1, "matched": {"13": 1}, "passed": {}, "fulfil_failed": 0}  # 13: other, the icon fetch's type
        self.assertEqual(got["full a12885b slice4"], {"kind": "stall", "failure": stall % ("/b", "document"),
                                                      "log": ["/in", "/app.js", "abort /i.png", "abort /b"], **none})
        self.assertEqual(got["shell a12885b slice4"], {"kind": None, "failure": None, "log": ["/in", "/app.js", "/b"], **none})
        self.assertEqual(got["shell recorded slice4"], {"kind": "stall", "failure": stall % ("/i.png", "other"),
                                                        "log": ["/in", "abort /app.js", "abort /b"], **none})
        for order in ("recorded", "a12885b"):
            self.assertEqual(got["full %s fix" % order], {"kind": None, "failure": None, "log": ["/in", "/i.png", "/app.js", "/b"],
                                                           **one})
        self.assertEqual(got["shell recorded fix"], {"kind": None, "failure": None, "log": ["/in", "/app.js", "/b"], **none})
        self.assertEqual(got["full recorded har"], {"kind": None, "failure": None, "log": ["/in", "/i.png", "/app.js", "/b"],
                                                    **one})
        # the logo page's image at its icon's URL is the page's own request in both builds: slice 4's replay answers it
        # by its rules (here no earlier than its recorded 3 s, after the script), not stage D's route at once; only the
        # full build's icon fetch is answered apart, and the image is counted as passed on (3: image)
        self.assertEqual(got["full logo fix"], {"kind": None, "failure": None, "log": ["/in", "/logo.png", "/app.js", "/logo.png", "/b"],
                                                **one, "passed": {"3": 1}, "imageAt": 3000})
        self.assertEqual(got["shell logo fix"], {"kind": None, "failure": None, "log": ["/in", "/app.js", "/logo.png", "/b"],
                                                 **none, "passed": {"3": 1}, "imageAt": 3000})
        # an icon answer that cannot be given fails the run: with the ordered replay as its own failure, of kind
        # fulfil (run-one.js classes the run by it); with the HAR replay as a failed request. In both the request is
        # aborted, so it ends at once: the quiet wait (its limit 15 s) does not run out, and the flow ends within the
        # recording's own 1.2 s or so on the stepped clock, as the same visit whose icon was answered does (a request
        # left in flight would end it past 15 s); the clock steps 100 ms against real time, so the bound is 2 s
        failed = {"answered": 1, "matched": {"13": 1}, "passed": {}, "fulfil_failed": 1}
        ended = {k: got[k].pop("endedAt") for k in ("full recorded fix fails", "full recorded har fails")}
        self.assertEqual(got["full recorded fix fails"], {"kind": "fulfil", "failure": "replay: fulfil failed for GET /i.png: closed",
                                                          "log": ["/in", "abort /i.png", "/app.js", "/b"], **failed})
        self.assertEqual(got["full recorded har fails"], {"kind": None, "failure": None, "log": ["/in", "/app.js", "abort /i.png", "/b"],
                                                          **failed})
        self.assertTrue(all(isinstance(v, int) and v <= 2000 for v in ended.values()), ended)

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_a_login_answer_the_replay_holds_fails_as_the_replays_stall_before_the_quiet_wait_times_out(self):
        # the quiet wait and slice 4's ordered replay, on one stepped clock (quiet.clock): the replay holds the login
        # page's script behind a recorded request the page never makes, so the script stays in flight and the quiet
        # wait cannot end. Classed as run-one.js classes a run (the replay's failure first once it is set, else the
        # flow's error), the outcome must be the replay's stall (cause 1) whenever the held answer is ready, at 0, 2,
        # 4 or 8 s after the quiet wait starts; with the quiet limit at ORDER_WAIT_MS itself, the quiet wait's own
        # time-out (cause 5) would come first instead
        session = os.path.join(self.root, "session.json")
        with open(session, "w") as f:
            json.dump([], f)
        got = self.stage_d_cjs("""
process.exit = () => {};
const fs = require('fs'), L = require(require('path').join(JSON.parse(fs.readFileSync(cfg, 'utf8')).harness, 'lib'));
const e = (a, t, p, time = 1) => ({ _arrival: a, _resourceType: t, time, request: { method: 'GET', url: L.BASE + p },
  response: { status: 200, headers: [], content: {} } });
function steppedClock() {  // as slice 4's test/replay-queue.js
  let now = 0, ids = 0; const timers = new Map();
  const clock = { now: () => now, setTimeout: (fn, ms) => { const id = ++ids; timers.set(id, { at: now + Math.max(0, ms || 0), fn, id }); return id; }, clearTimeout: id => timers.delete(id) };
  const settle = () => new Promise(r => setImmediate(r));
  async function run(ms) {
    const end = now + ms; await settle();
    for (let t; (t = [...timers.values()].filter(x => x.at <= end).sort((a, b) => a.at - b.at || a.id - b.id)[0]); ) { timers.delete(t.id); now = t.at; t.fn(); await settle(); }
    now = end;
  }
  return { clock, run };
}
const real = { clock: m.quiet.clock, limitMs: m.quiet.limitMs };
async function visit(heldMs, limitMs) {
  const f = out + '.har';
  fs.writeFileSync(f, JSON.stringify({ log: { entries: [e(0, 'document', '/in'), e(1, 'script', '/never.js'),
    e(2, 'script', '/app.js', heldMs), e(3, 'document', '/b')] } }));
  const k = steppedClock(), set = k.clock.setTimeout;
  let polls = 0;  // the quiet wait's 10 ms polls on the shared clock (the replay's own timers here are 1 ms or longer than 10)
  k.clock.setTimeout = (fn, ms) => { if (ms === 10) polls++; return set(fn, ms); };
  m.quiet.clock = k.clock; m.quiet.limitMs = limitMs;
  const page = await (await (await L.chromium.launch()).newContext()).newPage();
  const replay = L.orderedReplay(f, { clock: k.clock });
  await page.route(/127\\.0\\.0\\.1/, replay.handler);
  page.ask('/in', () => page.ask('/app.js', null, 'script'), 'document');
  let done = false, reason = null;
  const flow = L.PAGES.B.flow(page, { nav: async u => { page.at = u; page.ask(new URL(u).pathname, null, 'document'); } })
    .catch(err => { reason = replay.failure() || String(err.message).split('\\n')[0]; }).then(() => { done = true; });
  for (let i = 0; i < 400 && !done; i++) { await k.run(100); await new Promise(r => setTimeout(r, 2)); }
  await flow;
  if (reason === null) reason = replay.failure();
  await k.run(10000);  // the replay's later failure, if any, for its kind
  replay.stop();
  Object.assign(m.quiet, real);
  return { cause: reason === null ? -1 : m.tryFailure(reason + '\\n', f, '/b').cause, kind: replay.failureKind(), polls };
}
(async () => {
  const r = {};
  for (const held of [0, 2000, 4000, 8000]) for (const n of [1, 2, 3]) r[held + ' ' + n] = await visit(held, real.limitMs);
  r.race = await visit(2000, L.ORDER_WAIT_MS);
  console.log(JSON.stringify({ r, limit: real.limitMs, restored: m.quiet.clock === real.clock }));
})();
""", lib=self.stand_in_browser(), session_file=session,
            pages=[{"letter": "A", "path": "/in"}, {"letter": "B", "path": "/in", "target": "/b"}])
        self.assertEqual(got["limit"], 15000)
        self.assertTrue(got["restored"])
        for held in (0, 2000, 4000, 8000):
            for n in (1, 2, 3):
                r = got["r"]["%d %d" % (held, n)]
                self.assertEqual((r["cause"], r["kind"]), (1, "stall"), (held, n))
                self.assertEqual(r["polls"], got["r"]["%d 1" % held]["polls"], (held, n))
        # the race the limit's margin rules out: the quiet wait's time-out is the run's reason, the stall comes later.
        # Its wait was polled on the replay's clock, every 10 ms up to its 5000 ms limit: the two share one time base
        self.assertEqual(got["r"]["race"], {"cause": 5, "kind": "stall", "polls": 500})

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_each_run_logs_its_own_icon_counts_while_runs_overlap_and_when_one_fails(self):
        # run.js runs its jobs at once; each run's icon requests must count for that run alone, a run that throws must
        # still be logged, an icon recorded once and asked for twice goes to the harness's route the second time, and
        # an answer that cannot be given is counted apart
        u = "http://127.0.0.1:1"
        har = os.path.join(self.root, "r1.har")
        with open(har, "w") as f:
            json.dump({"log": {"entries": [{"_arrival": a, "_resourceType": t, "request": {"method": "GET", "url": u + p},
                                            "response": {"status": status, "headers": headers, "content": content}}
                                           for a, t, p, status, headers, content in (
                (0, "document", "/in", 200, [], {"text": "<link rel=icon href=/i.png>"}),
                (1, "other", "/favicon.ico", 404, [{"name": "Content-Type", "value": "text/plain"}], {"text": "no"}),
                (2, "other", "/i.png", 200, [{"name": "Content-Type", "value": "image/png"}, {"name": "Content-Length", "value": "3"},
                                             {"name": "Date", "value": "x"}, {"name": "Connection", "value": "close"}],
                 {"text": "AAEC", "encoding": "base64"}))]}}, f)
        icon_log = os.path.join(self.root, "icons.jsonl")
        run_one = """
const L = require('./lib'), tick = () => new Promise(r => setTimeout(r, 5));
module.exports = { runOne: async job => {
  const page = await (await (await L.chromium.launch()).newContext()).newPage();
  page.fulfilFails = !!job.fails;
  await page.routeFromHAR(job.harFile, { url: /127\\.0\\.0\\.1/ });
  for (const p of job.asks) { await tick(); page.ask(p); }
  await tick();
  if (job.throws) throw new Error('a failed run');
  return { log: page.log, answers: page.answers };
} };
"""
        run_js = """
const { runOne } = require('./run-one'), fs = require('fs');
const job = (run, outRoot, asks, x = {}) => ({ page: 'B', mode: '2', rec: 'r1', run, outRoot, harFile: %r, asks, ...x });
Promise.all([runOne(job(0, '/x/runs/tryout', ['/in', '/i.png', '/favicon.ico', '/i.png'])),
  runOne(job(1, '/x/runs/tryout-2', ['/in', '/i.png'])), runOne(job(2, '/x/runs', ['/in'])),
  runOne(job(3, '/x/runs', ['/favicon.ico'], { throws: true })).catch(() => 'threw'),
  runOne(job(4, '/x/runs', ['/i.png'], { fails: true }))])
  .then(r => console.log(JSON.stringify({ logs: r.map(x => x.log || x), answers: r[0].answers, icons: fs.readFileSync(%r, 'utf8') })));
""" % (har, icon_log)
        got = self.stage_d_cjs("", lib=self.stand_in_browser(), command="run", icon_log=icon_log,
                               modules={"run-one.js": run_one, "run.js": run_js})
        # the harness's route (the stand-in HAR replay) answered the second /i.png of run 0; run 4's icon answer
        # failed, so the request was aborted (with the HAR replay, a failed request fails the run)
        self.assertEqual(got["logs"], [["/in", "/i.png", "/favicon.ico", "/i.png"], ["/in", "/i.png"], ["/in"], "threw",
                                       ["abort /i.png"]])
        # each icon answered with its recorded status, headers (less those the answer's own body sets) and body
        self.assertEqual(got["answers"], [["/i.png", 200, {"Content-Type": "image/png"}, "AAEC"],
                                          ["/favicon.ico", 404, {"Content-Type": "text/plain"}, "bm8="]])
        rows = sorted((json.loads(x) for x in got["icons"].splitlines()), key=lambda r: r["run"])
        row = lambda run, set_, answered, failed=0, passed=None: {
            "set": set_, "page": "B", "mode": "2", "rec": "r1", "run": run, "answered": answered, "fulfil_failed": failed,
            "matched": {"13": answered} if answered else {}, "passed": passed or {}}
        # run 0's second /i.png, an icon recorded once, is counted as passed on (13: other)
        self.assertEqual(rows, [row(0, "tryout", 2, passed={"13": 1}), row(1, "tryout-2", 1), row(2, "runs", 0),
                                row(3, "runs", 1), row(4, "runs", 1, 1)])

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_a_failed_visit_records_each_failed_request_as_numbers_and_whether_its_context_was_closing(self):
        # record-har.js makes its own browser and context and fails the visit on any failed request; record must
        # still see each one: to the app's host or not, its type and error as numbers, when, and whether at close
        failed = os.path.join(self.root, "record-failed.json")
        lib = ("const { EventEmitter } = require('events');\n"
               "const req = (url, type, err) => ({ url: () => url, resourceType: () => type,"
               " failure: () => ({ errorText: err }) });\n"
               "module.exports = { PAGES: {}, BASE: 'http://b', NAV_VT_MS: 1, launchOptions: () => ({}),"
               " req, chromium: { launch: async () => ({ close: async () => {}, newContext: async () => {"
               " const c = new EventEmitter(); c.close = async function () { this.emit('requestfailed',"
               " req('http://127.0.0.1:1/c', 'fetch', 'net::ERR_ABORTED')); }; return c; } }) } };\n")
        # the second visit fails: one request to another host before close, one to the app's host during close
        har = ("const L = require('./lib'); let n = 0;\n"
               "module.exports = { recordVisit: async name => { const b = await L.chromium.launch({});"
               " const c = await b.newContext({}); if (++n === 2) {"
               " c.emit('requestfailed', L.req('http://203.0.113.9/x', 'script', 'net::ERR_ADDRESS_UNREACHABLE'));"
               " c.emit('requestfailed', L.req('not a url', 'unknown', 'something else')); }"
               " await c.close(); await b.close();"
               " if (n === 2) throw new Error(name + ': request failed during the recording: GET u'); return { log: { entries: [] } }; } };\n")
        got = self.stage_d_cjs("""
process.exit = c => console.log(JSON.stringify({ exit: c, failed: require('fs').readFileSync(%r, 'utf8') }));
""" % failed, lib=lib, command="record", visits=2, record_failed=failed,
            pages=[{"letter": "A", "path": "/login"}, {"letter": "B", "path": "/login", "target": "/b"}],
            modules={"record-har.js": har,
                     "recordings.js": "module.exports = { FEATURES: [], choose: () => ({ orders: [] }) };\n"})
        self.assertEqual(got["exit"], 3)
        got = json.loads(got["failed"])
        self.assertEqual((got["page"], got["visit"]), ("B", 0))
        # only the failing visit's requests (the first visit's one at close is not carried over); ms are wall-clock
        self.assertTrue(all(0 <= r.pop("ms") < 5000 for r in got["requests"]), got)
        self.assertEqual(got["requests"], [{"app": 0, "type": 6, "error": -109, "closing": 0, "leaving": 0},
                                           {"app": 0, "type": 0, "error": 0, "closing": 0, "leaving": 0},
                                           {"app": 1, "type": 9, "error": -3, "closing": 1, "leaving": 0}])

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_the_tryout_is_counted_per_page_and_mode_with_each_failed_try_by_cause_as_numbers(self):
        # slice 4's own cells.js judges the stand-in tryout; each failed try's first error line becomes a cause, the
        # Chromium error code, and the type and part (before or after the target's document) of the request it names,
        # and whether that request is one of the browser's own icon requests: Chromium's default one, or one the
        # recorded login page declares (in any attribute order and quoting, its href resolved), and not another
        # <link> of the page. An unrecorded request says how it stands to the recorded ones with its method and path,
        # a Playwright time-out which wait it was, and a line no cause names its kind of error
        with open(os.path.join(SLICE, "..", "browser-determinism", "harness", "cells.js")) as f:
            cells_js = f.read()
        lib = ("module.exports = { PAGES: {}, BASE: 'http://b', NAV_VT_MS: 1, launchOptions: () => ({}),"
               " chromium: { launch: async () => ({ close: async () => {} }) }, MODE_KEYS: ['2o', '4v'],"
               " MODES: { '2o': { replay: 'ordered' }, '4v': { replay: 'ordered', vt: true } } };\n")
        u = "http://127.0.0.1:1"
        har, runs = os.path.join(self.root, "har"), os.path.join(self.root, "runs")

        def write(path, text):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as f:
                f.write(text)

        def entries(*rows):  # recorded out of arrival order on purpose: the arrival decides the part
            return json.dumps({"log": {"entries": [{"_arrival": a, "_resourceType": t, "request": {"method": "GET", "url": u + p},
                                                    "response": {"content": body}} for a, t, p, body in
                                                   (r if len(r) == 4 else (*r, {}) for r in rows)]}})
        login = ("<head><link rel=stylesheet href=/icon><link href='/i.png?v=1&amp;x=2' rel=\"shortcut icon\">"
                 "<link rel=\"preload\" href=\"/api\"><link rel=apple-touch-icon href=/p.png></head>")
        not_doc = {"text": "<link rel=icon href=/api>"}  # an icon only a document can declare
        login_body = {"text": base64.b64encode(login.encode()).decode(), "encoding": "base64"}
        write(os.path.join(har, "recordings.json"), json.dumps({"pages": {x: {"chosen": [{"rec": "r1", "class": "R"}], "orders": []}
                                                                          for x in "AB"}}))
        write(os.path.join(har, "A", "r1.har"), entries((0, "document", "/login"), (1, "stylesheet", "/x.css")))
        write(os.path.join(har, "B", "r1.har"), entries((5, "xhr", "/api", not_doc), (0, "document", "/login", login_body),
                                                        (3, "stylesheet", "/icon"), (1, "other", "/favicon.ico"),
                                                        (2, "other", "/i.png?v=1&x=2"), (2.5, "other", "/p.png"),
                                                        (4, "document", "/b")))
        stall = "replay: GET %s%s (%s), next in recorded order, was not requested within 1000 ms while 1 answer(s) waited for it"
        for rel, line in (("tryout/A-2o-r1/001", f"replay: request failed: FAILED GET {u}/x.css net::ERR_FAILED"),
                          ("tryout/A-4v-r1/000", stall % (u, "/x.css", "stylesheet")),
                          ("tryout/A-4v-r1/001", stall % (u, "/gone", "font")),  # not in the recording: the line's type
                          ("tryout-2/A-4v-r1/000", stall % (u, "/x.css", "stylesheet")),  # a second try with one cause
                          ("tryout/A-2o-r2/000", stall % (u, "/x.css", "stylesheet")),  # no such recording
                          ("tryout/B-2o-r1/000", stall % (u, "/icon", "stylesheet")),
                          ("tryout/B-2o-r1/001", stall % (u, "/api", "xhr")),
                          ("tryout-2/B-2o-r1/000", stall % (u, "/favicon.ico", "other")),
                          ("tryout-2/B-2o-r1/001", stall % (u, "/i.png?v=1&x=2", "other")),
                          ("tryout-2/B-2o-r1/002", stall % (u, "/p.png", "other")),  # as the icons, but not one
                          # the page's own image at a declared icon's URL: of another type than the icon fetch (icon 2)
                          ("tryout-2/B-2o-r1/003", stall % (u, "/i.png?v=1&x=2", "image")),
                          ("tryout/B-4v-r1/000", "a request of the login page still in flight after 5000 ms"),
                          ("tryout/B-4v-r1/001", "something no cause names"),
                          ("tryout-2/B-4v-r1/000", f"page.goto: net::ERR_ABORTED at {u}/b"),
                          ("tryout-2/B-4v-r1/001", f"replay: request not in the recording: GET {u}/new"),
                          # an unrecorded request: only the query differs (the type and part of the recorded one), the
                          # same URL once more than recorded, another method on a recorded path
                          ("tryout-2/B-4v-r1/002", f"replay: request not in the recording: GET {u}/api?x=1"),
                          ("tryout-2/B-4v-r1/003", f"replay: request not in the recording: GET {u}/b"),
                          ("tryout-2/B-4v-r1/004", f"replay: request not in the recording: POST {u}/api"),
                          # time-outs: the first navigation, the one to the target (its mark in the stack), the
                          # screenshot, another call, none named
                          ("tryout-2/B-4v-r1/005", "page.goto: Timeout 15000ms exceeded."),
                          ("tryout-2/B-4v-r1/006", "page.goto: Timeout 15000ms exceeded.\nTimeoutError: page.goto: Timeout"
                                                   " 15000ms exceeded.\n    at leaveFor\nstage_d: during the navigation to the target"),
                          ("tryout-2/B-4v-r1/007", "page.screenshot: Timeout 15000ms exceeded."),
                          ("tryout-2/B-4v-r1/008", "locator.click: Timeout 5000ms exceeded."),
                          ("tryout-2/B-4v-r1/009", "Timeout 100ms exceeded."),
                          # lines no cause names, one per kind of error, and the empty one
                          ("tryout-2/B-4v-r1/010", "virtualTimeBudgetExpired not received in 20 s"),
                          ("tryout-2/B-4v-r1/011", "beginFrame returned no screenshot"),
                          ("tryout-2/B-4v-r1/012", "page not loaded after 1000 ms of virtual time: () => x"),
                          ("tryout-2/B-4v-r1/013", "condition not met after 50 ms of virtual time: () => x"),
                          ("tryout-2/B-4v-r1/014", "condition not met within 15000 ms: () => x"),
                          ("tryout-2/B-4v-r1/015", "login answered with status 0"),
                          ("tryout-2/B-4v-r1/016", "cdpSession.send: Protocol error (Emulation.x): y"),
                          ("tryout-2/B-4v-r1/017", ""),
                          # a visit that landed on the login page, not its target (requireLanding)
                          ("tryout-2/B-4v-r1/018", "the visit did not reach its target signed in: path /in, password fields 1")):
            write(os.path.join(runs, rel, "error.txt"), line + "\nError: at somewhere\n")
        os.makedirs(os.path.join(runs, "tryout", "A-2o-r1", "000"))  # a try that passed: no error.txt
        os.makedirs(os.path.join(runs, "tryout", "notes"))           # not a cell
        cell = lambda page, mode, tried, counts, **x: {"page": page, "mode": mode, "rec": "r1", "class": "R", "long": True,
                                                       "tries": 2, "counts": counts, "tried": tried, "reasons": [], **x}
        tryout = os.path.join(self.root, "tryout.json")
        write(tryout, json.dumps({"runs": 2, "cells": [
            cell("A", "2o", "passed", {"passed": 2}, first={"counts": {"passed": 1, "error": 1}}),
            cell("A", "4v", "stalled", {"stall": 2}),  # left out: a stall under virtual time
            cell("B", "2o", "stalled", {"stall": 2}),  # stops: a stall in a mode outside slice 4's stall modes
            cell("B", "4v", "other", {"error": 1, "unrecorded": 1}, first={"counts": {"error": 2}})]}))
        # each run's icon counts (countIcons): three tries of B 2o over both sets, and one long run of it
        icon_log = os.path.join(self.root, "icons.jsonl")
        run = lambda set_, n, answered, failed=0, **by: json.dumps({"set": set_, "page": "B", "mode": "2o", "rec": "r1", "run": n,
                                                                    "answered": answered, "fulfil_failed": failed, **by})
        write(icon_log, "\n".join([run("tryout", 0, 1, matched={"13": 1}), run("tryout-2", 0, 2, 1, matched={"13": 2}, passed={"3": 1}),
                                   run("tryout", 1, 0, passed={"3": 2}), run("runs", 0, 1, matched={"13": 1})]) + "\n")
        # the long cell's runs: one passed, one that landed off its target
        long_run = lambda n, **x: json.dumps({"page": "B", "mode": "2o", "rec": "r1", "class": "R", "run": n, **x})
        write(os.path.join(runs, "runs.jsonl"), long_run(0) + "\n" + long_run(
            1, error="the visit did not reach its target signed in: path 0, password fields 1", errorKind="error") + "\n")
        out = os.path.join(self.root, "table.json")
        got = self.stage_d_cjs("m.table(%r, %r, %r, %r); console.log(require('fs').readFileSync(%r, 'utf8'));"
                               % (runs, tryout, har, out, out), lib=lib, command="run",
                               modules={"cells.js": cells_js, "table.js": "module.exports = { stats: () => ({}) };\n",
                                        "run.js": "", "run-one.js": "module.exports = { runOne: async () => ({}) };\n"},
                               icon_log=icon_log,
                               pages=[{"letter": "A", "path": "/login"}, {"letter": "B", "path": "/login", "target": "/b"}])
        f = lambda cause, net, type_, part, icon, tries, match=-1, wait=-1, error=-1: {
            "cause": cause, "net": net, "type": type_, "part": part, "icon": icon, "match": match, "wait": wait, "error": error,
            "tries": tries}
        icons = lambda runs=0, answered=0, with_=0, max_=0, failed=0, matched=None, passed=None: {
            "runs": runs, "answered": answered, "with": with_, "max": max_, "fulfil_failed": failed,
            "matched": matched or {}, "passed": passed or {}}
        g = lambda page, mode, left_out, stops, verdicts, kinds, failures, counted=icons(): {
            "page": page, "mode": mode, "cells": 1, "left_out": left_out, "stops": stops, "verdicts": verdicts,
            "kinds": kinds, "failures": failures, "icons": counted}
        # the long run's icon counts go to its cell, not to the tryout's group; the cell counts its run off its target
        self.assertEqual([(c["page"], c["mode"], c["runs"], c["failed"], c["icons"], c["off_target"]) for c in got["cells"]],
                         [("B", "2o", 2, 1, icons(1, 1, 1, 1, matched={"13": 1}), 1)])
        self.assertEqual(got["tryout"]["groups"], [
            g("A", "2o", 0, 0, {"passed": 1}, {"passed": 3, "error": 1}, [f(4, -2, 2, 0, 0, 1), f(1, 0, 2, -1, -1, 1)]),
            g("A", "4v", 1, 0, {"stalled": 1}, {"stall": 2}, [f(1, 0, 2, 0, 0, 2), f(1, 0, 5, -1, 0, 1)]),
            g("B", "2o", 0, 1, {"stalled": 1}, {"stall": 2}, [f(1, 0, 2, 0, 0, 1), f(1, 0, 8, 1, 0, 1), f(1, 0, 13, 0, 1, 2),
                                                               f(1, 0, 13, 0, 0, 1), f(1, 0, 3, 0, 2, 1)],
              icons(3, 3, 2, 2, 1, matched={"13": 3}, passed={"3": 3})),  # each type added up over both sets' runs
            g("B", "4v", 0, 1, {"other": 1}, {"error": 3, "unrecorded": 1},
              [f(5, 0, 0, -1, -1, 1), f(0, 0, 0, -1, -1, 1, error=0), f(9, -3, 0, -1, -1, 1), f(2, 0, 0, -1, 0, 2, match=0),  # with the other method's
               f(2, 0, 8, 1, 0, 1, match=1), f(2, 0, 1, 1, 0, 1, match=2),
               *[f(8, 0, 0, -1, -1, 1, wait=w) for w in (1, 2, 3, 4, 0)],
               *[f(0, 0, 0, -1, -1, 1, error=k) for k in (1, 2, 3, 4, 5, 6, 7, 8)], f(12, 0, 0, -1, -1, 1)])])

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_a_flow_leaves_the_login_page_only_once_its_own_requests_are_done_and_times_out_otherwise(self):
        # the second real quick run failed with one request of the login page aborted 168 ms into a visit: the flow
        # navigated to its target while the page was still loading it. The flow must wait until no request of the
        # login page's own frame tree is in flight, whatever other pages or workers load; a request that never ends
        # must give the time-out exit, not a pass; a failure before leaving is marked 0, one after leaving 1.
        session = os.path.join(self.root, "session.json")
        with open(session, "w") as f:
            json.dump([{"name": "s", "value": "v"}], f)
        got = self.stage_d_cjs("""
process.exit = () => {}; // the discover command, run at load, has no browser in this stand-in harness
const { EventEmitter } = require('events');
const L = require(require('path').join(JSON.parse(require('fs').readFileSync(cfg, 'utf8')).harness, 'lib'));
global.document = { querySelectorAll: () => [] };  // the target shows no password field
const visit = () => {
  const ctx = new EventEmitter(); ctx.addCookies = async () => {}; ctx.close = async () => {};
  const page = { at: 'http://b/in', context: () => ctx, url: () => page.at, evaluate: async fn => fn() };
  const w = m.watchContext(ctx), log = [], t0 = Date.now();
  const req = (pg, opts = {}) => ({ url: () => 'http://127.0.0.1:1/r', resourceType: () => 'other',
    failure: () => ({ errorText: 'net::ERR_ABORTED' }), redirectedFrom: () => opts.from || null,
    frame: () => { if (pg === 'worker') throw new Error('no frame'); return { page: () => pg }; } });
  const t = { nav: async u => { log.push(Date.now() - t0); page.at = u; ctx.emit('requestfailed', req(page)); } };
  return { ctx, w, page, log, t, req, t0 };
};
(async () => {
  // a request of the login page answered after 200 ms, after one redirect; meanwhile another page's request and a
  // worker's never end, and one of the login page fails on its own
  const a = visit(), r1 = a.req(a.page), r2 = a.req(a.page, { from: r1 }), failsAlone = a.req(a.page);
  a.ctx.emit('request', r1); a.ctx.emit('request', a.req({})); a.ctx.emit('request', a.req('worker'));
  a.ctx.emit('request', failsAlone); a.ctx.emit('requestfailed', failsAlone);
  setTimeout(() => a.ctx.emit('request', r2), 100);
  setTimeout(() => a.ctx.emit('requestfinished', r2), 200);
  await L.PAGES.B.flow(a.page, a.t, false);
  // a request of the login page that never ends, under a shorter limit than the stage's own (reported below)
  const b = visit(), limit = m.quiet.limitMs;
  b.ctx.emit('request', b.req(b.page));
  m.quiet.limitMs = 300;
  const e = await L.PAGES.B.flow(b.page, b.t, false).then(() => null, e => e);
  m.quiet.limitMs = limit;
  // discovery's own login leaves the same way: its page's request is answered after 150 ms
  const c = visit(), rc = c.req(c.page);
  global.window = {};
  global.fetch = () => Promise.resolve({ type: 'basic', status: 200, arrayBuffer: () => Promise.resolve(new ArrayBuffer(0)) });
  c.page.evaluate = async (fn, arg) => fn(arg);
  c.t.after = async cond => { while (!cond()) await new Promise(r => setTimeout(r, 5)); };
  c.ctx.emit('request', rc);
  setTimeout(() => c.ctx.emit('requestfinished', rc), 150);
  await m.loginFlow('/b', { path: '/l', method: 'POST', headers: {}, body: '{}', expect_status: 200 })(c.page, c.t);
  // a page quiet when the flow starts, whose request (the icon, say) starts 20 ms later and ends at 120 ms
  const d = visit(), rd = d.req(d.page);
  setTimeout(() => d.ctx.emit('request', rd), 20);
  setTimeout(() => d.ctx.emit('requestfinished', rd), 120);
  await L.PAGES.B.flow(d.page, d.t, false);
  console.log(JSON.stringify({ navs: a.log, loginNavs: c.log, lateNavs: d.log, leaving: a.w.failed.map(f => f.leaving),
    timedOut: { exit: m.exitCodeOf(e), navs: b.log.length, ms: Date.now() - b.t0, message: e && e.message }, limit }));
})();
""", pages=[{"letter": "A", "path": "/in"}, {"letter": "B", "path": "/in", "target": "/b"}], session_file=session)
        # it left once, after the request's answer (200 ms) and a quiet spell, not before
        self.assertEqual(len(got["navs"]), 1)
        self.assertGreaterEqual(got["navs"][0], 200)
        self.assertEqual(len(got["loginNavs"]), 1)
        self.assertGreaterEqual(got["loginNavs"][0], 150)
        # quiet means quiet for a spell: a request that starts just after the flow does is waited for too
        self.assertEqual(len(got["lateNavs"]), 1)
        self.assertGreaterEqual(got["lateNavs"][0], 120)
        # the failure on its own came before leaving (0: a real failure); the one our navigation caused after (1)
        self.assertEqual(got["leaving"], [0, 1])
        # a request still in flight past the bound is a time-out (exit 7) and the flow never leaves
        self.assertEqual((got["timedOut"]["exit"], got["timedOut"]["navs"]), (7, 0))
        self.assertGreaterEqual(got["timedOut"]["ms"], 300)
        self.assertEqual(got["timedOut"]["message"], "a request of the login page still in flight after 300 ms")
        # the stage's own limit: three times the ordered replay's stall window (lib.js ORDER_WAIT_MS, 5000 ms), so
        # the replay's stall is classified first (the quiet-race test), and below lib.js's WAIT_REAL_MS (20000 ms)
        self.assertEqual(got["limit"], 15000)

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_a_visit_that_lands_on_the_login_page_instead_of_its_target_fails_as_its_own_cause(self):
        # an application answers a target opened with an expired session cookie by sending the browser to its login
        # page, whose title may be the target's too; the visit must fail, by the page's URL and its password fields
        # (not its title), as its own cause (tryout cause 12, exit 8) and not pass on the login page. The stand-in
        # application sends a target opened without a live cookie to /in?next=..., shows a password field on /in,
        # and on a target when told to (formAt); its login sets a session cookie in the context that sent it.
        session = os.path.join(self.root, "session.json")
        lib = """
const { EventEmitter } = require('events');
const L = module.exports = { PAGES: {}, BASE: 'http://b', NAV_VT_MS: 1, CONTEXT: {}, launchOptions: () => ({}), ctxs: [],
  app: { refuse: null, formAt: null, drift: null },
  // the settle of a page at app.drift sends it to the login page (a session that ends during discovery's visit)
  realDriver: page => ({ nav: async u => page.go(u),
    adv: async () => { const at = new URL(page.at).pathname; if (at === L.app.drift) { page.at = L.BASE + '/in?next=' + at; page.fields = 1; } },
    after: async cond => { while (!cond()) await new Promise(r => setTimeout(r, 5)); },
    capture: async () => { page.shots++; return 'shot'; } }),
  chromium: { launch: async () => ({ close: async () => {}, newContext: async () => L.context() }) },
  context() {
    const c = new EventEmitter();
    c.cookies = []; c.closed = 0; c.addCookies = async cs => { c.cookies.push(...cs); }; c.close = async () => { c.closed = 1; };
    c.storageState = async () => ({ cookies: c.cookies, origins: [] });
    c.newPage = async () => {
      const p = { at: 'about:blank', fields: 0, shots: 0, context: () => c, url: () => p.at, title: async () => 'Same title' };
      p.evaluate = async (fn, arg) => { global.document = { body: { innerText: 'text' }, querySelectorAll: () => Array(p.fields) }; return fn(arg); };
      p.go = u => {
        const path = new URL(u).pathname, live = c.cookies.some(k => k.expires === -1 || k.expires > Date.now() / 1000);
        if (path !== '/in' && (!live || L.app.refuse === path)) { p.at = L.BASE + '/in?next=' + path; p.fields = 1; return; }
        p.at = u; p.fields = path === '/in' || L.app.formAt === path ? 1 : 0;
      };
      return p;
    };
    L.ctxs.push(c);
    return c;
  } };
"""
        # B's target showed no password field signed in (0), C's one (1: say, a form to change the password)
        pages = [{"letter": "A", "path": "/in", "target": None}, {"letter": "B", "path": "/in", "target": "/b", "password_fields": 0},
                 {"letter": "C", "path": "/in", "target": "/c", "password_fields": 1},
                 {"letter": "D", "path": "/in", "target": "/d", "password_fields": 0}]
        got = self.stage_d_cjs("""
global.window = {};
const fs = require('fs'), L = require(require('path').join(JSON.parse(fs.readFileSync(cfg, 'utf8')).harness, 'lib'));
global.fetch = () => { L.ctxs[L.ctxs.length - 1].cookies.push({ name: 's', value: 'v', expires: -1 });
  return Promise.resolve({ type: 'basic', status: 200, arrayBuffer: () => Promise.resolve(new ArrayBuffer(0)) }); };
L.app.refuse = '/c';  // discovery: C's target sends the signed-in browser to the login page
L.app.drift = '/d';   // and D's reaches its target, then lands on the login page during its settle
const outcome = (e, step) => (e ? { step, off: String(e.message).startsWith('the visit did not reach its target signed in') ? 1 : 0,
  exit: m.exitCodeOf(e), cause: m.tryFailure(String(e.message) + '\\n', 'no recording', '/b').cause } : 'passed');
// a run (run-one.js: the flow, then the capture) or a recorded visit (record-har.js: the flow, then the context's close)
async function visit(x, end, drift, brief) {
  const ctx = await (await L.chromium.launch()).newContext(), page = await ctx.newPage(), t = L.realDriver(page);
  let step = 'flow';  // where the visit failed: its flow (at the navigation to the target), its capture or its close
  try {
    await t.nav(L.BASE + '/in');
    await L.PAGES[x].flow(page, t, false);
    if (drift) { page.at = L.BASE + '/in?next=/' + x.toLowerCase(); page.fields = 1; }  // the session ends during the visit
    if (brief) page.fields = 0;  // the target's login form was there only until the page's session check returned
    step = end;
    if (end === 'capture') { await t.capture(); await t.capture(); step = 'close'; }
    await ctx.close();
    return { outcome: 'passed', shots: page.shots, closed: ctx.closed };
  } catch (e) {
    if (end === 'capture') await ctx.close();
    return { outcome: outcome(e, step), shots: page.shots, closed: ctx.closed };
  }
}
m.ran.then(async () => {
  const discovered = JSON.parse(fs.readFileSync(out, 'utf8')).map(r => [r.letter, r.login_ok, r.off_target, r.password_fields]);
  L.app.refuse = null; L.app.drift = null;
  const r = { live: await visit('B', 'capture'), baselineOne: (L.app.formAt = '/c', await visit('C', 'capture')) };
  r.formAtTarget = (L.app.formAt = '/b', await visit('B', 'capture'));
  r.briefForm = await visit('B', 'capture', false, true);
  r.briefFormRecorded = await visit('B', 'close', false, true);
  L.app.formAt = null;
  r.endedRun = await visit('B', 'capture', true);
  r.endedRecording = await visit('B', 'close', true);
  fs.writeFileSync(%r, JSON.stringify([{ name: 's', value: 'v', expires: 1 }]));  // the session cookie has expired
  r.expired = await visit('B', 'capture');
  console.log(JSON.stringify({ discovered, ...r }));
});
""" % session, lib=lib, pages=pages, session_file=session, settle_ms=1,
            login={"path": "/l", "method": "POST", "headers": {}, "body": "{}", "expect_status": 200})
        # discovery: A has no target; B logged in and landed (no password field); C's visit landed on the login page
        # at its navigation, D's at the end of its visit
        self.assertEqual(got["discovered"], [["A", 1, 0, 1], ["B", 1, 0, 0], ["C", 0, 1, -1], ["D", 0, 1, -1]])
        off = lambda step: {"step": step, "off": 1, "exit": 8, "cause": 12}
        self.assertEqual(got["live"], {"outcome": "passed", "shots": 2, "closed": 1})
        # a target that shows a password field signed in is checked by its URL alone
        self.assertEqual(got["baselineOne"], {"outcome": "passed", "shots": 2, "closed": 1})
        # a login form at the target's own URL, where discovery saw none at the end of its visit: the field count is
        # compared at the visit's end only, the moment discovery took it, so the run fails before its capture
        self.assertEqual(got["formAtTarget"], {"outcome": off("capture"), "shots": 0, "closed": 1})
        # a signed-in target that shows a login form right after the navigation, until its session check returns,
        # and none at the visit's end, as at the end of discovery's: the run and the recorded visit pass
        self.assertEqual(got["briefForm"], {"outcome": "passed", "shots": 2, "closed": 1})
        self.assertEqual(got["briefFormRecorded"], {"outcome": "passed", "shots": 0, "closed": 1})
        # a visit that reached its target and was sent to the login page before its end: the run fails before its
        # capture, the recorded visit at its context's close (which still closes it)
        self.assertEqual(got["endedRun"], {"outcome": off("capture"), "shots": 0, "closed": 1})
        self.assertEqual(got["endedRecording"], {"outcome": off("close"), "shots": 0, "closed": 1})
        # the expired cookie: the target's navigation lands on the login page, and the flow fails there, before
        # anything else of the visit runs
        self.assertEqual(got["expired"], {"outcome": off("flow"), "shots": 0, "closed": 1})

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_paused_page_time_drivers_give_the_login_page_its_quiet_spell(self):
        # the quiet wait runs in real time; under slice 4's Playwright clock and virtual time the page's own time is
        # paused between the harness's calls, so a timer of the login page would get none of the wait's 50 ms. With
        # those two drivers the flow first moves the page's time 50 ms, before the wait and the navigation; the
        # real-time ones (real, frames) run the page's time during the wait and get no extra call
        session = os.path.join(self.root, "session.json")
        with open(session, "w") as f:
            json.dump([], f)
        lib = """
const { EventEmitter } = require('events');
const driver = name => page => ({ nav: async u => { page.calls.push('nav'); page.at = u; },
  adv: async ms => { page.calls.push(name + ' ' + ms); }, capture: async () => {} });
module.exports = { PAGES: {}, BASE: 'http://b', NAV_VT_MS: 1, launchOptions: () => ({}),
  realDriver: driver('real'), clockDriver: driver('clock'), frameDriver: driver('frames'), vtDriver: driver('vt'),
  chromium: { launch: async () => ({ close: async () => {}, newContext: async () => {
    const c = new EventEmitter(); c.close = async () => {}; c.addCookies = async () => {};
    c.newPage = async () => { const p = { calls: [], at: 'about:blank', context: () => c, url: () => p.at, evaluate: async () => 0 }; return p; };
    return c; } }) } };
"""
        got = self.stage_d_cjs("""
process.exit = () => {};
const L = require(require('path').join(JSON.parse(require('fs').readFileSync(cfg, 'utf8')).harness, 'lib'));
(async () => {
  const r = {};
  for (const name of ['realDriver', 'clockDriver', 'frameDriver', 'vtDriver']) {
    const page = await (await (await L.chromium.launch()).newContext()).newPage();
    await L.PAGES.B.flow(page, L[name](page, {}, 0, false), false);
    r[name] = page.calls;
  }
  console.log(JSON.stringify(r));
})();
""", lib=lib, session_file=session, pages=[{"letter": "A", "path": "/in"}, {"letter": "B", "path": "/in", "target": "/b"}])
        self.assertEqual(got, {"realDriver": ["nav"], "clockDriver": ["clock 50", "nav"], "frameDriver": ["nav"],
                               "vtDriver": ["vt 50", "nav"]})

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_a_time_out_of_the_navigation_to_the_target_is_told_apart_from_one_of_the_first_navigation(self):
        # run-one.js writes the first line of the message and the stack; a Playwright time-out of the flow's navigation
        # to its target (leaveFor) is wait 2, the same time-out of the page's first navigation wait 1, and the mark
        # changes neither the message nor the time-out's exit
        session = os.path.join(self.root, "session.json")
        with open(session, "w") as f:
            json.dump([], f)
        got = self.stage_d_cjs("""
process.exit = () => {};
const { EventEmitter } = require('events');
const L = require(require('path').join(JSON.parse(require('fs').readFileSync(cfg, 'utf8')).harness, 'lib'));
const timeout = () => { const e = new Error('page.goto: Timeout 15000ms exceeded.\\nCall log:\\n  - navigating'); e.name = 'TimeoutError'; return e; };
const errorTxt = e => String(e.message).split('\\n')[0] + '\\n' + String(e.stack) + '\\n';  // as run-one.js writes it
(async () => {
  const ctx = new EventEmitter(); ctx.addCookies = async () => {}; ctx.close = async () => {};
  m.watchContext(ctx);
  const t = { nav: async () => { throw timeout(); } };
  const e = await L.PAGES.B.flow({ context: () => ctx }, t, false).then(() => null, e => e), first = timeout();
  console.log(JSON.stringify({ target: m.tryFailure(errorTxt(e), 'no recording', '/b'), first: m.tryFailure(errorTxt(first), 'no recording', '/b'),
    message: e.message === first.message, exit: m.exitCodeOf(e) === m.exitCodeOf(first) }));
})();
""", pages=[{"letter": "A", "path": "/in"}, {"letter": "B", "path": "/in", "target": "/b"}], session_file=session)
        self.assertEqual((got["target"]["cause"], got["target"]["wait"]), (8, 2))
        self.assertEqual((got["first"]["cause"], got["first"]["wait"]), (8, 1))
        self.assertTrue(got["message"])
        self.assertTrue(got["exit"])

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_stage_d_cjs_accepts_the_stated_login_and_exits_with_the_kind_of_failure(self):
        # stage_d.cjs's failure messages may hold a path and stay in the bulk folder; its
        # exit code is all the outputs say about them, so each kind must keep its code
        got = self.stage_d_cjs("""
const t = new Error('x'); t.name = 'TimeoutError';
const msgs = ['A: request failed during the recording: GET u', 'A: HAR entry GET u has no response event',
  'A: 2 answered request(s) missing from the HAR', 'login answered with status 401',
  'the visit did not reach its target signed in: path 0, password fields 1', 'other'];
console.log(JSON.stringify({ exits: [...msgs.map(s => m.exitCodeOf(new Error(s))), m.exitCodeOf(t), m.exitCodeOf(undefined)],
  login: [[200, 200], [401, 200], [300, 302], [300, 200], [-1, 200], [302, 302]].map(([s, e]) => m.loginAccepted(s, e)) }));
""")
        self.assertEqual(got["exits"], [3, 4, 5, 6, 8, 1, 7, 1])
        # an opaque redirect (300) is accepted only when the profile states a redirect
        self.assertEqual(got["login"], [True, False, True, False, False, True])

    def test_the_login_counts_find_the_largest_number_in_a_window_and_the_first_refusal(self):
        # the app refuses a fourth login within 60 s; the counts must show how many logins
        # fell within the window and which one was refused first, in which recorded visit
        lines = [json.dumps({"cmd": "x", "visit": v, "t": t, "status": st})
                 for v, t, st in ((-1, 0, 200), (-1, 1000, 200), (0, 2000, 200), (1, 59_999, 429), (2, 61_000, 302))]
        got = stage_cd.login_counts(lines + ["not json", "{}"], 200)
        self.assertEqual(got, {"attempts": 5, "largest_in_window": 4, "refused": 2, "refused_number": 4,
                               "refused_status": 429, "refused_in_visits": 1})
        # a stated redirect accepts an opaque one, as stage_d.cjs does
        self.assertEqual(stage_cd.login_counts(lines[4:], 302)["refused"], 0)
        self.assertEqual(stage_cd.login_counts([], 200), {"attempts": 0, "largest_in_window": 0, "refused": 0,
                                                          "refused_number": 0, "refused_status": 0, "refused_in_visits": -1})

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_the_stage_logs_in_once_whatever_the_number_of_pages_visits_and_runs(self):
        # the application refuses a fourth login of one account within 60 s, and the first
        # real quick run's recording, logging in on every visit, was refused at its second
        # visit. Discovery logs in once and keeps the login's cookies; every later visit of
        # every logged-in page, in the recording and the runs, adds them to its own context
        # and opens its target, sending no login.
        lib = """
const L = module.exports = { PAGES: {}, BASE: 'http://b', NAV_VT_MS: 1, CONTEXT: {}, launchOptions: () => ({}), ctxs: [],
  realDriver: page => ({ nav: async u => { page.navs.push(u); }, adv: async () => {},
    after: async cond => { while (!cond()) await new Promise(r => setTimeout(r, 5)); } }),
  chromium: { launch: async () => ({ close: async () => {}, newContext: async () => L.context() }) },
  context() {
    const c = { added: [], on: () => {}, close: async () => {}, addCookies: async cs => { c.added.push(...cs); },
      storageState: async () => ({ cookies: [{ name: 's', value: 'v' }], origins: [] }) };
    c.newPage = async () => { const p = { navs: [], context: () => c, evaluate: async (fn, arg) => fn(arg), title: async () => 'T',
      url: () => p.navs[p.navs.length - 1] || 'about:blank' }; return p; };
    L.ctxs.push(c);
    return c;
  } };
"""
        session = os.path.join(self.root, "session.json")
        pages = [{"letter": "A", "path": "/in", "target": None}, {"letter": "B", "path": "/in", "target": "/b"},
                 {"letter": "C", "path": "/in", "target": "/c"}]
        got = self.stage_d_cjs("""
let sent = 0;
global.window = {};
global.document = { body: { innerText: 'text' }, querySelectorAll: () => [] };
global.fetch = () => { sent++; return Promise.resolve({ type: 'basic', status: 200, arrayBuffer: () => Promise.resolve(new ArrayBuffer(0)) }); };
const L = require(require('path').join(JSON.parse(require('fs').readFileSync(cfg, 'utf8')).harness, 'lib'));
m.ran.then(async () => {
  const discovered = JSON.parse(require('fs').readFileSync(out, 'utf8')).map(r => r.login_ok);
  const later = [];
  for (let v = 0; v < 3; v++) for (const x of ['B', 'C']) {
    const page = await (await (await L.chromium.launch()).newContext()).newPage();
    await L.PAGES[x].flow(page, L.realDriver(page), false);
    later.push([page.navs, page.context().added.map(c => c.name)]);
  }
  const fs = require('fs'), mode = fs.existsSync(%r) ? fs.statSync(%r).mode & 0o777 : -1;
  console.log(JSON.stringify({ sent, discovered, later, mode }));
});
""" % (session, session), lib=lib, pages=pages, session_file=session, settle_ms=1,
            login={"path": "/l", "method": "POST", "headers": {}, "body": "{}", "expect_status": 200})
        self.assertEqual(got["sent"], 1)
        self.assertEqual(got["discovered"], [1, 1, 1])
        self.assertEqual(got["later"], [[["http://b/b"], ["s"]], [["http://b/c"], ["s"]]] * 3)
        # the cookies of the login stay readable by the stage only
        self.assertEqual(got["mode"], 0o600)

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_the_login_flow_logs_each_login_with_its_status(self):
        # each login the page sends is logged, the refused one and one never answered too
        log = os.path.join(self.root, "logins.jsonl")
        got = self.stage_d_cjs("""
global.window = {};
let answer = 429;
global.fetch = () => Promise.resolve({ type: 'basic', status: answer, arrayBuffer: () => Promise.resolve(new ArrayBuffer(0)) });
global.document = { querySelectorAll: () => [] };  // the target shows no password field
const ctx = new (require('events'))(); m.watchContext(ctx);
const page = { evaluate: async (fn, arg) => fn(arg), context: () => ctx, url: () => 'http://b/target' };
const t = { after: async cond => { while (!cond()) await new Promise(r => setTimeout(r, 5)); }, nav: async () => {} };
const spec = { path: '/l', method: 'POST', headers: {}, body: '{}', expect_status: 200 };
const late = { after: async () => { throw new Error('late'); }, nav: async () => {} };
m.loginFlow('/target', spec)(page, t).catch(() => {})
  .then(() => { answer = 200; return m.loginFlow('/target', spec)(page, t); })
  .then(() => m.loginFlow('/target', spec)(page, late).catch(() => {}))
  .then(() => console.log('{}'));
""", login_log=log)
        self.assertEqual(got, {})
        with open(log) as f:
            rows = [json.loads(x) for x in f]
        self.assertEqual([(r["cmd"], r["visit"], r["status"]) for r in rows],
                         [("discover", -1, 429), ("discover", -1, 200), ("discover", -1, 0)])
        self.assertTrue(all(isinstance(r["t"], int) and r["t"] > 0 for r in rows))

    @unittest.skipUnless(shutil.which("node"), "node is not on PATH")
    def test_the_login_flow_leaves_the_page_only_after_the_login_body_is_read(self):
        # fetch resolves on the headers; leaving the page before the body has arrived
        # aborts the login request, which record-har.js counts as a failed request (the
        # first stage D quick run failed so). The page's fetch here answers its headers at
        # once and its body later; the flow must navigate after the body, with the status.
        got = self.stage_d_cjs("""
const log = [];
global.window = {};
global.fetch = () => Promise.resolve({ type: 'basic', status: 200,
  arrayBuffer: () => new Promise(r => setTimeout(() => { log.push('body read'); r(new ArrayBuffer(0)); }, 50)) });
global.document = { querySelectorAll: () => [] };  // the target shows no password field
const ctx = new (require('events'))(); m.watchContext(ctx);
const page = { evaluate: async (fn, arg) => fn(arg), context: () => ctx, url: () => 'http://b/target' };
const t = { after: async cond => { while (!cond()) await new Promise(r => setTimeout(r, 5)); },
  nav: async url => log.push('nav ' + url) };
const spec = { path: '/l', method: 'POST', headers: {}, body: '{}', expect_status: 200 };
m.loginFlow('/target', spec)(page, t).then(() => {
  global.fetch = () => Promise.resolve({ type: 'basic', status: 200, arrayBuffer: () => Promise.reject(new Error('reset')) });
  return m.loginFlow('/target', spec)(page, t).then(() => 'accepted', e => e.message);
}).then(second => console.log(JSON.stringify({ log, second })));
""")
        self.assertEqual(got["log"], ["body read", "nav http://b/target"])
        # a body that cannot be read is a network failure, not an accepted login
        self.assertEqual(got["second"], "login answered with status -1")

    def test_every_check_a_stage_records_is_one_it_names(self):
        tree = ast.parse(open(os.path.join(SLICE, "guest", "stage_cd.py")).read())
        classes = {n.name: n for n in tree.body if isinstance(n, ast.ClassDef)
                   and hasattr(getattr(stage_cd, n.name), "CHECK_IDS")}
        self.assertEqual(sorted(classes), ["StageC", "StageCD", "StageD"])
        for name, node in classes.items():
            cls = getattr(stage_cd, name)
            used = {c.args[0].value for c in ts.calls(node, "check") if isinstance(c.args[0], ast.Constant)}
            with self.subTest(stage=name):
                self.assertTrue(used)
                self.assertEqual(used - set(cls.CHECK_IDS), set())
        for cls in (stage_cd.StageC, stage_cd.StageD):
            self.assertEqual(len(cls.CHECK_IDS), len(set(cls.CHECK_IDS)))
            self.assertIn("tools_present", cls.CHECK_IDS)


# ---------------------------------------------------------------- cleanup when a phase fails

class Cleanup(Fakes):
    def sleeper(self, st, name="helper"):
        return st.start_proc(["/bin/sleep", "60"], os.path.join(self.root, f"{name}.log"))

    def gone(self, pid):
        t0 = time.monotonic()
        while time.monotonic() - t0 < 5:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return True
            REAL_SLEEP(0.05)
        return False

    def test_a_failed_phase_ends_every_helper_it_left_running(self):
        st = self.stage(stage_cd.StageC)
        p = self.sleeper(st)
        path = os.path.join(self.root, "pg.jsonl")
        with open(path, "w") as f:
            f.write(json.dumps(entry(1, "C", "startup", b"x")) + "\n")
        s = st.start_standin(path)

        def phase():
            raise RuntimeError("phase failed")
        with self.assertRaises(RuntimeError):
            st.guarded(phase)()
        self.assertIsNotNone(p.poll())
        self.assertTrue(s.stopped)
        self.assertFalse(s.acceptor.is_alive())
        self.assertEqual((st.procs, st.standins), ([], []))

    def test_a_recording_whose_session_fails_ends_the_boundary_and_the_server(self):
        st = self.stage(stage_cd.StageC)
        st.bench = types.SimpleNamespace(wait_listen=lambda *a: None)
        st.wait_ready_once = lambda srv: (1, 200)
        started = []
        start_proc = st.start_proc
        st.start_proc = lambda cmd, logpath, **k: started.append(start_proc(["/bin/sleep", "60"], logpath)) or started[-1]

        def broken(*a):
            raise OSError("connection refused")
        with mock.patch.object(stage_cd.session_http, "run_session", broken), self.assertRaises(OSError):
            st.record_arm("record", 1)
        self.assertIsNotNone(started[0].poll())
        self.assertTrue(st.server.stopped)
        self.assertEqual(st.procs, [])

    def test_a_replay_whose_server_does_not_start_ends_the_stand_in(self):
        st = self.stage(stage_cd.StageC)
        rec = os.path.join(self.root, "rec")
        os.makedirs(rec)
        with open(os.path.join(rec, "pg.jsonl"), "w") as f:
            f.write(json.dumps(entry(1, "C", "startup", b"x")) + "\n")
        st.recordings[1] = {"dir": rec, "recs": []}
        st.fresh_app_only = lambda: None
        self.fail_start = True
        made = []
        start_standin = st.start_standin
        st.start_standin = lambda path: made.append(start_standin(path)) or made[-1]
        with self.assertRaises(RuntimeError):
            st.replay_arm(1, "no_db", False, None, None)
        self.assertTrue(made[0].stopped)
        self.assertFalse(made[0].acceptor.is_alive())
        self.assertEqual(st.standins, [])

    def test_a_node_command_past_its_time_is_ended_with_its_whole_group(self):
        st = self.stage(stage_cd.StageD)
        pidfile = os.path.join(self.root, "child")
        start_proc = st.start_proc
        st.start_proc = lambda cmd, logpath, **k: start_proc(
            ["/bin/sh", "-c", f"/bin/sleep 60 & echo $! > {pidfile}; wait"], logpath, cwd=self.root)
        with mock.patch.object(stage_cd.mf, "note", lambda m: None):
            rc = st.node("x", ["discover"], timeout=1)
        self.assertIsNone(rc)
        with open(pidfile) as f:
            self.assertTrue(self.gone(int(f.read())), "the node command's child outlived it")
        self.assertEqual([s for s in st.samples if s["kind"] == "node"], [{"kind": "node", "command": "x", "exit": -1}])
        self.assertEqual(st.procs, [])

    def test_the_long_runs_that_fail_still_remove_the_config_and_stop_the_server_and_database(self):
        st = self.stage(stage_cd.StageD)
        st.new_server().start()
        st.w0 = {}  # as phase_pages leaves it
        st.write_config()

        def broken(*a, **k):
            raise RuntimeError("node failed to start")
        st.node = broken
        with self.assertRaises(RuntimeError):
            st.phase_long()
        self.assertFalse(os.path.exists(stage_cd.D_CONFIG))
        self.assertTrue(st.server.stopped)
        st.pg.stop.assert_called()

    def test_a_failed_stage_d_phase_removes_its_config(self):
        st = self.stage(stage_cd.StageD)
        st.write_config()
        self.assertEqual(os.stat(stage_cd.D_CONFIG).st_mode & 0o777, 0o600)

        def phase():
            raise mf.Abort()
        with self.assertRaises(mf.Abort):
            st.guarded(phase)()
        self.assertFalse(os.path.exists(stage_cd.D_CONFIG))

    def test_a_stop_signal_ends_the_run_through_its_cleanup(self):
        # systemd stops a unit with TERM; a terminal sends INT or HUP. The stage's own
        # main runs; only the profile and stage A's run (here: write the config, then
        # wait) are stand-ins.
        child = """
import sys, time
sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])
import mf, stage_cd
stage_cd.D_CONFIG = sys.argv[2]
def stage_a_run(self):
    open(stage_cd.D_CONFIG, "w").close()
    print("ready", flush=True)
    time.sleep(60)
def init(self, prof, mode, run_name):
    self.procs, self.standins = [], []
mf.StageA.run = stage_a_run
mf.Profile = lambda path: None
mf.open_run = lambda prof, name: None
stage_cd.StageD.__init__ = init
sys.exit(stage_cd.main(["stage_cd.py", "stage-d", "profile.json", "quick", "r1"]))
"""
        for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            with self.subTest(sig=sig.name):
                cfg = os.path.join(self.secrets, "stage-d.json")
                p = subprocess.Popen([sys.executable, "-I", "-c", child, os.path.join(SLICE, "guest"), cfg],
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                self.addCleanup(p.kill)
                self.assertEqual(p.stdout.readline(), "ready\n", p.stderr.read() if p.poll() is not None else "")
                self.assertTrue(os.path.exists(cfg))
                p.send_signal(sig)
                self.assertEqual(p.wait(20), 128 + sig)
                self.assertFalse(os.path.exists(cfg))
                p.stdout.close()
                p.stderr.close()

    def test_the_scrub_removes_a_runs_files_beside_the_secrets_and_keeps_the_secrets(self):
        for name in mf.SECRETS_RUN_FILES + ("app.env",):
            with open(os.path.join(self.secrets, name), "w") as f:
                f.write("x")
        os.symlink("/nonexistent", os.path.join(self.root, "dangling"))
        os.replace(os.path.join(self.root, "dangling"), os.path.join(self.secrets, mf.SECRETS_RUN_FILES[0]))
        with mock.patch.object(mf, "SECRETS_DIR", self.secrets), \
                mock.patch.object(mf, "run", lambda cmd, check=True, capture=False, **k:
                                  types.SimpleNamespace(returncode=1, stdout="", stderr="")), \
                mock.patch.object(mf.os.path, "isdir", lambda p: False):
            self.assertEqual(mf.scrub(), 0)
        self.assertEqual(os.listdir(self.secrets), ["app.env"])

    def test_the_run_ends_every_helper_also_when_every_phase_passed(self):
        # a helper a phase leaves running on success is ended by the run's own end,
        # after stage A's run has stopped the server and the database
        st = self.stage(stage_cd.StageD)
        left = []
        st.write_config()
        st.phase_list = lambda: (("pages", lambda: left.append(self.sleeper(st))),)
        for name, value in (("route_check", lambda s, cid, fname: s.check(cid, True)), ("write_versions", lambda s: None),
                            ("counters", lambda s: {}), ("outbound", lambda s, c0, j: None)):
            p = mock.patch.object(mf.StageA, name, value)
            p.start()
            self.addCleanup(p.stop)
        with mock.patch.object(mf, "load_secrets", lambda prof: {}), \
                mock.patch.object(mf.subprocess, "Popen", ts.fake_popen), mock.patch.object(mf.time, "sleep", lambda s: None):
            st.run()
        self.assertIsNotNone(left[0].poll())
        self.assertFalse(os.path.exists(stage_cd.D_CONFIG))
        st.pg.stop.assert_called()


# ---------------------------------------------------------------- fixed strings

def cd_literals(src):
    """The fixed text stage_cd.py can write into a run's output or onto the terminal:
    every string of its summary writers and of the module's functions and constants
    they use, and the kinds, ids, keyword names and text values of its check(),
    sample() and session_ok() calls."""
    tree = ast.parse(src)
    out = [s for n in summary_writers(tree) for s in ts.strings(n)
           if not isinstance(n, ast.FunctionDef) or s != ast.get_docstring(n, clean=False)]
    out += [s for c in ts.calls(tree, "say") for a in c.args for s in ts.text_of(a)]
    for c in ts.calls(tree, "check", "sample"):
        out += [s for a in c.args for s in ts.text_of(a)]
        out += [k.arg for k in c.keywords if k.arg] + [s for k in c.keywords for s in ts.text_of(k.value)]
    out += [s for c in ts.calls(tree, "session_ok") if c.args for s in ts.text_of(c.args[0])]
    out += [s for c in ts.calls(tree, "node") if c.args for s in ts.text_of(c.args[0])]  # its sample's command
    out += [s for name in spread_names(tree) for s in dict_text(tree, name)]
    # names that reach the outputs as keys or values
    out += list(stage_cd.RECORD_ARMS) + [a for a, _, _ in stage_cd.REPLAY_ARMS] + list(stage_cd.CTL_COUNTERS)
    out += list(stage_cd.RUN_KINDS) + list(stage_cd.VERDICTS) + list(stage_cd.SIGNALS) + list(stage_cd.CLASSES)
    out += list(stage_cd.FRESH_COPY_METHODS) + list(stage_cd.StageC.CHECK_IDS) + list(stage_cd.StageD.CHECK_IDS)
    out += ["standin_" + k for k in pg_standin.STAT_KEYS] + MODE_KEYS + list(stage_cd.StageC.PHASES)
    out += list(stage_cd.StageD.PHASES)
    return out


def summary_writers(tree, roots=("summary_c", "summary_d")):
    """The summary writers, every module function they call directly or through another,
    and the module-level constants those functions read: a helper that writes a line
    of summary.md is read without being listed."""
    funcs = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
    consts = {t.id: n for n in tree.body if isinstance(n, ast.Assign) for t in n.targets if isinstance(t, ast.Name)}
    seen, todo = set(), list(roots)
    while todo:
        name = todo.pop()
        if name not in seen:
            seen.add(name)
            todo += [n.id for n in ast.walk(funcs[name]) if isinstance(n, ast.Name) and n.id in funcs]
    read = {n.id for f in seen for n in ast.walk(funcs[f]) if isinstance(n, ast.Name) and n.id in consts}
    return [funcs[f] for f in sorted(seen)] + [consts[c] for c in sorted(read)]


def spread_names(tree):
    """The names of the dicts spread (**name) into a check() or sample() call, directly
    or through the update() of another such dict."""
    names, todo = set(), list(ts.calls(tree, "check", "sample"))
    while todo:
        call = todo.pop()
        for k in call.keywords:
            if k.arg is None:
                for n in ast.walk(k.value):
                    if isinstance(n, ast.Name) and n.id not in names:
                        names.add(n.id)
                        todo += [c for c in ts.calls(tree, "update")
                                 if isinstance(c.func.value, ast.Name) and c.func.value.id == n.id]
    return names


def dict_text(tree, name):
    """The fixed text of the keys and values a dict called name is given: where it is
    assigned, updated or has a key set."""
    out = []
    for n in ast.walk(tree):
        if isinstance(n, ast.Assign):
            for t in n.targets:
                if isinstance(t, ast.Name) and t.id == name:
                    out += ts.text_of(n.value)
                elif isinstance(t, ast.Subscript) and isinstance(t.value, ast.Name) and t.value.id == name:
                    out += ts.text_of(t.slice)
        elif isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and n.func.attr == "update" \
                and isinstance(n.func.value, ast.Name) and n.func.value.id == name:
            out += [s for a in n.args for x in ast.walk(a) for s in ts.text_of(x)]
            out += [k.arg for k in n.keywords if k.arg]
    return out


class Vocabulary(unittest.TestCase):
    def test_every_fixed_string_stage_cd_writes_is_in_the_vocabulary(self):
        with open(os.path.join(SLICE, "guest", "stage_cd.py")) as f:
            lits = cd_literals(f.read())
        self.assertGreater(len(lits), 150)
        root = tempfile.mkdtemp(prefix="mf-cd-literals.")
        self.addCleanup(shutil.rmtree, root)
        path = os.path.join(root, "strings.txt")
        with open(path, "w") as f:
            f.write("\n".join(lits) + "\n")
        rc, out = ts.vocab_files(path)
        self.assertEqual(rc, 0, out)


# ---------------------------------------------------------------- the route out

NET_STUBS = {
    "pgrep": 'exit "${FAKE_PGREP:-1}"\n',
    "systemctl": 'printf "%s" "${FAKE_UNITS:-}"\n',
    "systemd-run": "exit 0\n",
    "sleep": "exit 0\n",
    # The guard's table is the file FAKE_ROOT/table (load_guard); its lookup is no change
    # to the route, so it is not logged.
    "nft": 'if [ "$*" = "list table inet mfguard" ]; then [ -e "$FAKE_ROOT/table" ] || exit 1; echo "table inet mfguard {"; exit 0; fi\n'
           'echo "nft $*" >> "$FAKE_NFT_LOG"; cat > /dev/null\n',
    # coreutils' sha256sum, which macOS has only in /sbin, if at all
    "sha256sum": 'shasum -a 256\n',
    # The data disk: blkid -L finds it with FAKE_BLKID=0 (by default it finds none: 2, or
    # fails with any other code); mount copies FAKE_ROOT/disk onto its target, as a kept
    # disk's files appear on /data, or fails with FAKE_MOUNT_RC; mountpoint answers whether
    # it was. Each mount's arguments go to FAKE_ROOT/mount.log.
    "blkid": 'rc=${FAKE_BLKID:-2}; [ "$rc" != 0 ] || echo /dev/vdb; exit "$rc"\n',
    "mountpoint": '[ -e "$FAKE_ROOT/mounted" ]\n',
    "mount": 'echo "$*" >> "$FAKE_ROOT/mount.log"; [ "${FAKE_MOUNT_RC:-0}" = 0 ] || exit "$FAKE_MOUNT_RC"\n'
             'for t; do :; done; cp -R "$FAKE_ROOT/disk/." "$t/" && touch "$FAKE_ROOT/mounted"\n',
}


class NetCopy(unittest.TestCase):
    """A copy of net.sh whose absolute paths are moved into a scratch folder, with the
    machine's commands stubbed (STUBS): pgrep finds no process, systemctl lists no running
    stage. The copy's appdata.py is the slice's, rooted at the scratch folder."""
    STUBS = NET_STUBS

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-net-test.")
        self.addCleanup(shutil.rmtree, self.root)
        r = self.root
        with open(os.path.join(SLICE, "guest", "net.sh")) as f:
            text = f.read()
        appdata = os.path.join(r, "appdata.py")
        with open(appdata, "w") as f:
            f.write(f"import sys\nsys.path.insert(0, {os.path.join(SLICE, 'guest')!r})\nimport appdata\n"
                    f"appdata.ROOT = {r!r}\nsys.exit(appdata.main(sys.argv))\n")
        self.assertEqual(text.count("DATA=/data "), 1)
        moved = text.replace("/data/", f"{r}/data/").replace("/var/lib/mf/", f"{r}/var/lib/mf/") \
            .replace("/etc/nftables.conf", f"{r}/etc/nftables.conf").replace("/opt/mf/appdata.py", appdata) \
            .replace("DATA=/data ", f"DATA={r}/data ")
        # every path the refusals read is moved, and none is left pointing at the machine
        for p in ("/data/private", "/appdata.py", "/var/lib/mf/secrets/creds.json", "/var/lib/mf/secrets/stage-d.json"):
            self.assertTrue(r + p in moved, p)
        for p in ("/data/", "/var/lib/mf/", "/etc/nftables.conf"):
            self.assertEqual(moved.count(p), moved.count(r + p), p)
        self.assertNotIn("/opt/mf/appdata.py", moved)
        self.script = os.path.join(r, "net.sh")
        with open(self.script, "w") as f:
            f.write(moved)
        bin_dir = os.path.join(r, "bin")
        os.makedirs(bin_dir)
        for name, body in self.STUBS.items():
            write_script_sh(bin_dir, name, body)
        for d in ("data/private", "data/dumps", "var/lib/mf/secrets", "etc"):
            os.makedirs(os.path.join(r, d))
        self.nft_log = os.path.join(r, "nft.log")
        self.env = {"PATH": f"{bin_dir}:/usr/bin:/bin", "FAKE_NFT_LOG": self.nft_log, "FAKE_ROOT": r}

    def put(self, rel):
        path = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        open(path, "w").close()
        return path

    def load_guard(self, digest=None):
        """The guard as close leaves it: its table, and the hash of the table as the nft
        stubs list it, or DIGEST, in the copy's guard.sha256."""
        self.put("table")
        with open(os.path.join(self.root, "var/lib/mf/guard.sha256"), "w") as f:
            f.write((digest or hashlib.sha256(b"table inet mfguard {\n").hexdigest()) + "\n")

    def mounts(self):
        try:
            with open(os.path.join(self.root, "mount.log")) as f:
                return f.read().splitlines()
        except FileNotFoundError:
            return []

    def kept(self, rel=None):
        os.makedirs(os.path.join(self.root, "disk"))
        if rel:
            self.put(os.path.join("disk", rel))


class NetOpen(NetCopy):
    """net.sh open's refusals, with the guard loaded as close leaves it; nft notes each
    call that changes the route (the route opening). appdata.py makes the database,
    application, stage and dump refusals."""

    def setUp(self):
        super().setUp()
        self.load_guard()

    def open(self, **env):
        if os.path.exists(self.nft_log):
            os.unlink(self.nft_log)
        # stdin from /dev/null: the nft stub drains its input, which must not be the caller's
        p = subprocess.run(["/bin/bash", self.script, "open"], env={**self.env, **env}, stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=30)
        return p.returncode, p.stderr, os.path.exists(self.nft_log)

    def test_with_nothing_of_a_run_left_the_route_opens(self):
        rc, err, opened = self.open()
        self.assertEqual((rc, opened), (0, True), err)

    def test_a_runs_private_files_keep_the_route_closed(self):
        for rel in ("data/private/sample/r1/run.log", "data/private/sample/r1.bulk/pages.json",
                    "var/lib/mf/secrets/creds.json", "var/lib/mf/secrets/stage-d.json"):
            with self.subTest(left=rel):
                path = self.put(rel)
                rc, err, opened = self.open()
                self.assertEqual((rc, opened), (1, False))
                self.assertIn("refusing to open the route: a run's private files are present", err)
                os.unlink(path)
                shutil.rmtree(os.path.join(self.root, "data/private"))
                os.makedirs(os.path.join(self.root, "data/private"))
        # an empty folder of a run is still a run's
        os.makedirs(os.path.join(self.root, "data/private/sample"))
        self.assertEqual(self.open()[0::2], (1, False))

    def test_a_database_an_application_a_stage_or_a_dump_keeps_the_route_closed(self):
        for name, env, rel in (("database or application", {"FAKE_PGREP": "0"}, None),
                               ("stage", {"FAKE_UNITS": "mf-stage-c-r1.service loaded active running"}, None),
                               ("dump", {}, "data/dumps/app.dump")):
            with self.subTest(case=name):
                path = self.put(rel) if rel else None
                rc, _, opened = self.open(**env)
                self.assertEqual((rc, opened), (1, False))
                if path:
                    os.unlink(path)

    # A data disk an earlier VM left, which Lima kept and run.sh uses again (kept), is not
    # yet mounted on a VM just made: what it holds is seen only once open has mounted it.
    def test_a_kept_data_disk_holding_subject_data_is_mounted_and_keeps_the_route_closed(self):
        for rel, says in (("dumps/app.dump", "subject data or a process of it is present"),
                          ("private/sample/r1/run.log", "a run's private files are present")):
            with self.subTest(holds=rel):
                saved = self.root + ".saved"
                shutil.copytree(self.root, saved, symlinks=True)
                try:
                    self.kept(rel)
                    rc, err, opened = self.open(FAKE_BLKID="0")
                    self.assertEqual((rc, opened), (1, False), err)
                    self.assertIn(says, err)
                    self.assertEqual(self.mounts(), [f"-o noatime /dev/vdb {self.root}/data"])
                finally:
                    shutil.rmtree(self.root)
                    shutil.move(saved, self.root)

    def test_a_kept_data_disk_holding_nothing_is_mounted_and_the_route_opens(self):
        self.kept()
        rc, err, opened = self.open(FAKE_BLKID="0")
        self.assertEqual((rc, opened), (0, True), err)
        self.assertEqual(len(self.mounts()), 1)

    def test_a_data_disk_already_mounted_is_not_mounted_again(self):
        self.kept()
        self.put("mounted")
        self.assertEqual(self.open(FAKE_BLKID="0")[0::2], (0, True))
        self.assertEqual(self.mounts(), [])

    def test_a_data_disk_that_cannot_be_mounted_or_found_keeps_the_route_closed(self):
        self.kept()
        for name, env in (("mount fails", {"FAKE_BLKID": "0", "FAKE_MOUNT_RC": "32"}),
                          ("blkid fails", {"FAKE_BLKID": "4"})):
            with self.subTest(case=name):
                rc, err, opened = self.open(**env)
                self.assertEqual((rc, opened), (1, False), err)
                self.assertIn("refusing to open the route: the data disk is not mounted", err)

    def test_net_sh_data_mounts_the_kept_disk_and_fails_when_it_cannot(self):
        self.kept("dumps/app.dump")

        def run(**env):
            return subprocess.run(["/bin/bash", self.script, "data"], env={**self.env, **env},
                                  stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
        self.assertEqual(run().returncode, 0)   # no disk labelled mfdata: nothing to mount
        self.assertEqual(self.mounts(), [])
        p = run(FAKE_BLKID="0", FAKE_MOUNT_RC="32")
        self.assertEqual(p.returncode, 1)
        self.assertIn("mounting the data disk failed", p.stderr)
        self.assertEqual(run(FAKE_BLKID="0").returncode, 0)
        self.assertTrue(os.path.exists(os.path.join(self.root, "data/dumps/app.dump")))


# A guest's users are the lines of FAKE_ROOT/passwd; getent passwd answers as glibc's does
# (0 found, 2 not found). useradd and adduser log their arguments to FAKE_ROOT/users.log
# and add the user, or fail with FAKE_USERADD_RC. nft keeps the guard's table as the file
# FAKE_ROOT/table, and, as the real nft, refuses to load a rule set whose meta skuid names a
# user that does not exist, so a close that loads the guard before its users exist fails
# here as it does in a VM just made.
NET_STATE_STUBS = {
    **NET_STUBS,
    "getent": '[ "$1" = passwd ] && grep -qx -- "$2" "$FAKE_ROOT/passwd" 2>/dev/null || exit 2\n'
              'echo "$2:x:999:999::/:/usr/sbin/nologin"\n',
    "useradd": 'echo "useradd $*" >> "$FAKE_ROOT/users.log"; [ "${FAKE_USERADD_RC:-0}" = 0 ] || exit "$FAKE_USERADD_RC"\n'
               'for u; do :; done; echo "$u" >> "$FAKE_ROOT/passwd"\n',
    "adduser": 'echo "adduser $*" >> "$FAKE_ROOT/users.log"; [ "${FAKE_USERADD_RC:-0}" = 0 ] || exit "$FAKE_USERADD_RC"\n'
               'for u; do :; done; echo "$u" >> "$FAKE_ROOT/passwd"\n',
    # The window's table (net.sh open's) is the file FAKE_ROOT/mfopen.
    "nft": 'case "$*" in\n'
           '  "list table inet mfguard") [ -e "$FAKE_ROOT/table" ] || exit 1; echo "table inet mfguard {" ;;\n'
           '  "list table inet mfopen") [ -e "$FAKE_ROOT/mfopen" ] || exit 1; echo "table inet mfopen {" ;;\n'
           '  "list counter"*) exit 1 ;;\n'
           '  "-f "*) for u in $(grep -oE \'skuid "[^"]+"\' "$2" | cut -d\'"\' -f2 | sort -u); do\n'
           '      grep -qx -- "$u" "$FAKE_ROOT/passwd" 2>/dev/null || { echo "Error: User does not exist" >&2; exit 1; }\n'
           '    done; touch "$FAKE_ROOT/table" ;;\n'
           '  "delete table inet mfguard") rm -f "$FAKE_ROOT/table" ;;\n'
           '  "delete table inet mfopen") rm -f "$FAKE_ROOT/mfopen" ;;\n'
           'esac\n',
    "pkill": "exit 1\n",
    # Flushing the tracked connections fails with FAKE_CONNTRACK_RC.
    "conntrack": 'exit "${FAKE_CONNTRACK_RC:-0}"\n',
    # Enabling nftables (the guard kept across reboots) fails with FAKE_ENABLE_RC.
    "systemctl": '[ "$1" != enable ] || exit "${FAKE_ENABLE_RC:-0}"\nprintf "%s" "${FAKE_UNITS:-}"\n',
}

# The users as their owners make them: mfapp as setup.sh does (its useradd line, read
# from it), postgres as postgresql-common's postinst does (Ubuntu 26.04's 290ubuntu1, with
# the --quiet it passes under dpkg), so that its later adduser, skipped when getent passwd
# postgres succeeds, finds the one it would have made.
POSTGRES_ADDUSER = ("adduser --system --quiet --home /var/lib/postgresql --no-create-home "
                    "--shell /bin/bash --group --gecos PostgreSQL administrator postgres")


class NetState(NetCopy):
    """net.sh state: "closed" with the guard's table as close left it, "open" otherwise, a
    VM just made included. net.sh close makes the users its rule set names where they are missing, so it
    closes a VM just made, and one whose setup stopped between making postgres and mfapp."""
    STUBS = NET_STATE_STUBS

    def run_net(self, *args, **env):
        p = subprocess.run(["/bin/bash", self.script, *args], env={**self.env, **env}, stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=30)
        return p.returncode, p.stdout.strip(), p.stderr

    def state(self, **env):
        rc, out, err = self.run_net("state", **env)
        self.assertEqual(rc, 0, err)
        return out

    def add_user(self, name):
        with open(os.path.join(self.root, "passwd"), "a") as f:
            f.write(name + "\n")

    def made(self):
        try:
            with open(os.path.join(self.root, "users.log")) as f:
                return f.read().splitlines()
        except FileNotFoundError:
            return []

    def setup_useradd(self):
        with open(os.path.join(SLICE, "guest", "setup.sh")) as f:
            line = [l for l in f if "useradd " in l]
        self.assertEqual(len(line), 1)
        return "useradd " + line[0].split("useradd ", 1)[1].strip().replace("/data/", f"{self.root}/data/")

    # Closed only with the guard as close left it: a table close did not write (an existing
    # VM's, to which lima.yaml adds its ssh rule on every boot) reads open, so that run.sh
    # closes it again before anything else.
    def test_state_reads_closed_only_with_the_guard_as_close_left_it(self):
        self.assertEqual(self.state(), "open")   # a VM just made: no guard, no users
        self.put("table")
        self.assertEqual(self.state(), "open")   # a table but no hash
        self.load_guard("0" * 64)
        self.assertEqual(self.state(), "open")   # a table whose hash differs
        self.load_guard()
        self.assertEqual(self.state(), "closed")
        self.load_guard("0" * 64)
        self.assertEqual(self.run_net("close")[0], 0)
        self.assertEqual(self.state(), "closed")

    def test_close_on_a_vm_just_made_makes_both_users_as_their_owners_do_and_loads_the_guard(self):
        rc, _, err = self.run_net("close")
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.made(), [self.setup_useradd(), POSTGRES_ADDUSER])
        self.assertEqual(self.state(), "closed")

    def test_close_after_a_setup_stopped_between_postgres_and_mfapp_makes_mfapp_and_loads(self):
        self.add_user("postgres")
        rc, _, err = self.run_net("close")
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.made(), [self.setup_useradd()])
        self.assertEqual(self.state(), "closed")

    def test_close_with_both_users_there_makes_none(self):
        self.add_user("mfapp")
        self.add_user("postgres")
        self.assertEqual(self.run_net("close")[0], 0)
        self.assertEqual(self.made(), [])

    def test_close_that_cannot_make_a_user_fails_and_loads_nothing(self):
        rc, _, err = self.run_net("close", FAKE_USERADD_RC="9")
        self.assertEqual(rc, 1)
        self.assertIn("making the users the rule set names failed", err)
        self.assertEqual(self.state(), "open")

    # net.sh data mounts the disk only under the guard close loaded, whatever its caller
    # did first: with no table, a table but no hash, or a table close did not write, the
    # disk stays unmounted; after close it is mounted.
    def test_data_refuses_to_mount_unless_the_guard_is_loaded_as_close_left_it(self):
        self.kept("dumps/app.dump")
        for name, prepare in (("no table", lambda: None),
                              ("no hash", lambda: self.put("table")),
                              ("another table", lambda: self.load_guard("0" * 64))):
            with self.subTest(guard=name):
                prepare()
                rc, _, err = self.run_net("data", FAKE_BLKID="0")
                self.assertEqual(rc, 1)
                self.assertIn("refusing to mount the data disk: the guard is not loaded", err)
                self.assertEqual(self.mounts(), [])
        self.assertEqual(self.run_net("close")[0], 0)
        rc, _, err = self.run_net("data", FAKE_BLKID="0")
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.mounts(), [f"-o noatime /dev/vdb {self.root}/data"])
        self.assertTrue(os.path.exists(os.path.join(self.root, "data/dumps/app.dump")))

    # A VM just made has no /var/lib/mf before its setup: its first close makes the folder
    # and writes the guard's hash there, so the data disk can then be mounted.
    def test_the_first_close_makes_the_hashs_folder_and_fails_when_the_hash_cannot_be_written(self):
        shutil.rmtree(os.path.join(self.root, "var/lib/mf"))
        rc, _, err = self.run_net("close")
        self.assertEqual(rc, 0, err)
        with open(os.path.join(self.root, "var/lib/mf/guard.sha256")) as f:
            self.assertEqual(f.read().strip(), hashlib.sha256(b"table inet mfguard {\n").hexdigest())
        self.assertEqual(self.run_net("data")[0], 0)
        shutil.rmtree(os.path.join(self.root, "var/lib/mf"))
        self.put("var/lib/mf")   # a file where the folder goes: no hash can be written
        rc, _, err = self.run_net("close")
        self.assertEqual(rc, 1)
        self.assertIn("writing the guard's hash failed", err)

    # A close that loads the guard but cannot flush the connections the window opened, or
    # cannot keep the guard across reboots (systemctl enable nftables), fails and leaves
    # the state open, so that the next close (the cleanup's, the next run's) is made again
    # before anything mounts or scrubs. An earlier close's hash is the same rule set's, so
    # it must not survive the failed close: after a window (the guard removed) and with
    # the guard as close left it.
    def test_a_close_whose_flush_or_enable_fails_leaves_the_state_open(self):
        self.add_user("mfapp")
        self.add_user("postgres")
        table = os.path.join(self.root, "table")
        for step, env in (("flush", {"FAKE_CONNTRACK_RC": "1"}), ("enable", {"FAKE_ENABLE_RC": "1"})):
            for name, prepare in (("after a window", lambda: (self.load_guard(), os.unlink(table))),
                                  ("as close left it", self.load_guard)):
                with self.subTest(step=step, guard=name):
                    prepare()
                    rc, _, _ = self.run_net("close", **env)
                    self.assertEqual(rc, 1)
                    self.assertEqual(self.state(), "open")
                    self.assertEqual(self.run_net("close")[0], 0)
                    self.assertEqual(self.state(), "closed")

    # mf.py install runs only in a window: the guard removed and the window's table
    # loaded. A guard changed since its close (lima.yaml's boot rule), which state reads
    # open, is no window, and neither is a guard with no window's table beside it.
    def test_window_reads_open_only_with_the_guard_removed_and_the_windows_table_loaded(self):
        def window():
            rc, out, err = self.run_net("window")
            self.assertEqual(rc, 0, err)
            return out
        self.assertEqual(window(), "closed")   # neither table
        self.load_guard("0" * 64)
        self.assertEqual(self.state(), "open")
        self.assertEqual(window(), "closed")   # a changed guard
        self.put("mfopen")
        self.assertEqual(window(), "closed")   # the window's table beside a guard
        os.unlink(os.path.join(self.root, "table"))
        self.assertEqual(window(), "open")


def write_script_sh(root, name, body):
    path = os.path.join(root, name)
    with open(path, "w") as f:
        f.write("#!/bin/bash\n" + body)
    os.chmod(path, 0o755)
    return path


if __name__ == "__main__":
    unittest.main(verbosity=1)
