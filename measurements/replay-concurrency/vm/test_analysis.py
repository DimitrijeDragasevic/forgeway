"""Offline tests of vm/analysis.py: each check the bench applies is shown to
catch its bad case, beside a control that differs only in that case.

    python3 -I vm/test_analysis.py
"""

import base64
import itertools
import json
import os
import subprocess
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


ORDER_1 = ("extra_float_digits", "user", "database", "client_encoding", "datestyle")
ORDER_2 = ORDER_1[2:] + ORDER_1[:2]


def sample(m=1, state=("aa", 0, 0), g="c000"):
    return {"k": 0, "thread": 0, "tid": 100, "g": g, "m": m, "state": list(state) if state else None}


def obs(k, payload, m=1, state=("aa", 0, 0), pre_m=1, pre_state=("aa", 0, 0)):
    """An S sample joined to its P sample, as parse_startup_log returns it."""
    packet = (len(payload) // 2 + 4).to_bytes(4, "big").hex() + payload
    return {**sample(m, state), "k": k, "packet": packet, "pre": sample(pre_m, pre_state), "pre_count": 1}


def startup_run(name, mode="replay", arm="observed", rec="rec0", payloads=None, observed=True, **kw):
    payloads = payloads or [startup_payload(ORDER_1)] * 16
    run = {"job": "startup", "build": "go", "arm": arm, "mode": mode, "rec": rec, "name": name,
           "payloads": payloads, "obs": [obs(k, p) for k, p in enumerate(payloads)] if observed else None,
           "ctl": {"wall_real": 0, "random_real": 0, "random_dev_opens": 0, "wall_exhausted": 0,
                   "random_exhausted": 0, "at_random": 1},
           "env_keys": ["CTL_LOG", "GODEBUG", "GOGC", "HOME", "PATH"], "home_files": [],
           "go_env": dict(A.STARTUP_GO_ENV), "gc_cycles": 0,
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

    def test_bench_refuses_a_guest_or_database_zone_other_than_utc(self):
        utc = "/usr/share/zoneinfo/Etc/UTC"
        self.assertEqual(A.zone_problems(utc, "Etc/UTC"), [])
        self.assertEqual(A.zone_problems("../usr/share/zoneinfo/UTC", "UTC"), [])
        other = "/usr/share/zoneinfo/Europe/Paris"
        self.assertEqual(len(A.zone_problems(other, "UTC")), 1)
        self.assertEqual(len(A.zone_problems(utc, "Europe/Paris")), 1)
        self.assertEqual(len(A.zone_problems(other, "Europe/Paris")), 2)
        self.assertEqual(len(A.zone_problems("", "")), 2)  # no /etc/localtime link is not UTC either
        for reason in A.zone_problems(other, "Europe/Paris"):
            self.assertNotIn("Paris", reason)  # the reason, printed to the log, never names the zone

    def test_replay_against_a_changed_recording_fails(self):
        self.assertIsNone(A.check_recording_unchanged(startup_run("r")))
        self.assertIn("rec_sha_before", A.check_recording_unchanged(startup_run("r", rec_sha_before="other")))
        self.assertIn("rec_sha_after", A.check_recording_unchanged(startup_run("r", rec_sha_after="other")))
        self.assertIsNotNone(A.check_recording_unchanged(startup_run("r", rec_sha=None, rec_sha_before=None,
                                                                     rec_sha_after=None)))

    def test_control_replay_with_real_or_exhausted_values_fails(self):
        self.assertIsNone(A.check_control_replay(startup_run("r")))
        for k in ("wall_real", "random_real", "random_dev_opens", "wall_exhausted", "random_exhausted"):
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

    def test_unread_counts_what_the_replay_left_of_its_log(self):
        values = A.log_values("W -1 1 2\nR 3 0a0b0c\nA 00ff\nW 3 4 5\nR -1 0d\n")
        self.assertEqual(values, {"wall": 2, "random": 4})  # the AT_RANDOM line is not a random read
        self.assertEqual(A.unread(values, {"wall_replayed": 1, "random_replayed": 4}), {"wall": 1, "random": 0})


class Startup(unittest.TestCase):
    def test_parse_joins_each_write_to_its_goroutines_pgpass_sample(self):
        text = ("W -1 1 2\n"
                "P 0 3 105 c1 2 0aff 7 12\n"
                "P 1 4 106 c2 5 0bff 1 1\n"
                "S 0 4 106 c2 6 0cff 2 2 00000008\n"   # c2 moved from M 5 to M 6 during its dial
                "S 1 3 105 c1 2 0aff 8 12 00000009\n"
                "S 2 3 105 c1 -1 - - - 0000000a\n")    # c1's next write, with no P since its last one
        got = A.parse_startup_log(text)
        self.assertEqual([o["k"] for o in got], [0, 1, 2])
        self.assertEqual((got[0]["g"], got[0]["m"], got[0]["pre"]["m"], got[0]["pre"]["state"]),
                         ("c2", 6, 5, ["0bff", 1, 1]))
        self.assertEqual((got[1]["packet"], got[1]["pre"]["k"], got[1]["state"]), ("00000009", 0, ["0aff", 8, 12]))
        self.assertEqual((got[2]["pre"], got[2]["pre_count"], got[2]["m"], got[2]["state"]), (None, 0, -1, None))
        two = A.parse_startup_log("P 0 0 1 c1 1 aa 0 0\nP 1 0 1 c1 1 aa 1 0\nS 0 0 1 c1 1 aa 2 0 00\n")
        self.assertEqual((two[0]["pre"], two[0]["pre_count"]), (None, 2))
        for bad in ("S 0 3 105 c1 2 0aff 7 00000008\n", "P 0 3 105 c1 2 0aff 7\n"):
            with self.assertRaises(ValueError):
                A.parse_startup_log(bad)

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

    def test_gc_cycles_counts_gctrace_lines_only(self):
        text = ("service listening\ngc 1 @0.012s 2%: 0.01+0.2+0.01 ms clock, 4->4->1 MB\n"
                "gc 2 @0.030s 3%: 0.02+0.3+0.01 ms clock\ngc failed to parse\n")
        self.assertEqual(A.gc_cycles(text), 2)
        self.assertEqual(A.gc_cycles("service listening\n"), 0)

    def test_startup_with_gc_on_or_a_gc_cycle_fails(self):
        self.assertIsNone(A.check_startup_gc(startup_run("r")))
        for go_env in ({}, {"GOGC": "100", "GODEBUG": "gctrace=1"}, {"GOGC": "off"},
                       {**A.STARTUP_GO_ENV, "GOMEMLIMIT": "1MiB"}):
            self.assertIn("Go runtime settings", A.check_startup_gc(startup_run("r", go_env=go_env)), go_env)
        self.assertIn("1 GC cycles", A.check_startup_gc(startup_run("r", gc_cycles=1)))
        self.assertIn("None GC cycles", A.check_startup_gc(startup_run("r", gc_cycles=None)))

    def test_startup_options_beyond_the_dsns_fail(self):
        self.assertIsNone(A.check_startup_options(startup_run("r")))
        self.assertIn("PG variables", A.check_startup_options(startup_run("r", env_keys=["HOME", "PGAPPNAME"])))
        self.assertIn(".pgpass", A.check_startup_options(startup_run("r", home_files=[".pgpass"])))
        self.assertIn("not recorded", A.check_startup_options(startup_run("r", env_keys=None)))
        for order in (ORDER_1 + ("application_name",), ORDER_1[:4], ORDER_1[:4] + ("user",)):
            run = startup_run("r")
            run["payloads"] = list(run["payloads"])
            run["payloads"][6] = startup_payload(order)
            self.assertIn("message 6 carries", A.check_startup_options(run), order)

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
        self.assertIn("startup write 5 has no readable", A.check_observer_aligned(unread))
        pre_unread = startup_run("r")
        pre_unread["obs"][5] = obs(5, pre_unread["payloads"][5], pre_m=-1, pre_state=None)
        self.assertIn(".pgpass sample 5 has no readable", A.check_observer_aligned(pre_unread))
        for n in (0, 2):
            unjoined = startup_run("r")
            unjoined["obs"][8].update(pre=None, pre_count=n)
            self.assertIn(f"{n} .pgpass samples", A.check_observer_aligned(unjoined))

    def test_locked_arm_on_two_ms_at_either_point_fails(self):
        run = startup_run("rep", arm="locked")
        self.assertIsNone(A.check_held_fixed(run))
        run["obs"][7]["m"] = 9
        self.assertIn("2 Ms [1, 9]", A.check_held_fixed(run))
        run = startup_run("rep", arm="locked")
        run["obs"][7]["pre"]["m"] = 9
        self.assertIn("2 Ms [1, 9]", A.check_held_fixed(run))

    def _pair(self, k=4, observed=True, **rep_obs):
        rec = startup_run("rec", mode="record", observed=observed)
        rep = startup_run("rep", observed=observed)
        rep["payloads"] = list(rep["payloads"])
        rep["payloads"][k] = startup_payload(ORDER_2)
        if observed:
            rep["obs"][k] = obs(k, rep["payloads"][k], **rep_obs)
        return rec, rep

    def test_attribution_per_source_at_either_point(self):
        rec = startup_run("rec", mode="record")
        same = A.attribute_replay(rec, startup_run("rep"))
        self.assertEqual((same["differing"], same["labels"]), ([], ["identical"]))
        for rep_obs, want in [
            ({"m": 2}, "thread"),                    # the startup draw on another M
            ({"pre_m": 2}, "thread"),                # the copy draw on another M, the dial back on the same one
            ({"m": 2, "state": ("bb", 0, 0)}, "thread"),
            ({"state": ("bb", 0, 0)}, "draws"),      # the same Ms, the startup draw elsewhere in the stream
            ({"pre_state": ("bb", 0, 0)}, "draws"),  # the same Ms, the copy draw elsewhere in the stream
            ({}, "unattributed"),                    # every sample the same, the order not: the model failed
        ]:
            self.assertEqual(A.attribute_replay(*self._pair(**rep_obs))["labels"], [want], rep_obs)
        rec, rep = self._pair(m=2)
        rep["obs"][4].update(pre=None, pre_count=0)
        self.assertEqual(A.attribute_replay(rec, rep)["labels"], ["unattributed"])
        self.assertEqual(A.attribute_replay(*self._pair(observed=False))["labels"], ["unobserved"])

    def test_every_differing_replay_gets_exactly_one_label(self):
        """Over every combination of same/differs for the M and the state at
        both points, in one or two differing connections, each differing
        replay is labelled once and the tally accepts it."""
        combos = list(itertools.product((False, True), repeat=4))

        def rep_obs(c):
            pm, ps, sm, ss = c
            return {"pre_m": 2 if pm else 1, "pre_state": ("bb", 0, 0) if ps else ("aa", 0, 0),
                    "m": 2 if sm else 1, "state": ("bb", 0, 0) if ss else ("aa", 0, 0)}
        attributions = []
        for c1, c2 in itertools.product(combos, repeat=2):
            rec, rep = self._pair(k=4, **rep_obs(c1))
            rep["payloads"][9] = startup_payload(ORDER_2)
            rep["obs"][9] = obs(9, rep["payloads"][9], **rep_obs(c2))
            at = A.attribute_replay(rec, rep)
            self.assertEqual(len(at["labels"]), 1)
            self.assertIn(at["labels"][0], A.SOURCE_LABELS)
            attributions.append((f"{c1}{c2}", at))
        tally, failures = A.tally_attribution(attributions)
        self.assertEqual(failures, [])
        self.assertEqual(sum(tally.values()), len(combos) ** 2)
        self.assertEqual(tally["unattributed"], 2 * len(combos) - 1)  # either connection with every sample the same

    def test_two_sources_are_mixed_not_two_labels(self):
        rec, rep = self._pair(k=4, m=2)
        rep["payloads"][9] = startup_payload(ORDER_2)
        rep["obs"][9] = obs(9, rep["payloads"][9], pre_state=("bb", 0, 0))
        at = A.attribute_replay(rec, rep)
        self.assertEqual((at["differing"], at["labels"]), ([4, 9], ["mixed"]))
        self.assertIn("order-differs P:m-same P:state-same S:m-differs S:state-same", at["contingency"])
        self.assertIn("order-differs P:m-same P:state-differs S:m-same S:state-same", at["contingency"])
        self.assertEqual(at["contingency"].count("order-same P:m-same P:state-same S:m-same S:state-same"), 14)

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


class Schedule(unittest.TestCase):
    def test_startup_arms_interleave_in_every_round_with_the_first_arm_rotating(self):
        arms = ["plain", "observed", "locked"]
        nrec, nrep = 4, 3
        sched = A.startup_schedule(arms, nrec, nrep)
        names = [s[3] for s in sched]
        self.assertEqual(len(names), len(set(names)))
        for arm in arms:
            self.assertEqual(sum(1 for s in sched if s[:2] == (arm, "record")), nrec)
            self.assertEqual(sum(1 for s in sched if s[:2] == (arm, "replay")), nrec * nrep)
        # Round i's arm order: the first arm moves on by one every round.
        orders = [["plain", "observed", "locked"], ["observed", "locked", "plain"],
                  ["locked", "plain", "observed"], ["plain", "observed", "locked"]]
        size = len(arms) * (1 + nrep)
        self.assertEqual(len(sched), nrec * size)
        for i in range(nrec):
            block = sched[i * size:(i + 1) * size]
            # Round i: recording i of every arm, then its replays, the arms taking turns.
            self.assertEqual([(s[0], s[2]) for s in block], [(a, f"startup-{a}-rec{i}") for a in orders[i]]
                             * (1 + nrep))
            self.assertEqual([s[1] for s in block], ["record"] * len(arms) + ["replay"] * (len(arms) * nrep))
            self.assertEqual([s[3] for s in block[:len(arms)]], [s[2] for s in block[:len(arms)]])


class Wilson(unittest.TestCase):
    def test_wilson_95_interval_on_known_cases(self):
        lo, hi = A.wilson(5, 10)
        self.assertAlmostEqual(lo, 0.2366, places=4)
        self.assertAlmostEqual(hi, 0.7634, places=4)
        lo, hi = A.wilson(0, 40)  # upper bound z^2 / (n + z^2)
        self.assertEqual(lo, 0.0)
        self.assertAlmostEqual(hi, 1.96 ** 2 / (40 + 1.96 ** 2), places=4)
        lo, hi = A.wilson(40, 40)
        self.assertAlmostEqual(lo, 1 - 1.96 ** 2 / (40 + 1.96 ** 2), places=4)
        self.assertEqual(hi, 1.0)
        self.assertIsNone(A.wilson(0, 0))


class GuestGuard(unittest.TestCase):
    """The guest's own upgrades restarted PostgreSQL under the final of 2026-11-27 (rejected/20261127-133915-*)."""

    UNITS = ["apt-daily.timer", "apt-daily-upgrade.timer", "unattended-upgrades.service"]

    def test_provision_accepts_only_every_upgrade_unit_reported_masked(self):
        self.assertEqual(A.unmasked_units(self.UNITS, "masked\nmasked\nmasked\n"), [])
        self.assertEqual(A.unmasked_units(self.UNITS, "masked\nenabled\nmasked\n"),
                         ["apt-daily-upgrade.timer (enabled)"])
        # masked-runtime goes at the next boot; a missing line is not a masked unit.
        self.assertEqual(A.unmasked_units(self.UNITS, "masked-runtime\nmasked\n"),
                         ["apt-daily.timer (masked-runtime)", "unattended-upgrades.service (no state)"])
        self.assertEqual(A.unmasked_units(self.UNITS, ""), [f"{u} (no state)" for u in self.UNITS])

    def test_an_unattended_upgrade_that_installed_less_than_it_planned_is_reported_partial(self):
        uu_log = "\n".join([
            "2026-11-20 06:10:01,100 INFO Starting unattended upgrades script",
            "2026-11-20 06:10:09,200 INFO Packages that will be upgraded: tzdata",
            "2026-11-26 06:10:01,100 INFO Starting unattended upgrades script",
            "2026-11-26 06:10:02,100 INFO No packages found that can be upgraded unattended and no pending auto-removals",
            "2026-11-27 12:45:17,429 INFO Starting unattended upgrades script",
            "2026-11-27 12:45:38,396 INFO Packages that will be upgraded: apt krb5-locales libk5crypto3 perl",
            "2026-11-27 12:45:38,396 INFO Writing dpkg log to /var/log/unattended-upgrades/unattended-upgrades-dpkg.log",
            "",
        ])
        history = "\n".join([
            "", "Start-Date: 2026-11-20  06:10:20", "Commandline: /usr/bin/unattended-upgrade",
            "Upgrade: tzdata:all (2026a-1, 2026b-1)", "End-Date: 2026-11-20  06:10:21",
            # An upgrade the user asked for is not the unattended one's.
            "", "Start-Date: 2026-11-27  12:30:00", "Commandline: apt-get install -y perl",
            "Requested-By: someone (1000)", "Upgrade: perl:arm64 (5.40.1-7ubuntu0.3, 5.40.1-7ubuntu0.4)",
            "End-Date: 2026-11-27  12:30:01",
            "", "Start-Date: 2026-11-27  12:46:00", "Commandline: /usr/bin/unattended-upgrade",
            "Upgrade: krb5-locales:arm64 (1.22.1-2ubuntu4.1, 1.22.1-2ubuntu4.3), "
            "libk5crypto3:arm64 (1.22.1-2ubuntu4.1, 1.22.1-2ubuntu4.3)",
            "End-Date: 2026-11-27  12:46:00", "",
        ])
        self.assertEqual(A.unattended_upgrades(uu_log, history),
                         [("2026-11-20 06:10:01", 1, 1), ("2026-11-27 12:45:17", 4, 2)])
        self.assertEqual(A.unattended_upgrades("", ""), [])
        # An entry cut off before its End-Date (the VM stopped mid-upgrade) installed nothing it can vouch for.
        cut = history.replace("End-Date: 2026-11-27  12:46:00", "")
        self.assertEqual(A.unattended_upgrades(uu_log, cut), [("2026-11-20 06:10:01", 1, 1), ("2026-11-27 12:45:17", 4, 0)])

    def test_an_apt_or_dpkg_process_at_the_start_is_a_reason_not_to_start(self):
        # pgrep exits 1 when nothing matched, 0 when something did
        self.assertEqual(A.package_jobs(1, ""), [])
        self.assertEqual(A.package_jobs(1, "\n"), [])
        reasons = A.package_jobs(0, "812 unattended-upgr\n901 dpkg\n")
        self.assertEqual(len(reasons), 1)
        self.assertIn("unattended-upgr, dpkg", reasons[0])

    def test_a_pgrep_that_failed_or_disagrees_with_its_output_is_a_reason_not_to_start(self):
        # 2: a bad pattern, 3: a fatal error; either prints nothing, which alone would read as no package job
        for rc, out, err in [(2, "", "pgrep: invalid regex"), (3, "", ""), (0, "", ""), (1, "812 dpkg\n", ""),
                             (-9, "", "")]:
            with self.subTest(rc=rc, out=out):
                reasons = A.package_jobs(rc, out, err)
                self.assertEqual(len(reasons), 1, reasons)
                self.assertIn(f"pgrep exited {rc}", reasons[0])
        self.assertIn("invalid regex", A.package_jobs(2, "", "pgrep: invalid regex\n")[0])

    def test_each_change_of_the_guest_under_the_bench_has_its_own_reason(self):
        start = {"boot_id": "b1", "postmaster_start": "t1", "dpkg_status_sha": "s1"}
        self.assertEqual(A.guest_changes(start, dict(start)), [])
        for field, want in [("boot_id", "rebooted"), ("postmaster_start", "PostgreSQL restarted"),
                            ("dpkg_status_sha", "packages changed")]:
            end = dict(start, **{field: "other"})
            reasons = A.guest_changes(start, end)
            self.assertEqual(len(reasons), 1, (field, reasons))
            self.assertIn(want, reasons[0])
        # PostgreSQL not answering at the end counts as a restart.
        self.assertIn("PostgreSQL restarted", A.guest_changes(start, dict(start, postmaster_start=None))[0])
        # The final of 2026-11-27: restarted PostgreSQL and changed packages, same boot.
        self.assertEqual(len(A.guest_changes(start, dict(start, postmaster_start="t2", dpkg_status_sha="s2"))), 2)


class Load(unittest.TestCase):
    def test_max_in_flight_counts_touching_requests_once(self):
        self.assertEqual(A.max_in_flight([(0, 10), (10, 20), (20, 30)]), 1)
        self.assertEqual(A.max_in_flight([(0, 10), (5, 20), (9, 11), (12, 13)]), 3)

    def test_in_flight_other_than_claimed_at_either_end_fails(self):
        ok = {"name": "r", "clients": 16, "in_flight": 16, "service_in_flight": 16}
        self.assertIsNone(A.check_in_flight(ok))
        self.assertIn("15 requests in flight at the load tool, 16 claimed", A.check_in_flight({**ok, "in_flight": 15}))
        self.assertIsNotNone(A.check_in_flight({**ok, "in_flight": 17}))
        # the clients overlapped, but the service handled one request at a time
        self.assertIn("1 requests in flight at the service", A.check_in_flight({**ok, "service_in_flight": 1}))
        self.assertIn("None requests in flight at the service", A.check_in_flight({**ok, "service_in_flight": None}))

    def test_keyed_arm_must_read_under_every_clients_key(self):
        def run(seen, key="client"):
            return {"name": "r", "key": key, "clients": 16, "ctl": {"keys_seen": seen}}
        self.assertIsNone(A.check_keyed(run(0xffff)))
        self.assertIn("missing [11]", A.check_keyed(run(0xffff & ~(1 << 11))))  # 15 of 16
        self.assertIn("missing []", A.check_keyed(run(0x1ffff)))  # a key past the clients
        self.assertIsNotNone(A.check_keyed({"name": "r", "key": "client", "clients": 16, "ctl": None}))
        self.assertIsNone(A.check_keyed(run(0, key="global")))

    def test_answered_counts(self):
        kinds = {0: "create", 1: "create", 2: "stats", 3: "create"}
        resps = {0: resp({}), 1: resp({}, 502), 2: resp({}, 599), 3: resp({}, 599)}
        self.assertEqual(A.answered(kinds, resps), {"responses": 4, "transport_errors": 2, "created": 1})

    def test_replay_with_unanswered_requests_fails(self):
        ok = {"name": "r", "load": {"requests": 4}, "responses": 4, "transport_errors": 0, "rows": 2, "created": 2}
        self.assertIsNone(A.check_load_answered(ok))
        self.assertIn("3 responses to 4", A.check_load_answered({**ok, "responses": 3}))
        self.assertIn("2 transport errors", A.check_load_answered({**ok, "transport_errors": 2}))
        self.assertIn("1 rows after the replay, 2 creates", A.check_load_answered({**ok, "rows": 1}))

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
                     "in_flight": 16, "service_in_flight": 16, "load": {"errors": 0, "requests": 2},
                     "responses": 2, "transport_errors": 0, "created": 2, "rows": 2, "expected_rows": 2,
                     "ctl": {"wall_real": 0, "random_real": 0, "random_dev_opens": 0, "wall_exhausted": 0,
                             "random_exhausted": 0, "keyed_reads": 5, "keys_seen": 0xffff},
                     "real_downstream_listening": False, "rec": "lrec", "rec_sha": "h", "rec_sha_after": "h"}
        diff_rep = startup_run("srep1", unread={"wall": 3, "random": 0})
        diff_rep["payloads"] = list(diff_rep["payloads"])
        diff_rep["payloads"][2] = startup_payload(ORDER_2)
        diff_rep["obs"][2] = obs(2, diff_rep["payloads"][2], m=4)
        return [
            startup_run("srec", mode="record"), startup_run("srep0", unread={"wall": 1, "random": 0}), diff_rep,
            {**load_base, "mode": "record", "name": "lrec", "rec_sha_before": None},
            {**load_base, "mode": "replay", "name": "lrep", "rec_sha_before": "h", "unread": {"wall": 0, "random": 0},
             "comparison": A.compare_replay(kinds, rec_resps, rec_resps, rows, rows)},
        ]

    def test_clean_runs_pass_and_are_tallied(self):
        summary, failures = A.evaluate(self.runs())
        self.assertEqual(failures, [])
        s = summary["startup"]["observed"]
        self.assertEqual((s["replays"], s["differing_replays"], s["labels"]["identical"], s["labels"]["thread"]),
                         (2, 1, 1, 1))
        self.assertEqual((s["parameter_orders"], s["unread_wall"]), (2, [1, 3, 3]))
        self.assertEqual((summary["load"]["keyed-c16"]["identical"], summary["load"]["keyed-c16"]["service_in_flight"]),
                         (1, [16, 16, 16]))

    def test_the_rate_counts_recordings_with_a_differing_replay_not_replays(self):
        def differing(name, rec):
            run = startup_run(name, rec=rec)
            run["payloads"] = list(run["payloads"])
            run["payloads"][2] = startup_payload(ORDER_2)
            run["obs"][2] = obs(2, run["payloads"][2], m=4)
            return run
        runs = [startup_run(f"rec{i}", mode="record", rec=f"rec{i}") for i in range(3)]
        runs += [differing("rep0", "rec0"), differing("rep1", "rec0"), differing("rep2", "rec0"),
                 startup_run("rep3", rec="rec1"), startup_run("rep4", rec="rec1"),
                 differing("rep5", "rec2"), startup_run("rep6", rec="rec2")]
        summary, failures = A.evaluate(runs)
        self.assertEqual(failures, [])
        s = summary["startup"]["observed"]
        self.assertEqual((s["replays"], s["differing_replays"]), (7, 4))
        self.assertEqual((s["recordings"], s["recordings_differing"], s["recordings_differing_wilson95"]),
                         (3, 2, A.wilson(2, 3)))

    def test_a_recording_with_no_replay_fails_and_stays_in_the_rate(self):
        runs = [startup_run(f"rec{i}", mode="record", rec=f"rec{i}") for i in range(3)]
        runs += [startup_run("rep0", rec="rec0"), startup_run("rep1", rec="rec2")]
        summary, failures = A.evaluate(runs)
        self.assertEqual(failures, ["startup observed: recording rec1 has no replay"])
        s = summary["startup"]["observed"]
        self.assertEqual((s["recordings"], s["per_recording"]["rec1"]), (3, {"replays": 0, "differing": 0}))
        # control: every recording replayed
        self.assertEqual(A.evaluate(runs + [startup_run("rep2", rec="rec1")])[1], [])

    def test_summary_regenerates_from_the_compressed_runs_file(self):
        runs = self.runs()
        with tempfile.TemporaryDirectory() as d:
            gz = []
            for k in ("a", "b"):
                path = os.path.join(d, k, "runs.jsonl")
                os.mkdir(os.path.dirname(path))
                with open(path, "w") as f:
                    f.writelines(json.dumps(r) + "\n" for r in runs)
                os.utime(path, (1000000000 if k == "a" else 1700000000,) * 2)
                subprocess.run(A.GZIP_RUNS + [path], check=True)
                with open(path + ".gz", "rb") as f:
                    gz.append(f.read())
            # The same lines, written at other times: the same bytes.
            self.assertEqual(gz[0], gz[1])
            read = A.read_runs(os.path.join(d, "a", "runs.jsonl.gz"))
        self.assertEqual(read, runs)
        self.assertEqual(A.evaluate(read), A.evaluate(runs))

    def test_each_bad_case_reaches_the_failures(self):
        ctl = self.runs()[4]["ctl"]
        cases = [
            (2, "rec_sha_after", "other", "rec_sha_after"),
            (2, "env_keys", ["PGHOST"], "PG variables"),
            (0, "home_files", [".pgpass"], ".pgpass"),
            (1, "gc_cycles", 1, "1 GC cycles"),
            (1, "ctl", {**startup_run("x")["ctl"], "wall_exhausted": 2}, "wall_exhausted"),
            (4, "in_flight", 9, "9 requests in flight"),
            (3, "in_flight", 9, "9 requests in flight"),
            (4, "service_in_flight", 1, "1 requests in flight at the service"),
            (3, "ctl", {**ctl, "keys_seen": 0x7fff}, "missing [15]"),
            (4, "ctl", {**ctl, "random_exhausted": 8}, "random_exhausted"),
            (4, "transport_errors", 16, "16 transport errors"),
            (4, "rows", 1, "1 rows after the replay"),
            (4, "real_downstream_listening", True, "real downstream"),
            (3, "rows", 1, "1 rows after the recording"),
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


def import_bench():
    """vm/bench.py as a module, with a stand-in psycopg2 (installed only in the VM): its parameters and main()'s
    wiring are tested, never a run."""
    sys.modules.setdefault("psycopg2", type(sys)("psycopg2"))
    sys.modules["psycopg2"].Error = Exception
    import bench
    return bench


class BenchStart(unittest.TestCase):
    """bench.main()'s guard, with every call that reaches the guest replaced: the bench does not start beside a
    package job or when pgrep could not tell, and fails when the guest changed under it, whether its runs ended or
    raised."""

    def setUp(self):
        from unittest import mock
        self.B = B = import_bench()
        self.out = tempfile.TemporaryDirectory()
        self.addCleanup(self.out.cleanup)
        self.pgrep = (1, "", "")
        self.states = []
        self.started = []
        self.run_raises = None
        test = self

        def run(cmd, **kw):
            if cmd[0] == "pgrep":
                rc, out, err = test.pgrep
                return subprocess.CompletedProcess(cmd, rc, out, err)
            if cmd[0] == "gzip":
                return subprocess.CompletedProcess(cmd, 0, "", "")
            raise AssertionError(f"unexpected command {cmd}")

        class FakeBench:
            def __init__(self, out, quick):
                test.started.append(out)
                self.p, self.runs = {}, []
                self.runs_fh = open(os.path.join(out, "runs.jsonl"), "w")
                test.addCleanup(self.runs_fh.close)

            def run(self):
                if test.run_raises:
                    raise test.run_raises

        real = os.path.realpath
        for target, value in [
            ("subprocess.run", run), ("fresh", lambda p: p), ("versions", lambda out: None), ("Bench", FakeBench),
            ("guest_state", lambda: test.states.pop(0)), ("db_query", lambda sql: [("UTC",)]),
            ("Pricing.ensure", lambda running: None), ("log", lambda *a: None),
            ("os.path.realpath", lambda p: "/usr/share/zoneinfo/Etc/UTC" if p == "/etc/localtime" else real(p))]:
            p = mock.patch(f"bench.{target}" if not target.startswith(("subprocess", "os")) else target, value)
            p.start()
            self.addCleanup(p.stop)
        p = mock.patch.object(sys, "argv", ["bench.py", "--out", self.out.name])
        p.start()
        self.addCleanup(p.stop)

    def state(self, **kw):
        return dict({"boot_id": "b", "postmaster_start": "t", "dpkg_status_sha": "s"}, **kw)

    def test_control_a_quiet_guest_runs_and_writes_the_summary_last(self):
        self.states = [self.state(), self.state()]
        self.B.main()
        self.assertEqual(len(self.started), 1)
        self.assertTrue(os.path.exists(os.path.join(self.out.name, "summary.json")))

    def test_a_package_job_or_a_failed_pgrep_stops_the_bench_before_it_starts(self):
        for pgrep, want in [((0, "812 unattended-upgr\n", ""), "unattended-upgr"),
                            ((2, "", "pgrep: bad pattern"), "pgrep exited 2"), ((0, "", ""), "pgrep exited 0")]:
            with self.subTest(pgrep=pgrep):
                self.pgrep, self.started = pgrep, []
                with self.assertRaisesRegex(RuntimeError, want):
                    self.B.main()
                self.assertEqual(self.started, [])

    def test_a_guest_that_changed_under_the_bench_fails_it_whether_its_runs_ended_or_raised(self):
        for raises in (None, OSError("connection refused")):
            with self.subTest(raises=raises):
                self.states, self.run_raises = [self.state(), self.state(postmaster_start="t2")], raises
                with self.assertRaisesRegex(RuntimeError, "PostgreSQL restarted"):
                    self.B.main()
                self.assertFalse(os.path.exists(os.path.join(self.out.name, "summary.json")))


class BenchParameters(unittest.TestCase):
    def test_a_quick_load_run_is_as_long_as_a_full_one_and_the_in_flight_check_stays_exact(self):
        # 100 requests gave the service too few spells with all 16 requests in their handlers (README, In flight):
        # 2 of 4 quick runs failed the check. A quick run differs from a full one only in how many runs it makes.
        B = import_bench()
        self.assertEqual(B.QUICK["load_n"], B.FULL["load_n"])
        self.assertLess(B.QUICK["load_recs"] * B.QUICK["load_replays"], B.FULL["load_recs"] * B.FULL["load_replays"])
        run = {"name": "r", "clients": 16, "in_flight": 16, "service_in_flight": 16}
        self.assertIsNone(A.check_in_flight(run))
        for k in ("in_flight", "service_in_flight"):
            for n in (15, 17):
                self.assertIsNotNone(A.check_in_flight(dict(run, **{k: n})), (k, n))


if __name__ == "__main__":
    unittest.main(verbosity=1)
