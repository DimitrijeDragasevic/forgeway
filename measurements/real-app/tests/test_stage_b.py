"""Offline tests of guest/stage_b.py, stage B's copies of the running application.

  python3 -I tests/test_stage_b.py

What is proved without a VM: each acceptance rule of stage B's checks, how a copy's
database is asked of slice 1's code (its own Bench.fork, read from the pinned commit
run.sh records, with a stand-in for the database driver), the forwarder that joins a
copy's namespace to the source's server, the faults that leave a copy or a copy's
microVM running or a copy's route open, how a copy's server is dumped and restored by
CRIU or snapshotted and restored by Firecracker and what is recorded of its
connections and drives, and that every string stage B writes is in the vocabulary.
"""
import ast
import base64
import calendar
import collections
import contextlib
import errno
import functools
import hashlib
import hmac
import http.client
import inspect
import io
import itertools
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import types
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
SLICE = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(SLICE, "guest"))
sys.path.insert(0, HERE)
import mf  # noqa: E402
import nouring  # noqa: E402
import procstate  # noqa: E402
import stage_b as B  # noqa: E402
import test_stage  # noqa: E402
from test_stage import calls, check_records, code_lines, code_objects, text_of, vocab_files  # noqa: E402

LOGIN = ["public.visits"]


def run_sh_value(name):
    with open(os.path.join(SLICE, "run.sh")) as f:
        m = re.search(rf"^{name}=([0-9a-f]+)$", f.read(), re.M)
    return m.group(1)


# ---------------------------------------------------------------- the guard's links

# The links the guard may accept besides loopback: Docker's default and user bridges.
INTERNAL_LINKS = {"docker0", "br-*"}


def guard_faults(text):
    """What in the rule set net.sh close writes could open a route out of the VM: a forward
    chain missing or not dropping by default, a forward accept that does not name both
    links from the internal list, and an input or output accept naming any other link. A
    negated name, eth0 or a wildcard catching every link is never on the list."""
    def chain(name):
        m = re.search(rf"chain {name} {{\n(.*?)\n  }}", text, re.S)
        return m.group(1).splitlines() if m else None

    def names(line, key):
        return re.findall(rf'\b{key}\s+(!=\s*)?"([^"]*)"', line)

    def listed(found):
        return all(not neg and name in INTERNAL_LINKS for neg, name in found)

    faults = []
    fwd = chain("forward")
    if fwd is None:
        return ["forward chain missing"]
    if not any(re.search(r"hook forward priority \S+; policy drop;", ln) for ln in fwd):
        faults.append("forward policy not drop")
    for ln in fwd:
        if re.search(r"\baccept\b", ln):
            i, o = names(ln, "iifname"), names(ln, "oifname")
            if len(i) != 1 or len(o) != 1 or not listed(i + o) or re.search(r'\b(iif|oif)\s', ln):
                faults.append("forward accept outside the internal links")
    for cname, key, lo in (("output", "oifname", 'oif "lo" accept'), ("input", "iifname", 'iif "lo" accept')):
        for ln in chain(cname) or []:
            if re.search(r"\baccept\b", ln) and ln.strip() != lo:
                found = names(ln, key) + names(ln, "iifname" if key == "oifname" else "oifname")
                if found and not listed(found) or re.search(r'\b(iif|oif)\s+(!=\s*)?"(?!lo")', ln):
                    faults.append(f"{cname} accept naming a link outside the list")
    return faults


class GuardLinks(unittest.TestCase):
    """The rule set's forward chain drops by default and accepts only between Docker's
    bridges; input and output accept no link but loopback and those bridges."""

    @classmethod
    def setUpClass(cls):
        cls.rules = subprocess.run(["bash", os.path.join(SLICE, "guest", "net.sh"), "rules"],
                                   capture_output=True, text=True, check=True).stdout

    def test_the_rule_set_close_writes_has_no_route_through_a_link(self):
        self.assertEqual(guard_faults(self.rules), [])
        self.assertIn('iifname "br-*" oifname "br-*" accept', self.rules)
        self.assertIn('oifname "docker0" accept', self.rules)

    def test_every_way_of_opening_a_link_is_caught(self):
        fwd_end = '    counter name forward_out'
        cases = {
            "forward chain missing": re.sub(r"  chain forward \{.*?\n  \}\n", "", self.rules, flags=re.S),
            "forward policy accept": self.rules.replace("hook forward priority 0; policy drop;",
                                                        "hook forward priority 0; policy accept;"),
            "forward accepts every link": self.rules.replace('iifname "br-*" oifname "br-*"', 'iifname "*" oifname "*"'),
            "forward accepts out through eth0": self.rules.replace(fwd_end, '    iifname "br-*" oifname "eth0" accept\n' + fwd_end),
            "forward accepts all but eth0": self.rules.replace(fwd_end, '    iifname "br-*" oifname != "eth0" accept\n' + fwd_end),
            "forward accepts by state": self.rules.replace(fwd_end, '    ct state established accept\n' + fwd_end),
            "forward accepts one end named": self.rules.replace(fwd_end, '    iifname "br-*" accept\n' + fwd_end),
            "output accepts every link": self.rules.replace('oifname "docker0" accept', 'oifname "*" accept'),
            "output accepts eth0": self.rules.replace('oifname "docker0" accept', 'oif "eth0" accept'),
            "input accepts a wildcard": self.rules.replace('iifname "docker0" accept', 'iifname "e*" accept'),
        }
        for label, text in cases.items():
            with self.subTest(label):
                self.assertNotEqual(text, self.rules)
                self.assertNotEqual(guard_faults(text), [])


# ---------------------------------------------------------------- the rules

class MethodOutcome(unittest.TestCase):
    def test_a_copy_made_passes(self):
        self.assertTrue(B.outcome_ok("dump", True, None))

    def test_a_refusal_that_is_a_result_for_the_method_passes(self):
        self.assertTrue(B.outcome_ok("wal_log", False, "55006"))
        self.assertTrue(B.outcome_ok("file_clone", False, "42704"))

    def test_a_refusal_that_is_not_a_result_for_the_method_fails(self):
        self.assertFalse(B.outcome_ok("dump", False, "55006"))
        self.assertFalse(B.outcome_ok("wal_log", False, "42704"))
        self.assertFalse(B.outcome_ok("snap", False, "55006"))

    def test_a_failure_without_a_database_error_fails(self):
        self.assertFalse(B.outcome_ok("file_copy", False, None))


class PublicText(unittest.TestCase):
    """What the summary says of a method that did not make a copy holds no name."""

    def test_reasons(self):
        self.assertEqual(B.public_reason("55006"), "the source database is in use by other sessions")
        self.assertEqual(B.public_reason(None), "the method failed without a database error")
        self.assertEqual(B.public_reason("08006"), "SQLSTATE 08006")
        self.assertEqual(B.public_reason("unknown"), "an unknown SQLSTATE")

    def test_a_template_statement_loses_its_names_and_owner(self):
        self.assertEqual(B.public_statement('CREATE DATABASE "copy2" TEMPLATE "app" STRATEGY FILE_COPY OWNER app'),
                         "CREATE DATABASE <copy> TEMPLATE <source> STRATEGY FILE_COPY")

    def test_the_setting_statement_is_kept(self):
        self.assertEqual(B.public_statement("SET file_copy_method = clone"), "SET file_copy_method = clone")

    def test_a_statement_with_any_other_word_is_withheld(self):
        self.assertEqual(B.public_statement('CREATE DATABASE "copy2" TEMPLATE secretname STRATEGY WAL_LOG'),
                         "statement withheld")
        self.assertEqual(B.public_statement("SELECT * FROM listings"), "statement withheld")

    def test_no_statement(self):
        self.assertEqual(B.public_statement(None), "none")

    def test_a_failure_without_a_database_error_names_the_methods_command(self):
        self.assertEqual(B.public_command("snap", None, "SET file_copy_method = clone"), B.COMMANDS["snap"])
        self.assertEqual(B.public_command("file_clone", "42704", "SET file_copy_method = clone"),
                         "SET file_copy_method = clone")


class Page(unittest.TestCase):
    def test_status_and_items(self):
        self.assertTrue(B.page_ok(200, 4, 200, 4))
        self.assertTrue(B.page_ok(200, 3, 200, None))
        self.assertFalse(B.page_ok(302, 4, 200, 4))
        self.assertFalse(B.page_ok(200, 3, 200, 4))


GOOD_NET = ("links 1\nroutes 0\nguard as written\n"
            + "".join(f"probe {p} as {u}: blocked\n" for u in ("root", "app")
                      for p in ("public-v4-tcp", "public-v4-udp", "private-v4-tcp", "public-v6-tcp", "name-lookup")))
GOOD_RESTORED = GOOD_NET + "control loopback: answered\n"


def guard_listing(tap=False, policy="drop", extra=(), forward=(), last=None, packets=0, handles=0):
    """nft -j list table inet mfbguard, for the rule set netns-b.sh create loads (with tap,
    the microVM's link too), or that rule set changed as the arguments say."""
    def meta(key, value):
        return {"match": {"op": "==", "left": {"meta": {"key": key}}, "right": value}}

    def ip(field):
        return {"match": {"op": "==", "left": {"payload": {"protocol": "ip", "field": field}}, "right": "172.16.0.2"}}
    t = {"family": "inet", "table": "mfbguard"}
    h = itertools.count(1 + handles)
    rules = {"output": [[meta("oif", "lo"), {"accept": None}]]
             + ([[meta("oifname", "tap0"), ip("daddr"), {"accept": None}]] if tap else []) + list(extra)
             + [last or [{"counter": "out_dropped"}, {"drop": None}]],
             "input": [[meta("iif", "lo"), {"accept": None}]]
             + ([[meta("iifname", "tap0"), ip("saddr"), {"accept": None}]] if tap else []),
             "forward": list(forward)}
    # In the order nft lists it in mf-real-app-b: the chains, the counter, then the rules.
    out = [{"metainfo": {"version": "1.0.9"}},
           {"table": {"family": "inet", "name": "mfbguard", "handle": next(h)}}]
    out += [{"chain": {**t, "name": c, "handle": next(h), "type": "filter", "hook": c, "prio": 0, "policy": policy}}
            for c in rules]
    out += [{"counter": {**t, "name": "out_dropped", "handle": next(h), "packets": packets, "bytes": 60 * packets}}]
    out += [{"rule": {**t, "chain": c, "handle": next(h), "expr": e}} for c in rules for e in rules[c]]
    return json.dumps({"nftables": out})


class NetnsGuard(unittest.TestCase):
    """netns-b.sh check, with ip, nft and timeout replaced: the copy's rule set must list as
    create's does, loaded into a namespace of its own, and have the guard's shape. Every
    probe the stand-ins are asked to run is blocked."""

    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d)
        fakes = {
            "ip": '#!/bin/bash\n'
                  'case "$1 $2" in\n'
                  '  "netns exec") ns=$3; shift 3\n'
                  '    case $1 in ip) NS=$ns exec "$0" "${@:2}" ;; nft) NS=$ns exec "$FAKE/nft" "${@:2}" ;; esac\n'
                  '    exit 1 ;;\n'
                  '  "netns add") echo "add $3" >> "$FAKE/netns.log"; [[ ! -e $FAKE/no-add ]] ;;\n'
                  '  "netns delete") echo "delete $3" >> "$FAKE/netns.log" ;;\n'
                  '  "-o link") seq "$LINKS" ;;\n'
                  '  "-4 route") [[ -z $TAP ]] || echo "172.16.0.0/30 dev tap0 proto kernel scope link src 172.16.0.1" ;;\n'
                  '  "-6 route") ;;\n'
                  '  *) exit 1 ;;\n'
                  'esac\n',
            "nft": '#!/bin/bash\n'
                   'if [[ $1 == -f ]]; then cat > "$FAKE/$NS.loaded"; [[ ! -e $FAKE/no-load ]]; exit; fi\n'
                   'if [[ "$*" == "-j list set inet mfbresets db_resets" ]]; then cat "$FAKE/$NS.resets"; exit; fi\n'
                   '[[ "$*" == "-j list table inet mfbguard" && -f $FAKE/$NS.json ]] || exit 1\n'
                   'cat "$FAKE/$NS.json"\n',
            "timeout": '#!/bin/bash\nshift; exec "$@"\n',
        }
        for name, text in fakes.items():
            with open(os.path.join(self.d, name), "w") as f:
                f.write(text)
            os.chmod(os.path.join(self.d, name), 0o755)

    def check(self, got, ref=None, tap=False):
        """got: the copy's listing (None: no rule set); ref: what loading create's rule set
        lists as (None: the namespace for it cannot be made)."""
        for ns, listing in (("mfb1", got), ("mfbref-mfb1", ref)):
            if listing is not None:
                with open(os.path.join(self.d, f"{ns}.json"), "w") as f:
                    f.write(listing)
        if ref is None:
            open(os.path.join(self.d, "no-add"), "w").close()
        env = {**os.environ, "PATH": self.d + os.pathsep + os.environ["PATH"], "FAKE": self.d,
               "LINKS": "2" if tap else "1", "TAP": "tap" if tap else ""}
        r = subprocess.run(["bash", os.path.join(SLICE, "guest", "netns-b.sh"), "check", "mfb1"] + (["tap"] if tap else []),
                           capture_output=True, text=True, env=env)
        guard = re.findall(r"^guard (.*)$", r.stdout, re.M)
        self.assertNotIn(": reached", r.stdout)
        return r.returncode, guard

    def test_the_resets_are_counted_per_port_and_unread_without_the_set(self):
        # write_attempt's evidence of a dead connection: nft's JSON listing of the set, one
        # element per port of the application's end, as nft 1.0.9 lists a dynamic set
        # whose elements hold counters
        env = {**os.environ, "PATH": self.d + os.pathsep + os.environ["PATH"], "FAKE": self.d}
        script = os.path.join(SLICE, "guest", "netns-b.sh")
        t = {"family": "inet", "name": "db_resets", "table": "mfbresets", "type": "inet_service", "handle": 2,
             "size": 65535, "flags": ["dynamic"]}
        listings = {"mfb1": {**t, "elem": [{"elem": {"val": 40001, "counter": {"packets": 3, "bytes": 120}}},
                                           {"elem": {"val": 51000, "counter": {"packets": 1, "bytes": 40}}}]},
                    "mfb3": t,                                  # no reset yet: no element
                    "mfb4": {**t, "elem": [40001]}}            # an element without its count
        for ns, s in listings.items():
            with open(os.path.join(self.d, f"{ns}.resets"), "w") as f:
                json.dump({"nftables": [{"metainfo": {"version": "1.0.9"}}, {"set": s}]}, f)
        got = [subprocess.run(["bash", script, "resets", ns], capture_output=True, text=True, env=env).stdout
               for ns in ("mfb1", "mfb2", "mfb3", "mfb4")]
        self.assertEqual(got, ["resets read\nport 40001 3\nport 51000 1\n", "resets unread\n", "resets read\n",
                               "resets read\nport 40001 -1\n"])
        self.assertEqual([B.resets_count(x) for x in got + [""]],
                         [{40001: 3, 51000: 1}, None, {}, None, None])   # "": the script did not run
    def test_a_rule_set_as_create_writes_it_passes(self):
        good = guard_listing()
        self.assertEqual(self.check(good, good), (0, ["as written"]))
        with open(os.path.join(self.d, "mfbref-mfb1.loaded")) as f:
            loaded = f.read()
        self.assertIn("policy drop", loaded)
        self.assertNotIn("tap0", loaded)
        with open(os.path.join(self.d, "netns.log")) as f:
            self.assertEqual(f.read().split("\n")[-3:], ["add mfbref-mfb1", "delete mfbref-mfb1", ""])

    def test_its_counts_and_handles_do_not_count_as_a_change(self):
        self.assertEqual(self.check(guard_listing(packets=7, handles=40), guard_listing()), (0, ["as written"]))

    def test_a_microvms_namespace_compares_with_the_rule_set_for_its_link(self):
        self.assertEqual(self.check(guard_listing(tap=True), guard_listing(tap=True), tap=True), (0, ["as written"]))
        with open(os.path.join(self.d, "mfbref-mfb1.loaded")) as f:
            self.assertRegex(f.read(), r'oifname "?tap0"? ip daddr 172\.16\.0\.2 accept')
        self.assertEqual(self.check(guard_listing(), guard_listing(tap=True), tap=True), (1, ["changed"]))

    def test_a_rule_set_unlike_creates_is_changed_and_fails(self):
        allow_all = [{"accept": None}]
        for label, got in (("policy accept", guard_listing(policy="accept")),
                           ("an added accept", guard_listing(extra=[allow_all])),
                           ("a rule in forward", guard_listing(forward=[allow_all])),
                           ("the counted drop gone", guard_listing(last=allow_all)),
                           ("the microVM's link let through", guard_listing(tap=True))):
            with self.subTest(label):
                self.assertEqual(self.check(got, guard_listing()), (1, ["changed"]))

    def test_without_the_guards_shape_even_a_match_with_create_fails(self):
        # Were create's own rule set to lose what makes it a guard, the copy's would still
        # match it; the shape is checked apart.
        jump = [{"jump": {"target": "elsewhere"}}]
        for label, both in (("policy accept", guard_listing(policy="accept")),
                            ("a rule in forward", guard_listing(forward=[[{"accept": None}]])),
                            ("no counted drop", guard_listing(last=[{"counter": "out_dropped"}, {"accept": None}])),
                            ("another verdict", guard_listing(extra=[jump]))):
            with self.subTest(label):
                self.assertEqual(self.check(both, both), (1, ["changed"]))

    def test_no_rule_set_is_absent_and_no_reference_is_changed(self):
        self.assertEqual(self.check(None, guard_listing()), (1, ["absent"]))
        os.unlink(os.path.join(self.d, "mfbref-mfb1.json"))
        self.assertEqual(self.check(guard_listing(), None), (1, ["changed"]))

    def test_a_reference_that_did_not_load_is_not_compared_with(self):
        open(os.path.join(self.d, "no-load"), "w").close()
        good = guard_listing()
        self.assertEqual(self.check(good, good), (1, ["changed"]))


class CopyRoute(unittest.TestCase):
    def test_loopback_only_no_route_guard_and_every_probe_blocked_passes(self):
        ok, facts = B.copy_route_facts(GOOD_NET, 0)
        self.assertTrue(ok)
        self.assertEqual(facts, {"links": 1, "routes": 0, "guard": 1, "probes_blocked": 10, "probes_reached": 0})

    def test_each_failing_fact_fails(self):
        for label, out, rc in (
                ("a second link", GOOD_NET.replace("links 1", "links 2"), 0),
                ("a route", GOOD_NET.replace("routes 0", "routes 1"), 0),
                ("no guard", GOOD_NET.replace("guard as written", "guard absent"), 0),
                ("a changed guard", GOOD_NET.replace("guard as written", "guard changed"), 0),
                ("a probe reached", GOOD_NET.replace("name-lookup as app: blocked", "name-lookup as app: reached"), 0),
                ("no probes", "links 1\nroutes 0\nguard as written\n", 0),
                ("no links line", GOOD_NET.replace("links 1\n", ""), 0),
                ("the check failed", GOOD_NET, 1)):
            with self.subTest(label):
                self.assertFalse(B.copy_route_facts(out, rc)[0])

    def test_a_microvms_namespace_has_exactly_one_more_link(self):
        two = GOOD_NET.replace("links 1", "links 2")
        self.assertTrue(B.copy_route_facts(two, 0, taps=1)[0])
        self.assertFalse(B.copy_route_facts(GOOD_NET, 0, taps=1)[0])
        self.assertFalse(B.copy_route_facts(GOOD_NET.replace("links 1", "links 3"), 0, taps=1)[0])

    def test_a_restored_copy_passes_with_its_route_closed_and_the_control_answered(self):
        ok, facts = B.restored_route_facts(GOOD_RESTORED, 0)
        self.assertTrue(ok)
        self.assertEqual(facts, {"links": 1, "routes": 0, "guard": 1, "probes_blocked": 10, "probes_reached": 0,
                                 "control": 1})

    def test_a_restored_copy_fails_with_a_probe_reached_or_the_control_unanswered(self):
        for label, out, rc in (
                ("a probe reached", GOOD_RESTORED.replace("public-v4-tcp as root: blocked",
                                                          "public-v4-tcp as root: reached"), 0),
                ("no guard", GOOD_RESTORED.replace("guard as written", "guard absent"), 0),
                ("the control failed", GOOD_RESTORED.replace("answered", "failed"), 0),
                ("no control", GOOD_NET, 0),
                ("the check failed", GOOD_RESTORED, 1)):
            with self.subTest(label):
                self.assertFalse(B.restored_route_facts(out, rc)[0])


class OwnDatabase(unittest.TestCase):
    SRC = {"public.a": (1, 2), "public.visits": (3, 4)}

    def test_the_sources_data_and_an_own_connection_passes(self):
        ok, facts = B.own_database(dict(self.SRC), self.SRC, LOGIN, 1)
        self.assertTrue(ok)
        self.assertEqual(facts, {"tables": 2, "tables_differing": 0, "own_connections": 1})

    def test_a_login_table_may_differ(self):
        self.assertTrue(B.own_database({**self.SRC, "public.visits": (9, 9)}, self.SRC, LOGIN, 2)[0])

    def test_another_table_differing_or_missing_fails(self):
        self.assertFalse(B.own_database({**self.SRC, "public.a": (1, 3)}, self.SRC, LOGIN, 1)[0])
        self.assertFalse(B.own_database({"public.visits": (3, 4)}, self.SRC, LOGIN, 1)[0])

    def test_no_connection_of_its_own_fails(self):
        self.assertFalse(B.own_database(dict(self.SRC), self.SRC, LOGIN, 0)[0])

    def test_an_empty_source_fails(self):
        self.assertFalse(B.own_database({}, {}, LOGIN, 1)[0])


class Isolation(unittest.TestCase):
    BEFORE = {"public.a": (1,), "public.visits": (1,)}
    AFTER = {"public.a": (1,), "public.visits": (2,)}

    def iso(self, c1_after=None, src_after=None, c2_after=None):
        b = self.BEFORE
        return B.isolation(b, c1_after or self.AFTER, b, src_after or b, b, c2_after or b, LOGIN)

    def test_a_login_written_only_in_the_first_copy_passes(self):
        ok, facts = self.iso()
        self.assertTrue(ok)
        self.assertEqual(facts, {"tables_written": 1, "tables_outside_login": 0, "tables_changed_in_source": 0,
                                 "tables_changed_in_other_copy": 0})

    def test_nothing_written_fails(self):
        self.assertFalse(self.iso(c1_after=self.BEFORE)[0])

    def test_a_table_outside_the_login_written_fails(self):
        self.assertFalse(self.iso(c1_after={"public.a": (2,), "public.visits": (2,)})[0])

    def test_the_write_seen_in_the_source_or_the_other_copy_fails(self):
        self.assertFalse(self.iso(src_after=self.AFTER)[0])
        self.assertFalse(self.iso(c2_after=self.AFTER)[0])


class Cleanup(unittest.TestCase):
    ROOT_NS, APP, SRC_SID = 100, 1001, 50
    SOURCE = [("postgres", 113, 100, 7, "postgres -D bsrc"), ("node", 1001, 100, 50, "node server"),
              ("python3", 0, 100, 9, "python3 -I /opt/mf/stage_b.py stage-b")]

    def left(self, namespaces=(), entries=("golden", "live", "bsrc"), databases=0, procs=(), images=(), source_ns=(),
             containers=("mfneon-pageserver-1", "mfneon_c_nsrc1"), timelines=0):
        return B.leftovers(list(namespaces), list(entries), databases, self.SOURCE + list(procs),
                           self.ROOT_NS, self.APP, self.SRC_SID, list(images), set(source_ns), list(containers),
                           timelines)

    def test_the_microvm_sources_are_not_leftovers_but_a_copy_beside_them_is(self):
        fc_source = [("firecracker", 0, 300, 70, "firecracker --api-sock /run/mfb-fc/mfbs1.sock"),
                     ("python3", 0, 300, 71, "python3 -I /opt/mf/nsfwd.py - 127.0.0.1:3000 172.16.0.2:3080"),
                     ("python3", 0, 100, 72, "python3 -I /opt/mf/nsfwd.py mfbs1 172.16.0.1:5432 5432")]
        state = self.left(namespaces=["mfbs1"], entries=("golden", "live", "bsrc", "fcsrc1"), procs=fc_source,
                          source_ns=[300])
        self.assertTrue(B.cleaned(state), state)
        state = self.left(procs=fc_source + [("firecracker", 0, 301, 73, "firecracker --api-sock /run/mfb-fc/copy1.sock")],
                          source_ns=[300])
        self.assertEqual((state["microvms"], state["forwarders"]), (1, 0))

    def test_the_source_alone_is_clean(self):
        state = self.left()
        self.assertTrue(B.cleaned(state))
        self.assertEqual(sorted(state), ["app_processes_not_source", "databases", "forwarders", "images",
                                         "microvms", "namespaces", "neon_computes", "neon_timelines",
                                         "outside_root_namespace", "trees", "uffd_handlers"])

    def test_each_kind_of_leftover_is_counted_and_fails(self):
        for label, kw, key in (
                ("a namespace", {"namespaces": ["mfb3", "other"]}, "namespaces"),
                ("a tree", {"entries": ["golden", "copy2"]}, "trees"),
                ("a CRIU image", {"images": ["copy1", "other"]}, "images"),
                ("a database", {"databases": 1}, "databases"),
                ("a database server in a namespace", {"procs": [("postgres", 113, 200, 8, "postgres")]},
                 "outside_root_namespace"),
                ("an application process of a copy", {"procs": [("node", 1001, 100, 60, "node")]},
                 "app_processes_not_source"),
                ("a microVM", {"procs": [("firecracker", 0, 100, 61, "firecracker")]}, "microvms"),
                ("a uffd handler", {"procs": [("mf-uffd-handler", 0, 301, 63, "/opt/mf-uffd/mf-uffd-handler")]},
                 "uffd_handlers"),
                ("a forwarder", {"procs": [("python3", 0, 100, 62, "python3 -I /opt/mf/nsfwd.py mfb1 5432 5432")]},
                 "forwarders"),
                ("a copy's Neon compute", {"containers": ["mfneon_c_nsrc2", "mfneon_c_copy3", "mfneon-safekeeper1-1"]},
                 "neon_computes"),
                ("a copy's Neon timeline", {"timelines": 1}, "neon_timelines")):
            with self.subTest(label):
                state = self.left(**kw)
                self.assertEqual(state[key], 1)
                self.assertFalse(B.cleaned(state))


FAKE_DOCKER = """\
import json, os, sys
st = os.environ["FAKE_DOCKER"]
state = json.load(open(st))
args = sys.argv[1:]
with open(st + ".log", "a") as log:
    log.write(" ".join(args) + "\\n")
if args[0] == "ps":
    if state.get("ps_fail"):
        sys.exit(1)
    print("\\n".join(c for c, up in state["containers"].items() if up or "-aq" in args))
elif args[:2] == ["rm", "-f"]:
    if not state.get("rm_keep"):
        for c in args[2:]:
            state["containers"].pop(c, None)
    json.dump(state, open(st, "w"))
    sys.exit(1 if state.get("rm_fail") else 0)
"""


# systemctl for Docker's unit: is-active reads FAKE_UNIT's state; start records itself,
# then leaves FAKE_START's state, or does not return ("hang").
SYSTEMD_FAKE = """state=$(<"$FAKE_UNIT")
case $1 in
  is-active) [[ $2 == -q ]] || echo "$state"; [[ $state == active ]] ;;
  start) echo start >> "$FAKE_UNIT.log"
         if [[ $FAKE_START == hang ]]; then while :; do sleep 1; done; fi
         echo "$FAKE_START" > "$FAKE_UNIT"; [[ $FAKE_START == active ]] ;;
  *) exit 1 ;;
esac"""

# timeout SECONDS CMD...: exits 124 when CMD has not ended in time, as coreutils' does.
BOUND_FAKE = """
import subprocess, sys
try:
    sys.exit(subprocess.run(sys.argv[2:], timeout=float(sys.argv[1])).returncode)
except subprocess.TimeoutExpired:
    sys.exit(124)
"""


class Sweep(unittest.TestCase):
    """sweep-b.sh's containers: it removes every one, running or stopped, and fails when
    one could not be removed or may be left; stage_b.py scrub fails with it, and on any
    container still there. And the huge page pool it empties."""

    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="mf-sweep-test.")
        self.addCleanup(shutil.rmtree, self.dir)
        self.bin = os.path.join(self.dir, "bin")
        os.makedirs(self.bin)
        for tool in ("awk", "seq", "sleep", "wc", "cat"):
            os.symlink(shutil.which(tool), os.path.join(self.bin, tool))
        # The machine: no namespaces, nothing to kill, and nothing removed outside the test.
        for name, body in (("ip", "exit 0"), ("pkill", "exit 1"), ("rm", "exit 0"), ("systemctl", SYSTEMD_FAKE)):
            self.tool(name, f"#!/bin/bash\n{body}\n")
        self.tool("timeout", f"#!{sys.executable}\n{BOUND_FAKE}")
        self.state = os.path.join(self.dir, "docker.json")
        self.unit = os.path.join(self.dir, "docker.unit")
        self.proc = os.path.join(self.dir, "proc")

    def tool(self, name, text):
        path = os.path.join(self.bin, name)
        with open(path, "w") as f:
            f.write(text)
        os.chmod(path, 0o755)

    def sweep(self, containers=None, unit="active", start="active", wait=None, **faults):
        """unit: Docker's state as the sweep finds it; start: the state systemctl start
        leaves (or "hang": it does not return)."""
        if containers is not None:
            self.tool("docker", f"#!{sys.executable}\n{FAKE_DOCKER}")
            with open(self.state, "w") as f:
                json.dump({"containers": containers, **faults}, f)
        with open(self.unit, "w") as f:
            f.write(unit)
        env = {"PATH": self.bin, "FAKE_DOCKER": self.state, "FAKE_UNIT": self.unit, "FAKE_START": start,
               "MF_PROC": self.proc}
        if wait is not None:
            env["MF_DOCKER_WAIT"] = str(wait)
        # Bounded, so a sweep that waits on a start that never returns fails here.
        r = subprocess.run(["/bin/bash", os.path.join(SLICE, "guest", "sweep-b.sh")], env=env,
                           capture_output=True, text=True, timeout=60)
        left = None
        if containers is not None:
            with open(self.state) as f:
                left = json.load(f)["containers"]
        return r.returncode, left, r.stderr

    def docker_calls(self):
        with open(self.state + ".log") as f:
            return f.read().splitlines()

    def test_the_huge_page_pool_a_run_left_reserved_is_emptied_and_a_kernel_without_one_is_no_failure(self):
        os.makedirs(os.path.join(self.proc, "sys", "vm"))
        pool = os.path.join(self.proc, "sys", "vm", "nr_hugepages")
        with open(pool, "w") as f:
            f.write("1023\n")
        rc, _, err = self.sweep()
        with open(pool) as f:
            self.assertEqual((rc, f.read()), (0, "0\n"))
        shutil.rmtree(self.proc)
        rc, _, err = self.sweep()
        self.assertEqual((rc, err), (0, ""))

    def test_every_container_running_or_stopped_is_removed(self):
        rc, left, _ = self.sweep({"mfneon-pageserver-1": True, "mfprobe-listen": False})
        self.assertEqual((rc, left), (0, {}))

    def test_a_removal_that_fails_fails_the_sweep_even_when_nothing_is_left(self):
        # The outcome is unknown: docker rm -f said it failed, whatever the list says now.
        rc, left, err = self.sweep({"mfneon-safekeeper1-1": True}, rm_fail=True)
        self.assertEqual((rc, left), (1, {}))
        self.assertIn("removing the containers failed", err)

    def test_a_container_still_there_after_its_removal_fails_the_sweep(self):
        rc, left, err = self.sweep({"mfneon-pageserver-1": True, "mfneon_c_copy1": False}, rm_keep=True)
        self.assertEqual(rc, 1)
        self.assertEqual(len(left), 2)
        self.assertIn("containers left 2", err)

    def test_a_list_that_cannot_be_read_or_docker_not_running_fails_the_sweep(self):
        rc, _, err = self.sweep({"mfneon-pageserver-1": True}, ps_fail=True)
        self.assertEqual(rc, 1)
        self.assertIn("cannot be read", err)
        os.unlink(self.state + ".log")
        rc, _, err = self.sweep({"mfneon-pageserver-1": True}, unit="failed", start="failed")
        self.assertEqual(rc, 3)
        self.assertIn("Docker did not start within 120 s (failed)", err)
        self.assertFalse(os.path.exists(self.state + ".log"))   # nothing was asked of Docker

    def test_docker_still_starting_is_waited_for(self):
        # Just after the VM starts, Docker can still be activating; a Docker that failed
        # is started again. Either way the sweep goes on once it runs.
        for unit in ("activating", "failed", "inactive"):
            with self.subTest(unit):
                rc, left, _ = self.sweep({"mfneon-pageserver-1": True}, unit=unit)
                self.assertEqual((rc, left), (0, {}))
                self.assertEqual(self.started(), 1)
        self.sweep({"mfneon-pageserver-1": True})
        self.assertEqual(self.started(), 0)   # a running Docker is left as it is

    def test_docker_that_does_not_start_in_time_stops_the_sweep(self):
        t0 = time.monotonic()
        rc, _, err = self.sweep({"mfneon-pageserver-1": True}, unit="activating", start="hang", wait=1)
        self.assertLess(time.monotonic() - t0, 4)
        self.assertEqual(rc, 3)
        self.assertIn("Docker did not start within 1 s (activating)", err)
        self.assertFalse(os.path.exists(self.state + ".log"))

    def started(self):
        """How many times the sweep started Docker since the last call."""
        log = self.unit + ".log"
        if not os.path.exists(log):
            return 0
        with open(log) as f:
            n = len(f.read().split())
        os.unlink(log)
        return n

    def test_without_docker_the_sweep_passes(self):
        self.assertEqual(self.sweep()[0], 0)

    def scrub(self, swept=True, containers=0, argv=None, sweep_exit=None, pids=staticmethod(lambda: [])):
        exit_code = sweep_exit if sweep_exit is not None else 0 if swept else 1
        result = types.SimpleNamespace(returncode=exit_code, stdout="", stderr="")
        self.kept = []
        with mock.patch.object(B, "run", lambda cmd, **k: result), \
                mock.patch.object(B, "remove_tree", lambda path: None), \
                mock.patch.object(B.shutil, "rmtree", lambda *a, **k: None), \
                mock.patch.object(B.os.path, "isdir", lambda path: False), \
                mock.patch.object(B.mf, "scrub", lambda keep=None: self.kept.append(keep) or 0), \
                mock.patch.object(B.mf.Server, "pids", pids), \
                mock.patch.object(B, "netns_list", lambda: []), \
                mock.patch.object(B, "processes", lambda: []), \
                mock.patch.object(B.appdata, "running",
                                  lambda: collections.Counter(containers=containers)), \
                contextlib.redirect_stderr(io.StringIO()):
            return B.main(["stage_b.py", "scrub", *argv]) if argv is not None else B.scrub()

    def test_the_scrub_fails_on_a_container_left_or_a_failed_sweep(self):
        self.assertEqual(self.scrub(), 0)
        self.assertEqual(self.scrub(containers=1), 1)
        self.assertEqual(self.scrub(swept=False), 1)

    def test_the_scrub_passes_on_a_vm_without_the_application_user(self):
        # A fresh VM's first scrub runs before setup.sh makes mfapp: no user, so no process
        # of it, not a KeyError (2026-11-25: the scrub crashed there). The real pids() runs,
        # over a /proc of one process that is not the user's.
        def no_user(name):
            raise KeyError(name)
        with mock.patch.object(B.mf.pwd, "getpwnam", no_user), \
                mock.patch.object(B.mf.os, "listdir", lambda path: ["1", "self"]), \
                mock.patch.object(B.mf.os, "stat", lambda path: types.SimpleNamespace(st_uid=0)):
            self.assertEqual(self.scrub(pids=B.mf.Server.pids), 0)

    def test_docker_that_did_not_start_fails_the_scrub_and_says_so(self):
        # The sweep's own message goes to the private log; the terminal gets this line.
        said = []
        with mock.patch.object(B.mf, "say", said.append):
            self.assertEqual(self.scrub(sweep_exit=3), 1)
            self.assertEqual(said, ["scrub: Docker did not start"])
            self.assertEqual(self.scrub(swept=False), 1)
        self.assertEqual(said, ["scrub: Docker did not start"])

    def test_a_copys_tree_that_cannot_be_removed_stops_no_later_step_and_fails_with_the_first_error(self):
        # As mf.py's scrub: every tree and mf.py's scrub (the subject's data, the core
        # dumps last) still run, and the scrub then fails with the first error.
        trees = {"/data/app": ["shop"], "/data/pg": ["shop"],
                 "/data/app/shop": ["copy1", "copy2", "live"], "/data/pg/shop": ["copy1"]}
        tried, scrubbed = [], []

        def remove_tree(path):
            tried.append(path)
            if path.endswith("/copy1"):
                raise OSError(f"stuck {path}")
        result = types.SimpleNamespace(returncode=0, stdout="", stderr="")
        with mock.patch.object(B, "run", lambda cmd, **k: result), \
                mock.patch.object(B, "remove_tree", remove_tree), \
                mock.patch.object(B.shutil, "rmtree", lambda *a, **k: None), \
                mock.patch.object(B.os.path, "isdir", lambda path: path in trees), \
                mock.patch.object(B.os, "listdir", lambda path: trees[path]), \
                mock.patch.object(B.mf, "scrub", lambda keep=None: scrubbed.append(keep) or 0), \
                mock.patch.object(B.mf.Server, "pids", lambda: []), \
                mock.patch.object(B, "netns_list", lambda: []), \
                mock.patch.object(B, "processes", lambda: []), \
                mock.patch.object(B.appdata, "running", lambda: collections.Counter(containers=0)), \
                contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaisesRegex(OSError, "^stuck /data/app/shop/copy1$"):
                B.scrub("r-1")
        self.assertEqual(tried, ["/data/app/shop/copy1", "/data/app/shop/copy2", "/data/pg/shop/copy1"])
        self.assertEqual(scrubbed, ["r-1"])

    def test_the_scrub_keeps_only_the_run_it_is_given(self):
        # mf.py's scrub removes every run's folder but this one (tests/test_stage.py RunFolders).
        for argv, want in (([], None), (["r-1"], "r-1")):
            self.assertEqual(self.scrub(argv=argv), 0)
            self.assertEqual(self.kept, [want])
        for argv in (["Bad"], ["../x"], ["a", "b"]):
            self.assertEqual(self.scrub(argv=argv), 2)
            self.assertEqual(self.kept, [])


class NeonRules(unittest.TestCase):
    def test_a_process_in_a_docker_container_is_known_by_its_cgroup(self):
        cid = "ab" * 32
        for text, want in ((f"0::/system.slice/docker-{cid}.scope\n", True),
                           (f"12:memory:/docker/{cid}\n0::/\n", True),
                           ("0::/system.slice/ssh.service\n", False),
                           ("0::/user.slice/user-0.slice/session-1.scope\n", False),
                           (f"0::/system.slice/docker-{cid[:20]}.scope\n", False)):
            with self.subTest(text):
                self.assertEqual(B.in_docker(text), want)

    def test_only_a_copys_database_is_answered_as_the_application(self):
        seen = []

        def first_answer(t, deadline_ns, alive=None, sql="SELECT aid FROM pgbench_accounts WHERE aid = 1"):
            seen.append((t.server.host, t.server.port, t.server.user, t.server.password, t.db, t.name, sql))
            return 1
        C = types.SimpleNamespace(first_answer=first_answer, Server=lambda port, host, user, password:
                                  types.SimpleNamespace(port=port, host=host, user=user, password=password),
                                  Target=lambda server, db, name: types.SimpleNamespace(server=server, db=db, name=name))
        B.app_first_answer(C, "pw")
        wrapper = C.first_answer
        B.app_first_answer(C, "other")   # once only: the second call keeps the first wrapper
        self.assertIs(C.first_answer, wrapper)
        admin = types.SimpleNamespace(host="127.0.0.1", port=55433, user="cloud_admin", password="cloud_admin")
        C.first_answer(types.SimpleNamespace(server=admin, db="postgres", name=""), 0)
        C.first_answer(types.SimpleNamespace(server=admin, db=mf.DB, name="nsrc1"), 0, sql="SELECT 1")
        C.first_answer(types.SimpleNamespace(server=admin, db=mf.DB, name="copy12"), 0)
        self.assertEqual(seen, [
            ("127.0.0.1", 55433, "cloud_admin", "cloud_admin", "postgres", "", "SELECT aid FROM pgbench_accounts WHERE aid = 1"),
            ("127.0.0.1", 55433, "cloud_admin", "cloud_admin", mf.DB, "nsrc1", "SELECT 1"),
            ("127.0.0.1", 55433, mf.ROLE, "pw", mf.DB, "copy12", "SELECT 1")])

    def test_a_copys_first_answer_is_timed_with_its_failed_tries_and_others_are_not(self):
        # slice 1's first answer asks alive after each try that failed; a copy's is timed
        # (LAST_ANSWER) whether or not its caller gave one
        def first_answer(t, deadline_ns, alive=None, sql=None):
            if t.name == "copy1":
                return 7 if alive() and alive() and alive() else None
            return None if alive is None else 8
        C = types.SimpleNamespace(first_answer=first_answer, Server=lambda port, host, user, password: None,
                                  Target=lambda server, db, name: types.SimpleNamespace(server=server, db=db, name=name))
        B.app_first_answer(C, "pw")
        src = types.SimpleNamespace(server=types.SimpleNamespace(port=1), db=mf.DB, name="")
        B.LAST_ANSWER.clear()
        self.assertEqual(C.first_answer(src, 0), None)
        self.assertEqual(B.LAST_ANSWER, {})
        copy = types.SimpleNamespace(server=types.SimpleNamespace(port=1), db=mf.DB, name="copy1")
        clock = itertools.count(50.0, 0.5)
        with mock.patch.object(B.time, "monotonic", lambda: next(clock)):
            self.assertEqual(C.first_answer(copy, 0), 7)
        self.assertEqual(B.LAST_ANSWER, {"start": 50.0, "end": 50.5, "failed_tries": 3, "answered": 1})
        # the caller's alive still decides: a server that stopped ends the wait unanswered
        stops = iter([True, False])
        self.assertIsNone(C.first_answer(copy, 0, alive=lambda: next(stops)))
        self.assertEqual((B.LAST_ANSWER["failed_tries"], B.LAST_ANSWER["answered"]), (2, 0))

    def test_a_first_answer_that_raises_is_still_timed(self):
        def call(counted):
            counted()
            raise RuntimeError("the driver broke")
        with self.assertRaises(RuntimeError):
            B.timed_answer(call)
        self.assertEqual((B.LAST_ANSWER["failed_tries"], B.LAST_ANSWER["answered"]), (1, 0))
        self.assertIsNotNone(B.LAST_ANSWER["end"])

    def test_a_neon_copy_comes_from_the_neon_source_of_its_kind_of_server(self):
        st = B.StageB.__new__(B.StageB)
        st.sources = {k: k for k in ("process", "fc", "fc_both", "neon-process", "neon-fc")}
        for (server, method), want in ((("cold", B.NEON), "neon-process"), (("criu", B.NEON), "neon-process"),
                                       (("fc", B.NEON), "neon-fc"), (("fc", "dump"), "fc"), (("cold", "dump"), "process"),
                                       (("criu", "snap"), "process"), (("fc_both", B.IN_VM), "fc_both")):
            self.assertEqual(st.source_of(server, method), want, (server, method))

    def test_a_failed_setups_command_is_reported_only_in_its_public_shape(self):
        for text, want in (("docker pull ghcr.io/neondatabase/neon@sha256\n", "docker pull ghcr.io/neondatabase/neon@sha256"),
                           ("apt-get install docker.io docker-compose-v2", "apt-get install docker.io docker-compose-v2"),
                           ("", "bash /opt/mf/setup-neon.sh"), (None, "bash /opt/mf/setup-neon.sh"),
                           ("a\nb", "bash /opt/mf/setup-neon.sh"), ("rm $(x)", "bash /opt/mf/setup-neon.sh"),
                           ("x" * 101, "bash /opt/mf/setup-neon.sh")):
            self.assertEqual(B.neon_setup_command(text), want, text)

    def test_every_step_of_the_neon_setup_is_reported_by_its_own_command(self):
        # A label of another shape would be reported as the script, hiding which step failed.
        labels = neon_setup_labels()
        self.assertGreaterEqual(len(labels), 10)
        self.assertEqual(len(set(labels)), len(labels))
        for label in labels:
            self.assertEqual(B.neon_setup_command(label + "\n"), label)

    def stage(self, pairs=B.PAIRS):
        st = B.StageB.__new__(B.StageB)
        st.pairs, st.samples, st.checks = tuple(pairs), [], []
        st.n = {"reps": 2, "copies": 2}
        st.t_start = time.monotonic()
        return st

    def microvm_stage(self, fail=(), short=(), uffd=(1, 1)):
        """phase_microvms then phase_forks over B.PAIRS with the machine stubbed: a microVM
        source's start, stop and fork record which microVM sources run (st.events); the
        servers in fail do not answer signed in, those in short find their pool short
        (PoolShort); uffd is what uffd_ready reads (its kernel's, its handler's)."""
        st = self.stage()
        root = tempfile.mkdtemp(prefix="mf-stage-b-groups.")
        self.addCleanup(shutil.rmtree, root)
        st.prof, st.private, st.sec, st.live = types.SimpleNamespace(pg_root=root, app_root=root), root, {"db_password": "pw"}, []
        st.sources, st.events = {"process": B.Source("process")}, []

        def running():
            return sorted(n for n in st.sources if n in B.FC_SERVERS)

        def start(src, pool_copies=None):
            st.events.append(("start", src.server, [n for n in running() if n != src.server]))   # the others up
            st.pool_copies.append(pool_copies)
            if src.server in short:
                raise B.PoolShort("short")
            return src.server not in fail
        st.pool_copies = []

        def stop(src):
            st.events.append(("stop", src.server))
        st.start_microvm_source, st.stop_source = start, stop
        st.fork_method = lambda server, method, rep: st.events.append(("fork", server, running()))
        bench = types.SimpleNamespace(src=None, driver=types.SimpleNamespace(close=lambda: st.events.append(("close",))))
        exists = os.path.exists
        with mock.patch.object(B, "make_bench", lambda *a: (types.SimpleNamespace(Target=lambda *a: None), bench)), \
                mock.patch.object(B, "COPY_SOCK", os.path.join(root, "s")), \
                mock.patch.object(B, "CRIU_IMG", os.path.join(root, "i")), \
                mock.patch.object(B, "FC_RUN", os.path.join(root, "fc")), \
                mock.patch.object(B, "fingerprint", lambda db: {"t": 1}), \
                mock.patch.object(B, "uffd_ready", lambda: dict(zip(("uffd_kernel", "uffd_handler"), uffd))), \
                mock.patch.object(B.os.path, "exists", lambda p: p == "/dev/kvm" or exists(p)):
            st.phase_microvms()
            st.phase_forks()
        return st

    def test_one_microVM_source_runs_at_a_time_and_fc_both_s_pairs_come_after_the_others(self):
        # fc's and fc_both's sources up together starved fc_both's guest (the real
        # profile's quick run 1): fc's source stops before fc_both's starts, and each
        # pair forks with its own source's microVM as the only one running. The Neon
        # pairs are left to their phase, and the bench's driver is closed.
        st = self.microvm_stage()
        self.assertEqual(st.events[-2:], [("close",), ("stop", "fc_both")])
        starts = [e for e in st.events if e[0] == "start"]
        self.assertEqual(starts, [("start", "fc", []), ("start", "fc_both", [])])
        self.assertLess(st.events.index(("stop", "fc")), st.events.index(("start", "fc_both", [])))
        forks = [e for e in st.events if e[0] == "fork"]
        self.assertEqual(sorted((sv, tuple(vms)) for _, sv, vms in forks),
                         sorted((sv, ("fc_both",) if sv == "fc_both" else ("fc",))
                                for sv, m in B.PAIRS if m != B.NEON for _ in range(2)))
        last_other = max(k for k, e in enumerate(forks) if e[1] != "fc_both")
        self.assertTrue(all(e[1] == "fc_both" for e in forks[last_other + 1:]))
        groups = [s for s in st.samples if s["kind"] == "fork_group"]
        self.assertEqual([(g["group"], g["server"], g["pairs"]) for g in groups],
                         [(1, "fc", len([p for p in B.PAIRS if p[0] != "fc_both" and p[1] != B.NEON])), (2, "fc_both", 1)])
        self.assertTrue(groups[0]["start_s"] <= groups[0]["end_s"] <= groups[1]["start_s"] <= groups[1]["end_s"])

    def test_a_first_groups_microVM_that_does_not_answer_leaves_its_pairs_and_the_rest_go_with_the_next(self):
        st = self.microvm_stage(fail=("fc",))
        self.assertNotIn("fc", [e[1] for e in st.events if e[0] == "fork"])
        self.assertEqual({e[1]: tuple(e[2]) for e in st.events if e[0] == "fork"},
                         {"cold": ("fc_both",), "criu": ("fc_both",), "fc_both": ("fc_both",)})
        self.assertEqual([(g["group"], g["server"]) for g in st.samples if g["kind"] == "fork_group"], [(1, "fc_both")])
        self.assertEqual([c["ok"] for c in st.checks if c["check"] == "microvm_source_ready"], [False, True])

    def test_every_measured_microVM_source_reserves_its_pool_for_the_modes_live_copies(self):
        st = self.microvm_stage()
        self.assertEqual(st.pool_copies, [2, 2])
        self.assertEqual([c["ok"] for c in st.checks if c["check"] == "uffd_ready"], [True])

    def test_a_short_pool_drops_its_servers_pairs_by_name_and_the_next_group_goes_on(self):
        # fc's pool short: its source is stopped, its pairs (Neon's apart, whose source
        # reserves its own) are unavailable by the named reason, and fc_both's group runs
        st = self.microvm_stage(short=("fc",))
        self.assertIn(("stop", "fc"), st.events)
        dropped = [(s["server"], s["method"]) for s in st.samples if s["kind"] == "unavailable"]
        self.assertEqual(sorted(dropped), sorted(p for p in B.PAIRS if p[0] == "fc" and p[1] != B.NEON))
        self.assertEqual({(s["reason"], s["command"]) for s in st.samples if s["kind"] == "unavailable"},
                         {B.POOL_SHORT})
        self.assertEqual({e[1] for e in st.events if e[0] == "fork"}, {"cold", "criu", "fc_both"})
        self.assertIn(("fc", B.NEON), st.pairs)
        self.assertEqual([c["ok"] for c in st.checks if c["check"] == "microvm_source_ready"], [True])   # fc_both's

    def test_without_a_ready_uffd_handler_no_microVM_source_boots_and_its_pairs_are_dropped_by_name(self):
        for uffd in ((0, 1), (1, 0)):
            with self.subTest(uffd=uffd):
                st = self.microvm_stage(uffd=uffd)
                self.assertFalse([e for e in st.events if e[0] == "start"])
                self.assertEqual([(c["ok"], c["uffd_kernel"], c["uffd_handler"]) for c in st.checks
                                  if c["check"] == "uffd_ready"], [(False, *uffd)])
                dropped = sorted((s["server"], s["method"]) for s in st.samples if s["kind"] == "unavailable")
                self.assertEqual(dropped, sorted(p for p in B.PAIRS if p[0] in B.FC_SERVERS))   # Neon's fc too
                self.assertEqual({s["reason"] for s in st.samples if s["kind"] == "unavailable"}, {B.UFFD_UNREADY[0]})
                self.assertEqual({e[1] for e in st.events if e[0] == "fork"}, {"cold", "criu"})

    def test_fork_groups_put_the_other_servers_first_and_need_no_microVM(self):
        cold, fc_both = ("cold", "snap"), ("fc_both", B.IN_VM)
        self.assertEqual(B.fork_groups([fc_both, cold]), [("fc_both", [cold, fc_both])])
        self.assertEqual(B.fork_groups([cold]), [(None, [cold])])
        self.assertEqual(B.fork_groups([]), [])

    def test_the_summary_gives_each_fork_groups_times_and_warns_of_drift_across_groups(self):
        g = [{"kind": "fork_group", "group": 1, "server": "fc", "pairs": 18, "start_s": 812.0, "end_s": 4410.3},
             {"kind": "fork_group", "group": 2, "server": "fc_both", "pairs": 1, "start_s": 4480.0, "end_s": 4700.0}]
        text = B.summary_b(g, [], "full")
        self.assertIn("- Fork group 1, with the fc source microVM: 18 pairs, their copies from 812.0 s to 4410.3 s", text)
        self.assertIn("- Fork group 2, with the fc_both source microVM: 1 pair, their copies from 4480.0 s to 4700.0 s", text)
        self.assertIn("includes whatever changed between their times", text)
        self.assertNotIn("whatever changed", B.summary_b(g[:1], [], "full"))

    def test_a_server_that_did_not_start_drops_its_neon_pairs_only_when_asked(self):
        st = self.stage()
        st.drop_server(["fc"], "r", "c", neon=False)
        self.assertEqual({p for p in B.PAIRS if p[0] == "fc"} - set(st.pairs), {("fc", m) for m in B.METHODS})
        self.assertIn(("fc", B.NEON), st.pairs)
        st.drop_server(["fc"], "r", "c")
        self.assertNotIn(("fc", B.NEON), st.pairs)
        self.assertEqual(len(st.samples), len(B.METHODS) + 1)

    def test_without_its_setup_every_neon_pair_is_unavailable_with_the_failed_steps_command(self):
        root = tempfile.mkdtemp(prefix="mf-stage-b-neon.")
        self.addCleanup(shutil.rmtree, root)
        failed = os.path.join(root, "failed")
        for text, command in (("docker compose build compute1\n", "docker compose build compute1"),
                              (None, "bash /opt/mf/setup-neon.sh"), ("a 'quoted' word", "bash /opt/mf/setup-neon.sh")):
            with self.subTest(text):
                if text is None:
                    with contextlib.suppress(FileNotFoundError):
                        os.remove(failed)
                else:
                    with open(failed, "w") as f:
                        f.write(text)
                st = self.stage()
                with mock.patch.object(B, "NEON_MARK", os.path.join(root, "absent")), \
                        mock.patch.object(B, "NEON_FAILED", failed), \
                        mock.patch.object(B, "load_neon", side_effect=AssertionError("loaded")):
                    st.phase_neon()
                self.assertEqual(st.pairs, tuple(p for p in B.PAIRS if p[1] != B.NEON))
                self.assertEqual([(s["server"], s["method"], s["reason"], s["command"]) for s in st.samples],
                                 [(sv, B.NEON, B.NEON_SETUP, command) for sv in B.NEON_SERVERS])

    def neon_stage(self, fail=None, kvm=True, source_fails=()):
        """phase_neon with slice 1's stack, the golden load and the sources stubbed."""
        st = self.stage()
        root = tempfile.mkdtemp(prefix="mf-stage-b-neonphase.")
        self.addCleanup(shutil.rmtree, root)
        mark = os.path.join(root, "mark")
        open(mark, "w").close()
        st.private, st.sec, st.live, st.sources = root, {"db_password": "pw"}, [], {}
        st.server = None
        st.calls = []

        class Env:
            live = []

            def up(env):
                st.calls.append("up")
                if fail == "up":
                    raise RuntimeError("no stack")
                return "main"

            def down(env):
                st.calls.append("down")

            def drop(env, f):
                st.calls.append(("drop", f))

        def golden(N, main):
            st.calls.append("load")
            if fail == "load":
                raise RuntimeError("no load")
        st.neon_golden = golden

        def start(C, N, src):
            st.calls.append(("source", src.server, src.ns))
            return src.server not in source_fails
        st.start_neon_source = start
        st.stop_source = lambda src: st.calls.append(("stop", src.server))
        st.fork_method = lambda server, method, rep: st.calls.append(("fork", server, method, rep, st.neon is not None))
        exists = os.path.exists
        for target, name, value in ((B, "NEON_MARK", mark), (B, "load_neon", lambda pw: (None, None)),
                                    (B, "neon_env", lambda N, out: Env()),
                                    (B.os.path, "exists", lambda p: kvm if p == "/dev/kvm" else exists(p)),
                                    (B, "say", lambda msg: None), (mf, "say", lambda msg: None)):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)
        return st

    def neon_forks(self, st):
        return [x[1:3] for x in st.calls if x[0] == "fork"]

    def test_the_neon_phase_loads_once_starts_each_source_then_forks_only_its_pairs(self):
        st = self.neon_stage()
        st.phase_neon()
        self.assertEqual(st.calls[:4], ["up", "load", ("source", "process", "mfbs3"), ("source", "fc", "mfbs4")])
        self.assertEqual(sorted(self.neon_forks(st)), sorted([(sv, B.NEON) for sv in B.NEON_SERVERS] * 2))
        self.assertTrue(all(x[4] for x in st.calls if x[0] == "fork"))
        self.assertEqual(st.calls[-3:], [("stop", "process"), ("stop", "fc"), "down"])
        self.assertIsNone(st.neon)
        self.assertEqual([(x["ok"], x["server"]) for x in st.checks], [(True, "process"), (True, "fc")])

    def test_a_neon_step_that_fails_reports_the_pairs_and_takes_the_stack_down(self):
        for step in ("up", "load"):
            with self.subTest(step):
                st = self.neon_stage(fail=step)
                st.phase_neon()
                self.assertEqual(self.neon_forks(st), [])
                self.assertEqual(st.calls[-1], "down")
                self.assertEqual({(s["method"], s["reason"], s["command"]) for s in st.samples},
                                 {(B.NEON, *B.NEON_STEPS[step])})
                self.assertEqual(len(st.samples), len(B.NEON_SERVERS))

    def test_a_neon_source_that_does_not_answer_drops_its_pairs_and_not_the_others(self):
        st = self.neon_stage(source_fails=("process",))
        st.phase_neon()
        self.assertEqual(sorted(self.neon_forks(st)), [("fc", B.NEON)] * 2)
        self.assertEqual([(x["ok"], x["server"]) for x in st.checks], [(False, "process"), (True, "fc")])
        self.assertEqual(sorted((s["server"], s["reason"]) for s in st.samples),
                         [(sv, B.NEON_STEPS["source"][0]) for sv in ("cold", "criu")])
        self.assertEqual(list(st.sources), [])
        self.assertIn(("stop", "process"), st.calls)

    def test_a_neon_source_whose_compute_has_other_shared_buffers_fails_its_check_and_starts_no_server(self):
        for neon_mib, ok in ((128, True), (1, False)):
            with self.subTest(neon_mib=neon_mib):
                st, started = self.stage(), []
                st.local_buffers = 128 * 2**20
                st.neon = types.SimpleNamespace(next_port=55501, golden="g", branch=lambda tl: "b",
                                                start_compute=lambda f: types.SimpleNamespace(returncode=0),
                                                alive=lambda f: True, connect=lambda f: None)
                st.start_neon_process_source = lambda src: started.append(src.server) or True
                C = types.SimpleNamespace(first_answer=lambda *a, **k: 1.0, mono_ns=lambda: 0)
                N = types.SimpleNamespace(NFork=lambda branch, name, port: types.SimpleNamespace(target=port))
                with mock.patch.object(B, "shared_buffers_bytes", lambda pg: neon_mib * 2**20), \
                        mock.patch.object(mf, "say", lambda msg: None):
                    self.assertEqual(st.start_neon_source(C, N, types.SimpleNamespace(server="process")), ok)
                self.assertEqual(started, ["process"] if ok else [])
                self.assertEqual([(c["check"], c["ok"], c["neon_mib"], c["local_mib"]) for c in st.checks],
                                 [("neon_buffers_match", ok, neon_mib, 128)])

    def test_without_kvm_the_neon_microvm_pair_is_unavailable(self):
        st = self.neon_stage(kvm=False)
        st.phase_neon()
        self.assertNotIn(("source", "fc", "mfbs4"), st.calls)
        self.assertEqual([(s["server"], s["reason"]) for s in st.samples], [("fc", B.NO_KVM[0])])
        self.assertEqual(sorted(self.neon_forks(st)), sorted([("cold", B.NEON), ("criu", B.NEON)] * 2))

    def test_the_golden_timeline_is_frozen_and_checkpointed_before_it_is_settled(self):
        st = B.StageB.__new__(B.StageB)
        st.private = tempfile.mkdtemp(prefix="mf-stage-b-golden.")
        self.addCleanup(shutil.rmtree, st.private)
        st.sec, st.samples, order = {"db_password": "pw"}, [], []
        st.sample = lambda kind, **facts: st.samples.append(kind)
        main = types.SimpleNamespace(q=lambda db, sql: order.append(("main", db, sql)),
                                     checkpoint=lambda: order.append(("main", "CHECKPOINT")))
        st.neon = types.SimpleNamespace(golden="tl-golden", settle=lambda pairs: order.append(("settle", pairs)),
                                        compose=lambda *a: order.append(("compose",) + a))
        dump = types.SimpleNamespace(stdout=io.BytesIO(), wait=lambda: 0)
        with mock.patch.object(B.NeonPg, "rows", lambda pg, sql, db=None: []), \
                mock.patch.object(B.subprocess, "Popen", lambda *a, **k: dump), \
                mock.patch.object(B.subprocess, "run", lambda *a, **k: types.SimpleNamespace(stderr="", returncode=0)):
            st.neon_golden(types.SimpleNamespace(MAIN_PORT=55433), main)
        self.assertEqual(order, [("main", mf.DB, "VACUUM (FREEZE, ANALYZE)"), ("main", "CHECKPOINT"),
                                 ("settle", [(main, "tl-golden")]), ("compose", "stop", "compute1")])
        self.assertEqual(st.samples, ["neon_golden"])


class NeonSourceStop(unittest.TestCase):
    """What stopping a Neon source and removing a Neon copy undo."""

    def stage(self):
        st = B.StageB.__new__(B.StageB)
        st.calls, st.samples, st.live, st.fault = [], [], [], ""
        root = tempfile.mkdtemp(prefix="mf-stage-b-nstop.")
        self.addCleanup(shutil.rmtree, root)
        st.prof = types.SimpleNamespace(app_root=root, pg_root=root)
        st.server = types.SimpleNamespace(stop=lambda: st.calls.append("stop the stage's server"))
        st.neon = types.SimpleNamespace(drop=lambda f: st.calls.append(("neon drop", f)))
        st.bench = None
        for target, name, value in ((B, "netns_pids", lambda ns: []), (B, "remove_tree", lambda p: st.calls.append(("rm", p))),
                                    (B, "run", lambda *a, **k: types.SimpleNamespace(stdout="dropped 0\n", stderr="",
                                                                                      returncode=0)),
                                    (B, "netns", lambda *a, check=True: types.SimpleNamespace(stdout="dropped 0\n")),
                                    (B, "say", lambda msg: None)):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)
        return st

    def test_a_neon_source_stops_its_own_server_removes_its_folder_and_drops_its_branch(self):
        st = self.stage()
        src = B.Source("process", None, neon=True)
        src.srv = types.SimpleNamespace(stop=lambda: st.calls.append("stop its server"))
        src.live = "/data/app/x/nlive"
        closed = []
        src.nfork = types.SimpleNamespace(driver=types.SimpleNamespace(close=lambda: closed.append(1)))
        st.stop_source(src)
        self.assertEqual(st.calls, ["stop its server", ("rm", "/data/app/x/nlive"), ("neon drop", src.nfork)])
        self.assertEqual(closed, [1])

    def test_the_stages_own_source_is_left_to_the_stage(self):
        st = self.stage()
        src = B.Source("process")
        src.srv, src.live = st.server, "/data/app/x/live"
        st.stop_source(src)
        self.assertEqual(st.calls, [])

    def test_a_neon_copy_is_dropped_from_neon_and_never_from_the_bench(self):
        st = self.stage()
        fork = object()
        for method, want in ((B.NEON, [("neon drop", fork)]), ):
            c = B.Copy("cold", method, 1, 1)
            c.fork = fork
            st.live.append(c)
            st.remove_copy(c)
            self.assertEqual([x for x in st.calls if x[0] == "neon drop"], want)
            self.assertEqual(st.live, [])

    def test_a_second_source_server_stops_only_its_own_processes(self):
        stopped = []
        with mock.patch.object(mf.Server, "stop", lambda self: stopped.append("every process of the user")):
            for live, want in ((None, ["every process of the user"]), ("/data/app/x/nlive", [])):
                stopped.clear()
                srv = B.SourceServer.__new__(B.SourceServer)
                srv.init, srv.live = None, live
                proc, logf = srv.proc, srv.logf = mock.Mock(), mock.Mock()
                proc.poll.return_value = None
                srv.stop()
                self.assertEqual(stopped, want, live)
                if live:
                    self.assertEqual([c[0] for c in proc.method_calls], ["poll", "kill", "wait"])
                    self.assertEqual([c[0] for c in logf.method_calls], ["close"])
                    self.assertIsNone(srv.proc)


class MeasuredPool(unittest.TestCase):
    """The measured microVM path's pool of huge pages: how it is sized, reserved, refused
    and released, and what each copy's removal records of its place in it."""

    # -- sizing

    def test_a_copys_bound_is_its_servers_margin_over_the_most_seen_in_whole_pages_never_over_the_source(self):
        # the most seen of every copy of four quick runs, a retried write's copy too: fc
        # 394 MiB, 591 with its margin of 1.5, 592 in pages; fc_both 1416 MiB, 1770 at 1.25
        self.assertEqual(B.copy_bound_mib(768, B.COPY_HUGETLB_MAX_KIB["fc"], B.COPY_BOUND_MARGIN["fc"]), 592)
        self.assertEqual(B.copy_bound_mib(3107, B.COPY_HUGETLB_MAX_KIB["fc_both"], B.COPY_BOUND_MARGIN["fc_both"]),
                         1770)
        self.assertEqual(B.copy_bound_mib(768, 1024, 1.0), 2)          # 1 MiB: a whole page
        self.assertEqual(B.copy_bound_mib(768, 2048, 1.0), 2)          # 2 MiB: no more
        self.assertEqual(B.copy_bound_mib(3107, 4 * 2**20, 1.25), 3108)  # never over the source
        self.assertEqual(B.copy_bound_mib(3107, None, 1.25), 3108)       # unmeasured: the source's memory

    def test_the_pool_holds_the_source_and_every_live_copy_at_its_bound(self):
        self.assertEqual(B.pool_pages(768, 3, 592), (768 + 3 * 592) // 2)
        self.assertEqual(B.pool_pages(3107, 2, 3108), 3 * 3108 // 2)          # the source rounded up too
        self.assertEqual(B.pool_pages(768, 0, 592), 384)

    # -- reservation and refusal

    POOL = {k: 7 for k in B.POOL_STATE_UNREAD}   # what pool_state reads, stood in for

    def reserving(self, server="fc", gives=None, size=2048, dropped=True):
        """reserve_pool for 3 copies; gives is what each nr_hugepages write leaves in the
        pool (None: what is asked; a list: one per try). calls has each cache drop ("drop")
        and each pool size set, in order."""
        st = B.StageB.__new__(B.StageB)
        st.checks, st.samples = [], []
        st.copy_max_kib = dict(B.COPY_HUGETLB_MAX_KIB)
        calls = []
        gives = list(gives) if isinstance(gives, list) else gives

        def huge_pool(pages, proc="/proc"):
            calls.append(pages)
            if gives is None or not pages:
                return pages
            return gives.pop(0) if isinstance(gives, list) else gives
        src = B.Source(server, "mfbs1")
        with mock.patch.object(B, "huge_pool", huge_pool), mock.patch.object(B, "say", lambda m: None), \
                mock.patch.object(B.mf, "say", lambda m: None), \
                mock.patch.object(B, "drop_caches", lambda proc="/proc": calls.append("drop") or dropped), \
                mock.patch.object(B, "meminfo_available", lambda path="/proc/meminfo": 8958 * 2**20), \
                mock.patch.object(B, "pool_state", lambda source_pid, copy_pids, handler_pids=(): dict(self.POOL)), \
                mock.patch.object(B, "meminfo_value", lambda key: {"Hugepagesize": size}[key]):
            try:
                st.reserve_pool(src, 768 if server == "fc" else 3108, 3)
                short = False
            except B.PoolShort:
                short = True
        check = [c for c in st.checks if c["check"] == "huge_pool_reserved"]
        return src, calls, check, short

    def test_a_reserved_pool_leaves_the_copies_bound_on_the_source(self):
        src, calls, check, short = self.reserving()
        need = (768 + 3 * 592) // 2
        self.assertEqual((calls, short, src.bound_mib), (["drop", need], False, 592))
        self.assertEqual(check, [{"check": "huge_pool_reserved", "ok": True, "server": "fc", "needed": need,
                                  "reserved": need, "tries": 1, "cache_dropped": 1, "memavailable_mib": 8958,
                                  "size_kib": 2048, "mem_mib": 768, "copies": 3, "bound_mib": 592, **self.POOL}])

    def test_fc_boths_bound_is_its_most_seen_with_the_margin(self):
        src, calls, check, short = self.reserving("fc_both")
        self.assertEqual((src.bound_mib, check[0]["bound_mib"], calls), (1770, 1770, ["drop", (3108 + 3 * 1770) // 2]))

    def test_a_short_pool_is_tried_again_with_the_caches_dropped_until_it_is_whole(self):
        # The quick run of 2026-11-28 got 1639 of 4665 pages at one try after the fc group.
        need = (768 + 3 * 592) // 2
        src, calls, check, short = self.reserving(gives=[300, 700, need])
        self.assertEqual((short, src.bound_mib), (False, 592))
        self.assertEqual(calls, ["drop", need] * 3)
        self.assertEqual([(c["ok"], c["reserved"], c["tries"], c["cache_dropped"]) for c in check],
                         [(True, need, 3, 1)])

    def test_a_pool_still_short_after_its_tries_is_refused_by_its_check_and_released(self):
        # fewer pages than asked at every try, or a default huge page that is not 2 MiB
        # (none asked for, no cache dropped)
        need = (768 + 3 * 592) // 2
        for label, gives, size, asked, tries in (("short", 900, 2048, ["drop", need] * 3 + [0], 3),
                                                 ("1 GiB pages", None, 1048576, [0], 0)):
            with self.subTest(label):
                src, calls, check, short = self.reserving(gives=gives, size=size)
                self.assertTrue(short)
                self.assertEqual(calls, asked)
                self.assertIsNone(src.bound_mib)
                self.assertEqual([(c["ok"], c["needed"], c["reserved"], c["tries"]) for c in check],
                                 [(False, need, 900 if gives else 0, tries)])

    def test_a_drop_of_the_caches_that_could_not_be_written_is_recorded(self):
        src, calls, check, short = self.reserving(dropped=False)
        self.assertEqual((short, check[0]["cache_dropped"]), (False, 0))

    # -- the pool in this VM: its reservation, and who holds it

    MEMINFO = ("MemAvailable: 9175040 kB\nHugePages_Total: 810\nHugePages_Free: 196\nHugePages_Rsvd: 3\n"
               "HugePages_Surp: 0\nHugepagesize: 2048 kB\n")

    def pool_proc(self, procs, meminfo=MEMINFO):
        """A /proc with meminfo, procs and a folder that is not a process. procs is {pid:
        the Private_Hugetlb KiB of one anonymous mapping, None for a process whose smaps
        cannot be read, or {"private": KiB, "shared": {inode: Shared_Hugetlb KiB}, "comm":
        its name}}; each smaps also has a mapping of no hugetlb memory. A mapping with
        hugetlb KiB, and every shared one (hugetlbfs, with a page in or not), is flagged ht."""
        root = tempfile.mkdtemp(prefix="mf-stage-b-poolproc.")
        self.addCleanup(shutil.rmtree, root)
        os.makedirs(os.path.join(root, "sys", "vm"))
        os.makedirs(os.path.join(root, "self"))
        if meminfo is not None:
            with open(os.path.join(root, "meminfo"), "w") as f:
                f.write(meminfo)

        def mapping(start, inode, private, shared):
            return (f"{start:x}-{start + 0x200000:x} rw-{'s' if inode else 'p'} 00000000 00:{10 if inode else 0} "
                    f"{inode}" + (" /anon_hugepage (deleted)\n" if inode else "\n")
                    + f"Size:               2048 kB\nRss:                   0 kB\nShared_Hugetlb:    {shared} kB\n"
                    f"Private_Hugetlb:   {private} kB\nVmFlags: rd wr{' sh' if inode else ''}"
                    + (" ht\n" if inode or private else "\n"))
        for pid, spec in procs.items():
            os.makedirs(os.path.join(root, str(pid)))
            if spec is None:
                continue
            spec = spec if isinstance(spec, dict) else {"private": spec}
            text = mapping(0x400000, 0, 0, 0) + mapping(0x7f0000000000, 0, spec.get("private", 0), 0)
            for k, (inode, kib) in enumerate(spec.get("shared", {}).items()):
                text += mapping(0x7f1000000000 + k * 0x1000000, inode, 0, kib)
            with open(os.path.join(root, str(pid), "smaps"), "w") as f:
                f.write(text)
            with open(os.path.join(root, str(pid), "comm"), "w") as f:
                f.write(spec.get("comm", "x") + "\n")
        return root

    def test_the_pool_is_read_by_who_holds_it_and_what_none_of_them_does(self):
        # in use: (810 - 196) x 2048 KiB. The source 768 MiB; a copy, which shares 2 pages with
        # its handler; two PostgreSQL processes sharing 10 pages; another holding 1. Counted once
        # each, 46 pages are mapped by no process; counting what is shared in each that maps
        # it (as HugetlbPages does), the handler's as its copy's, 36 are.
        root = self.pool_proc({4000: 786432, 4100: {"private": 350208, "shared": {9: 4096}},
                               4200: {"shared": {9: 4096}}, 77: {"shared": {5: 20480}, "comm": "postgres"},
                               78: {"shared": {5: 20480}, "comm": "postgres"}, 79: None, 80: 2048, 81: 0})
        self.assertEqual(B.pool_state(4000, [4100], [4200], proc=root), {
            "pool_total": 810, "pool_free": 196, "pool_rsvd": 3, "pool_surp": 0, "source_hugetlb_kib": 786432,
            "copies_hugetlb_kib": 354304, "handler_hugetlb_kib": 4096, "others_hugetlb_kib": 43008,
            "others_postgres_kib": 40960, "shared_counted_twice_kib": 4096 + 20480, "unexplained_kib": 36 * 2048,
            "unexplained_distinct_kib": 46 * 2048})

    def test_pages_a_server_s_processes_share_count_once_in_the_distinct_reading(self):
        # The quick run of 2026-11-28 read negative unexplained_kib: the shared memory every
        # PostgreSQL process maps is counted in each of them by the sum of each process's.
        root = self.pool_proc({4000: 786432, 77: {"shared": {5: 20480}, "comm": "postgres"},
                               78: {"shared": {5: 20480}, "comm": "postgres"},
                               79: {"shared": {5: 20480}, "comm": "postgres"}},
                              meminfo="HugePages_Total: 394\nHugePages_Free: 0\nHugePages_Rsvd: 0\n"
                                      "HugePages_Surp: 0\nHugepagesize: 2048 kB\n")
        state = B.pool_state(4000, [], proc=root)
        self.assertEqual((state["unexplained_kib"], state["unexplained_distinct_kib"], state["shared_counted_twice_kib"]),
                         (-2 * 20480, 0, 2 * 20480))

    def test_a_database_server_that_holds_or_maps_hugetlb_fails_db_no_hugetlb(self):
        # A later quick run of 2026-11-28 found 70-78 MiB in use by no process for each running copy
        # server, which huge_pages=try had put on the pool; every server stage B starts now
        # has it off, and this check finds one that still maps it. Firecracker's pages
        # (4000) are no database server's.
        quiet = {4000: 786432, 77: {"comm": "postgres"}, 78: {"comm": "postgres"}}
        for label, procs, want in (
                ("none on huge pages", quiet, (True, 2, 0, 0)),
                ("a server's shared memory, counted once", {**quiet, 79: {"shared": {5: 20480}, "comm": "postgres"},
                                                            80: {"shared": {5: 20480}, "comm": "postgres"}},
                 (False, 4, 20480, 1)),
                ("a mapping with no page in yet", {**quiet, 79: {"shared": {5: 0}, "comm": "postgres"}}, (False, 3, 0, 1)),
                ("private pages", {**quiet, 79: {"private": 2048, "comm": "postgres"}}, (False, 3, 2048, 1))):
            with self.subTest(label):
                ok, facts = B.db_hugetlb_facts(0, True, proc=self.pool_proc(procs))
                self.assertEqual((ok, facts["postgres_processes"], facts["postgres_hugetlb_kib"],
                                  facts["postgres_hugetlb_areas"], facts["postgres_unread"]), (*want, 0))
        # a backend that ended between the listing and its smaps is counted, not failed on,
        # up to half of them; more than half unread fails, too little being read
        root = self.pool_proc(quiet)
        os.unlink(os.path.join(root, "78", "smaps"))
        ok, facts = B.db_hugetlb_facts(0, True, proc=root)
        self.assertEqual((ok, facts["postgres_processes"], facts["postgres_unread"]), (True, 2, 1))
        os.unlink(os.path.join(root, "77", "smaps"))
        ok, facts = B.db_hugetlb_facts(0, True, proc=root)
        self.assertEqual((ok, facts["postgres_processes"], facts["postgres_unread"], facts["postgres_hugetlb_kib"]),
                         (False, 2, 2, 0))

    def test_no_server_where_one_is_expected_or_a_setting_not_off_fails_db_no_hugetlb(self):
        # A listing that found no PostgreSQL process says nothing of a server that runs;
        # fc_both's server is in its microVM, so none is expected here, and its setting,
        # like every other server's, must read off (0), not try, on or unread.
        quiet = {4000: 786432, 77: {"comm": "postgres"}}
        for label, procs, setting, expected, ok in (
                ("a server, off", quiet, 0, True, True),
                ("no server where one is expected", {4000: 786432}, 0, True, False),
                ("no server where none is (fc_both's)", {4000: 786432}, 0, False, True),
                ("try", quiet, 1, True, False), ("on", quiet, 2, True, False), ("unread", quiet, -1, True, False),
                ("fc_both's server on try", {4000: 786432}, 1, False, False)):
            with self.subTest(label):
                got, facts = B.db_hugetlb_facts(setting, expected, proc=self.pool_proc(procs))
                self.assertEqual((got, facts["huge_pages_setting"], facts["server_expected"]), (ok, setting, int(expected)))

    def test_a_huge_pages_setting_that_cannot_be_read_is_recorded_as_unread_not_raised(self):
        # A source's or copy's sample is written after the read: a server that does not
        # answer leaves -1 there, as a failed psql of each kind of handle raises it.
        for error in (B.DbUnread("psql did not end in time"), RuntimeError("psql failed"), OSError("no psql")):
            with self.subTest(error=type(error).__name__):
                def rows(sql, db=None):
                    raise error
                self.assertEqual(B.huge_pages_setting(types.SimpleNamespace(rows=rows)), -1)
        self.assertEqual(B.huge_pages_setting(types.SimpleNamespace(rows=lambda sql, db=None: [])), -1)

    def test_a_pool_reading_counts_no_source_as_none_and_leaves_unexplained_unread_when_a_holder_is(self):
        root = self.pool_proc({4100: 354304, 4300: None})
        none = B.pool_state(None, [], proc=root)
        self.assertEqual([none[k] for k in ("source_hugetlb_kib", "copies_hugetlb_kib", "handler_hugetlb_kib",
                                            "others_hugetlb_kib", "unexplained_kib", "unexplained_distinct_kib")],
                         [0, 0, 0, 354304, 614 * 2048 - 354304, 614 * 2048 - 354304])
        for label, source, copies, handlers, key in (
                ("the source gone", 4000, [4100], [], "source_hugetlb_kib"),
                ("a copy gone", None, [4200], [], "copies_hugetlb_kib"),
                ("a copy's smaps unread", None, [4300], [], "copies_hugetlb_kib"),
                ("a handler gone", None, [4100], [4200], "handler_hugetlb_kib")):
            with self.subTest(label):
                state = B.pool_state(source, copies, handlers, proc=root)
                self.assertEqual((state[key], state["unexplained_kib"], state["unexplained_distinct_kib"]), (-1, -1, -1))
        unread = B.pool_state(None, [], proc=self.pool_proc({}, meminfo=None))
        self.assertEqual((unread["pool_total"], unread["pool_free"], unread["unexplained_kib"]), (-1, -1, -1))

    def test_the_pool_is_filled_in_this_vm_with_the_caches_dropped_before_each_try(self):
        root = self.pool_proc({})   # its meminfo says 810 pages, whatever is asked
        syncs = []
        with mock.patch.object(B.os, "sync", lambda: syncs.append(1)):
            short = B.fill_pool(1152, proc=root)
            whole = B.fill_pool(810, proc=root)
        self.assertEqual(short, {"reserved": 810, "tries": B.POOL_TRIES, "cache_dropped": 1, "memavailable_mib": 8960})
        self.assertEqual((whole["tries"], len(syncs)), (1, B.POOL_TRIES + 1))
        for name, want in (("drop_caches", "3"), ("compact_memory", "1"), ("nr_hugepages", "810")):
            with open(os.path.join(root, "sys", "vm", name)) as f:
                self.assertEqual(f.read(), want)
        # a drop that cannot be written is recorded, and the pool still set
        os.unlink(os.path.join(root, "sys", "vm", "drop_caches"))
        os.makedirs(os.path.join(root, "sys", "vm", "drop_caches"))
        with mock.patch.object(B.os, "sync", lambda: None):
            self.assertEqual(B.fill_pool(810, proc=root)["cache_dropped"], 0)

    def test_a_measured_source_reserves_its_pool_on_its_rounded_memory_before_it_boots(self):
        st = B.StageB.__new__(B.StageB)
        st.local_buffers, st.private = 2**20, "/data/private/x"
        events = []
        st.open_source_ns = lambda src: events.append("ns")
        st.build_source_drives = lambda server, folder: 3 * 2**30 + 2**20
        st.reserve_pool = lambda src, mem, copies: events.append(("pool", mem, copies))

        class Booted(Exception):
            pass

        def source_vm(src, config, console):
            events.append(("vm", config["machine-config"]))
            raise Booted()
        st.source_vm = source_vm
        src = B.Source("fc_both", "mfbs2")
        root = tempfile.mkdtemp(prefix="mf-stage-b-pool.")
        self.addCleanup(shutil.rmtree, root)
        src.dir = os.path.join(root, "fcsrc2")
        vcpus, mem = B.fc_machine("fc_both", st.local_buffers, 3 * 2**30 + 2**20)
        rounded = B.mib_2m(mem)
        with mock.patch.object(B, "remove_tree", lambda p: None), self.assertRaises(Booted):
            st.start_microvm_source(src, pool_copies=3)
        self.assertEqual(events[:2], ["ns", ("pool", rounded, 3)])
        machine = events[2][1]
        self.assertEqual((machine["mem_size_mib"], machine["huge_pages"]), (rounded, "2M"))
        self.assertEqual(rounded % 2, 0)

    # -- release

    def test_stopping_a_measured_source_releases_its_pool_and_no_other_source_does(self):
        # and records, once, what the pool holds after its release (pages no source holds)
        released = []
        st = B.StageB.__new__(B.StageB)
        st.server, st.neon = None, None
        read = []
        with mock.patch.object(B, "huge_pool", lambda pages: released.append(pages) or 0), \
                mock.patch.object(B, "netns_pids", lambda ns: []), mock.patch.object(B, "remove_tree", lambda p: None), \
                mock.patch.object(B, "pool_state", lambda s, c, h=(): read.append((s, c)) or {"pool_total": 47}), \
                mock.patch.object(B, "run", lambda *a, **k: None):
            for bound, want, samples in ((426, [0], [{"kind": "pool", "server": "fc", "at": "stopped", "pool_total": 47}]),
                                         (None, [], [])):
                with self.subTest(bound=bound):
                    released.clear()
                    st.samples = []
                    src = B.Source("fc", "mfbs1")
                    src.bound_mib = bound
                    st.stop_source(src)
                    self.assertEqual((released, src.bound_mib, st.samples), (want, None, samples))
                    st.stop_source(src)   # stopped twice (a group's end, then the run's): released once
                    self.assertEqual((released, st.samples), (want, samples))
        self.assertEqual(read, [(None, [])])

    # -- each copy's place in the pool

    def removing(self, fc_rc=None, handler_rc=None, hugetlb_kib=300000, free=500, server=None, measured=True):
        """remove_copy of fc_both's copy 3 (its Firecracker 4100) of a source whose
        Firecracker is 4000, holding a pool when measured (its handler is 4200);
        st.pool_reads has each pool_state call's (source pid, copy pids, handler pids)."""
        st = B.StageB.__new__(B.StageB)
        st.checks, st.samples, st.live, st.fault = [], [], [], ""
        src = B.Source("fc_both", "mfbs2")
        src.vm, src.bound_mib = types.SimpleNamespace(pid=4000), 3108 if measured else None
        st.sources, st.pool_reads = {"fc_both": src}, []
        root = tempfile.mkdtemp(prefix="mf-stage-b-inpool.")
        self.addCleanup(shutil.rmtree, root)
        st.prof = types.SimpleNamespace(app_root=root, pg_root=root)
        events = []

        class Proc:
            def __init__(p, name, rc, pid):
                p.name, p.rc, p.pid = name, rc, pid

            def poll(p):
                return p.rc

            def kill(p):
                events.append(("kill", p.name))
                p.rc = -9

            def wait(p):
                events.append(("wait", p.name))
                return p.rc
        c = B.Copy("fc_both", B.IN_VM, 2, 3)
        c.server = B.MicroVM(c.ns, root, os.path.join(root, "copy3.sock"), os.devnull)
        if server != "unstarted":
            c.server.proc = Proc("firecracker", fc_rc, 4100)
        c.handler, c.bound_kib = Proc("handler", handler_rc, 4200), 426 * 1024
        st.live.append(c)
        sock = os.path.join(root, "fc", "copy3.uffd")
        os.makedirs(os.path.dirname(sock))
        open(sock, "w").close()
        mem = {4100: {**B.PROC_MEMORY_UNREAD, "hugetlb_kib": hugetlb_kib}}
        for target, name, value in (
                (B, "proc_memory", lambda pid: events.append(("read", pid)) or mem.get(pid, B.PROC_MEMORY_UNREAD)),
                (B, "pool_state", lambda s, cp, h: st.pool_reads.append((s, list(cp), list(h)))
                 or {"pool_total": 810, "pool_free": free}),
                (B, "FC_RUN", os.path.join(root, "fc")),
                (B, "netns_pids", lambda ns: []), (B, "remove_tree", lambda p: None),
                (B, "netns", lambda *a, check=True: types.SimpleNamespace(stdout="dropped 0\n")),
                (B, "run", lambda *a, **k: None), (B, "say", lambda m: None), (B.mf, "say", lambda m: None)):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)
        st.remove_copy(c)
        return st, c, events, sock

    def in_pool(self, st):
        return [c for c in st.checks if c["check"] == "copy_in_pool"]

    def test_a_copy_within_its_bound_passes_and_is_read_before_it_is_stopped(self):
        st, c, events, sock = self.removing()
        self.assertEqual(self.in_pool(st), [{
            "check": "copy_in_pool", "ok": True, "server": "fc_both", "method": B.IN_VM, "rep": 2, "copy": 3,
            "hugetlb_kib": 300000, "bound_kib": 436224, "fc_running": 1, "fc_signal": 0, "fc_exit": -1,
            "handler_running": 1, "handler_signal": 0, "handler_exit": -1, "pool_total": 810, "pool_free": 500}])
        self.assertLess(events.index(("read", 4100)), events.index(("kill", "firecracker")))
        # the handler stopped and reaped after its Firecracker, its socket removed
        self.assertEqual(events[-2:], [("kill", "handler"), ("wait", "handler")])
        self.assertFalse(os.path.exists(sock))
        self.assertEqual((c.handler, st.live), (None, []))

    def test_the_pool_is_read_with_the_copy_running_and_again_once_it_is_gone(self):
        # The quick run of 2026-11-28 left 47 pages that neither the source nor a live copy
        # was known to hold: each reading names the source's and the running copies' Firecrackers,
        # and their running handlers.
        st, c, events, sock = self.removing()
        self.assertEqual(st.pool_reads, [(4000, [4100], [4200]), (4000, [], [])])
        self.assertEqual(st.samples[-1], {"kind": "pool", "server": "fc_both", "method": B.IN_VM, "rep": 2,
                                          "copy": 3, "at": "removed", "pool_total": 810, "pool_free": 500})

    def test_a_copy_of_a_source_without_a_pool_records_no_pool(self):
        st, c, events, sock = self.removing(measured=False)
        self.assertEqual(([s["kind"] for s in st.samples], st.pool_reads), (["copy_end"], [(4000, [4100], [4200])]))

    def test_a_copy_over_its_bound_is_recorded_failed_and_the_copy_still_removed(self):
        st, c, events, sock = self.removing(hugetlb_kib=436226)
        self.assertEqual([(x["ok"], x["hugetlb_kib"], x["fc_running"]) for x in self.in_pool(st)],
                         [(False, 436226, 1)])
        self.assertEqual(st.live, [])
        self.assertEqual([s["kind"] for s in st.samples], ["copy_end", "pool"])

    def test_a_copy_its_pool_could_not_serve_is_recorded_failed_by_how_it_ended(self):
        # The handler's UFFDIO_COPY failing for want of a pool page: it panics and its hook
        # kills Firecracker, whose pages are back in the pool by the check (seen in a run);
        # SIGBUS on memory mapped without reserve; Firecracker's own exit when KVM's fault
        # failed; the handler's exit alone
        for label, kw, want in (
                ("handler panicked and killed Firecracker", {"fc_rc": -9, "handler_rc": 101, "hugetlb_kib": -1, "free": 196},
                 {"fc_running": 0, "fc_signal": 9, "fc_exit": -1, "handler_running": 0, "handler_exit": 101}),
                ("SIGBUS", {"fc_rc": -7, "hugetlb_kib": -1, "free": 0}, {"fc_running": 0, "fc_signal": 7, "fc_exit": -1}),
                ("Firecracker exited", {"fc_rc": 1, "hugetlb_kib": -1}, {"fc_running": 0, "fc_signal": 0, "fc_exit": 1}),
                ("handler exited", {"handler_rc": 101, "free": 0},
                 {"fc_running": 1, "handler_running": 0, "handler_exit": 101})):
            with self.subTest(label):
                st, c, events, sock = self.removing(**kw)
                rec = self.in_pool(st)
                self.assertEqual([x["ok"] for x in rec], [False])
                self.assertEqual({k: rec[0][k] for k in want}, want)
                self.assertEqual(rec[0]["pool_free"], kw.get("free", 500))
                # a Firecracker or handler that ended holds nothing, so it is not read as a copy's
                self.assertEqual(st.pool_reads[0], (4000, [4100] if kw.get("fc_rc") is None else [],
                                                    [4200] if kw.get("handler_rc") is None else []))
                self.assertEqual(st.live, [])
                self.assertFalse(os.path.exists(sock))

    def test_a_copy_whose_firecracker_never_started_has_no_place_in_the_pool_to_check(self):
        st, c, events, sock = self.removing(server="unstarted")
        self.assertEqual(self.in_pool(st), [])
        self.assertEqual(events[-2:], [("kill", "handler"), ("wait", "handler")])
        self.assertEqual(st.live, [])

    def test_the_facts_of_a_copys_place_are_numbers_with_every_key_always_there(self):
        pool = dict(B.POOL_STATE_UNREAD)
        keys = set(B.copy_pool_facts(0, 0, None, None, pool)[1])
        for args in ((-1, 10, -7, 0), (5, 10, 0, -9), (11, 10, None, None)):
            ok, facts = B.copy_pool_facts(*args, pool)
            self.assertEqual(set(facts), keys, args)
            self.assertFalse(ok, args)
            self.assertTrue(all(isinstance(v, int) for v in facts.values()), args)
        self.assertTrue(B.copy_pool_facts(10, 10, None, None, pool)[0])
        # an unread pool has every key, as a read one does
        self.assertEqual(set(B.pool_state(None, [], proc=self.pool_proc({}, meminfo=None))), set(pool))


class Small(unittest.TestCase):
    def test_exclusive_bytes_are_summed_over_paths(self):
        out = ("     Total   Exclusive  Set shared  Filename\n"
               "  10000000      4096     9995904  /data/app/x/copy1\n"
               "   2000000      8192           -  /data/pg/x/copy1\n")
        self.assertEqual(B.parse_fi_du(out), 12288)
        self.assertEqual(B.parse_fi_du(out, 0), 12000000)

    def test_each_repetition_starts_with_the_next_pair(self):
        firsts = [B.rotated(B.PAIRS, rep)[0] for rep in range(1, len(B.PAIRS) + 2)]
        self.assertEqual(firsts, list(B.PAIRS) + [B.PAIRS[0]])
        for rep in range(1, 8):
            self.assertEqual(sorted(B.rotated(B.PAIRS, rep)), sorted(B.PAIRS))

    def test_every_process_and_fc_server_meets_every_database_method_and_fc_both_holds_its_own(self):
        self.assertEqual(len(set(B.PAIRS)), len(B.PAIRS))
        self.assertEqual(set(B.PAIRS), {(sv, m) for sv in ("cold", "criu", "fc") for m in B.METHODS}
                         | {("fc_both", B.IN_VM)} | {(sv, B.NEON) for sv in ("cold", "criu", "fc")})
        self.assertEqual(len(B.PAIRS), 22)
        self.assertEqual(B.PAIRS[-3:], tuple((sv, B.NEON) for sv in B.NEON_SERVERS))
        self.assertEqual({sv for sv, _ in B.PAIRS}, set(B.SERVERS))

    def test_a_servers_environment_names_its_database(self):
        prof = types.SimpleNamespace(app_root="/data/app/x", run_home="/data/run/x/home", run_tmp="/data/run/x/tmp",
                                     p={"start": {"env": {"DATABASE_URL": "{DATABASE_URL}"}}})
        self.assertTrue(B.server_env(prof, {"db_password": "pw"}, db="copy2")["DATABASE_URL"].endswith("/copy2"))
        self.assertTrue(B.server_env(prof, {})["DATABASE_URL"].endswith(f"/{mf.DB}"))
        # Its home is the run-time one, outside the install.
        self.assertEqual(B.server_env(prof, {})["HOME"], "/data/run/x/home")


def run_filter(prog, arch, nr):
    """The action a classic BPF seccomp program returns for a call nr on arch."""
    acc, pc = 0, 0
    while True:
        code, jt, jf, k = prog[pc]
        if code == nouring.LD_W_ABS:
            acc = {nouring.OFF_NR: nr, nouring.OFF_ARCH: arch}[k]
            pc += 1
        elif code == nouring.JEQ_K:
            pc += 1 + (jt if acc == k else jf)
        elif code == nouring.RET_K:
            return k
        else:
            raise AssertionError(f"instruction {code:#x} not interpreted")


class NoUring(unittest.TestCase):
    """Every server of stage B runs under nouring.py, whose filter refuses io_uring_setup
    alone, so that CRIU can dump the server."""
    PROF = types.SimpleNamespace(app_root="/data/app/x", run_home="/data/run/x/home", run_tmp="/data/run/x/tmp",
                                 p={"start": {"command": "node server.js", "env": {"PGHOST": "{PGHOST}"}}})
    ENOSYS = nouring.RET_ERRNO | errno.ENOSYS

    def test_io_uring_setup_alone_is_refused_with_enosys(self):
        prog = nouring.program()
        for arch in (nouring.AUDIT_ARCH_AARCH64, nouring.AUDIT_ARCH_X86_64):
            self.assertEqual(run_filter(prog, arch, nouring.NR_IO_URING_SETUP), self.ENOSYS)
            for nr in (0, 63, 64, 220, 221, 424, 426, 427):  # read, write, clone, execve, io_uring_enter, ...
                self.assertEqual(run_filter(prog, arch, nr), nouring.RET_ALLOW)
        self.assertEqual(run_filter(prog, 0x40000028, nouring.NR_IO_URING_SETUP), nouring.RET_ALLOW)
        self.assertEqual(len(prog), 7)
        self.assertTrue(all(0 <= jt < 256 and 0 <= jf < 256 for _, jt, jf, _ in prog))

    def wrapped(self, argv, here=B.HERE):
        """argv runs nouring.py, then SERVER_INIT, then the start command as the app's user."""
        i = argv.index(f"{here}/nouring.py")
        n = len(B.SERVER_INIT)
        self.assertEqual(argv[i - 2:i], [sys.executable, "-I"])
        self.assertEqual(argv[i + 1:i + 1 + n], B.SERVER_INIT)
        self.assertEqual(argv[i + 1 + n:i + 3 + n], ["setpriv", f"--reuid={B.APP_USER}"])
        self.assertEqual(argv[-1], "node server.js")

    def test_a_servers_first_process_runs_the_app_and_ends_with_it(self):
        # The shell stays as the app's parent (a shell that executed the command in its
        # place would leave no root process for CRIU), passes the arguments unchanged and
        # ends with the app's exit status.
        prog = B.SERVER_INIT
        p = subprocess.Popen([*prog, "sh", "-c", 'echo "$PPID"; exit 7'], stdout=subprocess.PIPE, text=True)
        out, _ = p.communicate()
        self.assertEqual((p.returncode, out), (7, f"{p.pid}\n"))
        r = subprocess.run([*prog, "echo", "a b"], capture_output=True, text=True)
        self.assertEqual((r.returncode, r.stdout), (0, "a b\n"))

    def test_the_source_and_a_cold_copy_start_the_same_way(self):
        with mock.patch.object(B.subprocess, "Popen") as popen, mock.patch("builtins.open", mock.mock_open()):
            src = B.SourceServer.__new__(B.SourceServer)
            src.prof, src.sec, src.logpath = self.PROF, {}, "/dev/null"
            src.start()
            B.CopyServer(self.PROF, {}, "/data/app/x/copy1", "copy1", "/dev/null").start()
        source_argv, copy_argv = (c.args[0] for c in popen.call_args_list)
        # No --kill-child: its parent-death signal would be dumped with the first process and
        # kill the restored copy as soon as CRIU exits.
        self.assertEqual(source_argv[:5], ["unshare", "--pid", "--fork", "--", "setsid"])
        self.assertEqual(source_argv[5:], copy_argv)
        self.wrapped(copy_argv)

    def test_the_sources_stop_kills_its_namespaces_first_process_then_the_rest(self):
        events = []
        src = B.SourceServer.__new__(B.SourceServer)
        src.init = 4242
        with mock.patch.object(B.os, "kill", side_effect=lambda pid, sig: events.append(("kill", pid, sig))), \
                mock.patch.object(B.mf.Server, "stop", lambda self: events.append(("rest",))):
            src.stop()
            self.assertEqual(events, [("kill", 4242, B.signal.SIGKILL), ("rest",)])
            events.clear()
            src.init = None
            src.stop()
            self.assertEqual(events, [("rest",)])
        with mock.patch.object(B.os, "kill", side_effect=ProcessLookupError), \
                mock.patch.object(B.mf.Server, "stop", lambda self: events.append(("rest",))):
            src.init = 4242
            src.stop()
        self.assertEqual(events, [("rest",), ("rest",)])

    @staticmethod
    def fake_proc(procs, setting="0"):
        """A /proc with procs as {pid: (seccomp mode, [fd link, ...], uids, parent)} (uids
        and parent optional: "0 0 0 0" and 1) and the setting."""
        root = tempfile.mkdtemp(prefix="mf-proc.")
        for pid, (mode, links, *rest) in procs.items():
            uids, ppid = (rest + ["0 0 0 0", 1][len(rest):])[:2]
            os.makedirs(f"{root}/{pid}/fd")
            with open(f"{root}/{pid}/status", "w") as f:
                f.write(f"Name:\tnode\nUid:\t{uids.replace(' ', chr(9))}\nNoNewPrivs:\t1\n"
                        f"Seccomp:\t{mode}\nSeccomp_filters:\t1\n")
            with open(f"{root}/{pid}/stat", "w") as f:
                f.write(f"{pid} (a b) S {ppid} {pid} {pid} 0\n")
            for fd, link in enumerate(links):
                os.symlink(link, f"{root}/{pid}/fd/{fd}")
        if setting is not None:
            os.makedirs(f"{root}/sys/kernel")
            with open(f"{root}/sys/kernel/io_uring_disabled", "w") as f:
                f.write(setting + "\n")
        return root

    def test_a_report_counts_filtered_processes_and_held_io_urings(self):
        ring, sock = nouring.IO_URING_LINK, "socket:[123]"
        root = self.fake_proc({10: ("2", [sock, "anon_inode:[eventpoll]"]), 11: ("2", []), 12: ("0", [sock, ring]),
                               13: ("2", [ring, ring]), 14: ("1", [])})
        facts = nouring.report([10, 11, 12, 13, 14, 99], 1000, proc=root)
        self.assertEqual({k: facts[k] for k in ("processes", "filtered", "io_uring", "disabled")},
                         {"processes": 5, "filtered": 3, "io_uring": 3, "disabled": "0"})
        self.assertEqual(nouring.report([], 1000, proc=self.fake_proc({}, setting=None))["disabled"], "absent")
        self.assertEqual(nouring.kernel_setting(self.fake_proc({}, setting="2")), "2")

    def test_a_report_counts_processes_by_user_with_all_four_ids(self):
        root = self.fake_proc({1: ("2", [], "0 0 0 0"), 2: ("2", [], "1000 1000 1000 1000"),
                               3: ("2", [], "1000 1000 1000 1000"), 4: ("2", [], "1000 0 1000 1000"),
                               5: ("2", [], "0 1000 0 0"), 6: ("2", [], "1001 1001 1001 1001")})
        facts = nouring.report([1, 2, 3, 4, 5, 6], 1000, proc=root)
        self.assertEqual((facts["root"], facts["user"], facts["other"]), (1, 2, 3))

    def test_a_tree_is_a_process_and_its_descendants(self):
        root = self.fake_proc({1: ("0", []), 5: ("2", [], "0 0 0 0", 1), 6: ("2", [], "0 0 0 0", 5),
                               7: ("2", [], "0 0 0 0", 6), 8: ("2", [], "0 0 0 0", 5), 9: ("2", [], "0 0 0 0", 1)})
        self.assertEqual(nouring.tree(5, proc=root), [5, 6, 7, 8])
        self.assertEqual(nouring.tree(9, proc=root), [9])
        self.assertEqual(nouring.tree(1, proc=root), [1, 5, 6, 7, 8, 9])

    def test_the_report_command_reports_the_tree_of_its_pid_as_its_user(self):
        root = self.fake_proc({1: ("0", []), 5: ("2", [], "0 0 0 0", 1), 6: ("2", [], "0 0 0 0", 5),
                               9: ("0", [], "0 0 0 0", 1)})
        calls = []
        with mock.patch.object(nouring, "tree", side_effect=lambda pid: calls.append(pid) or [5, 6]), \
                mock.patch.object(nouring, "report", side_effect=lambda pids, uid: calls.append((pids, uid)) or
                                  {k: 0 for k in nouring.REPORT_KEYS}), \
                mock.patch.object(nouring.pwd, "getpwnam", return_value=types.SimpleNamespace(pw_uid=1000)), \
                mock.patch("sys.stdout", new_callable=io.StringIO) as out:
            self.assertEqual(nouring.main(["nouring.py", "--report", "mfapp", "5"]), 0)
        self.assertEqual(calls, [5, ([5, 6], 1000)])
        self.assertTrue(out.getvalue().startswith(nouring.REPORT_PREFIX + " "))
        self.assertEqual(nouring.tree(5, proc=root), [5, 6])
        for argv in (["nouring.py", "--report", "mfapp"], ["nouring.py", "--report", "mfapp", "x"]):
            with self.subTest(argv), mock.patch("sys.stderr", new_callable=io.StringIO):
                self.assertEqual(nouring.main(argv), 2)

    def test_without_the_user_no_process_counts_as_its_own(self):
        # A user that does not exist is no KeyError: the report command, stage B's
        # leftovers and its source checks count no process as that user's.
        def no_user(name):
            raise KeyError(name)
        root = self.fake_proc({1: ("0", []), 5: ("2", [], "1000 1000 1000 1000", 1)})
        real_report = nouring.report
        with mock.patch.object(nouring.pwd, "getpwnam", no_user), \
                mock.patch.object(nouring, "tree", lambda pid: [5]), \
                mock.patch.object(nouring, "report", lambda pids, uid: real_report(pids, uid, proc=root)), \
                mock.patch("sys.stdout", new_callable=io.StringIO) as out:
            self.assertEqual(nouring.main(["nouring.py", "--report", "mfapp", "5"]), 0)
        self.assertIn(" user=0 ", out.getvalue())
        self.assertIn(" other=1", out.getvalue())
        with mock.patch.object(B.pwd, "getpwnam", no_user):
            uid = B.app_uid()
        self.assertIsNone(uid)
        procs = [("python3", 1000, 7, 3, "server"), ("postgres", 1000, 8, 3, "postgres")]
        left = B.leftovers([], [], 0, procs, 8, uid, 3)
        self.assertEqual((left["outside_root_namespace"], left["app_processes_not_source"]), (0, 0))

    def test_a_source_passes_only_with_every_process_filtered_and_no_io_uring(self):
        good = {"processes": 3, "filtered": 3, "io_uring": 0, "disabled": "0"}
        self.assertEqual(B.io_uring_off({**good, "root": 1, "user": 2, "other": 0}), (True, good))
        for bad in ({"filtered": 2}, {"io_uring": 1}, {"processes": 0, "filtered": 0}):
            with self.subTest(bad):
                self.assertFalse(B.io_uring_off({**good, **bad})[0])
        ok, facts = B.io_uring_off(None)
        self.assertFalse(ok)
        self.assertEqual(facts["processes"], 0)

    def test_a_source_passes_only_with_its_first_process_alone_as_root(self):
        good = {"root": 1, "user": 2, "other": 0}
        self.assertEqual(B.app_user({"processes": 3, **good}), (True, good))
        for bad in ({"root": 0}, {"root": 2}, {"user": 0}, {"other": 1}):
            with self.subTest(bad):
                self.assertFalse(B.app_user({**good, **bad})[0])
        self.assertEqual(B.app_user(None), (False, {"root": -1, "user": -1, "other": -1}))

    def test_the_app_user_is_the_one_stage_a_runs_the_app_as(self):
        self.assertIn(f"--reuid={B.APP_USER}", mf.as_app_user("x"))

    def test_a_microvms_report_is_read_from_its_console(self):
        facts = {"processes": 4, "filtered": 4, "io_uring": 0, "disabled": "absent", "root": 1, "user": 3, "other": 0}
        line = nouring.report_line(facts)
        self.assertEqual(B.parse_io_uring_report(f"boot\n[ 1.2] x\n{line}\nmore\n"), facts)
        older = line.replace("io_uring=0", "io_uring=2")
        self.assertEqual(B.parse_io_uring_report(f"{older}\n{line}\n")["io_uring"], 0)
        for text in ("", "boot\n", f"{nouring.REPORT_PREFIX} processes=x\n", f"x {line}\n",
                     f"{line}\n{nouring.REPORT_PREFIX} processes=x\n",  # the latest report is unreadable
                     line.replace(" other=0", "") + "\n"):
            with self.subTest(text):
                self.assertIsNone(B.parse_io_uring_report(text))
        # A line that only contains the prefix is not a report.
        self.assertEqual(B.parse_io_uring_report(f"{line}\nx {older}\n")["io_uring"], 0)
        log = os.path.join(tempfile.mkdtemp(prefix="mf-console."), "fc.log")
        with open(log, "w") as f:
            f.write(f"boot\n{line}\n")
        vm = types.SimpleNamespace(console=log, alive=lambda: True)
        self.assertEqual(B.StageB.console_report(vm, wait_s=0)["processes"], 4)
        with open(log, "w") as f:
            f.write("boot\n")
        self.assertIsNone(B.StageB.console_report(vm, wait_s=0))

    def test_a_microvms_init_reports_on_its_server_once_the_application_listens(self):
        # fc-init.sh writes the report on the server's tree after the application's port
        # answers, and keeps the reporter alive, so that its end does not end the init's wait.
        with open(os.path.join(B.HERE, "fc-init.sh")) as f:
            init = f.read()
        body = init[init.index("argv=()"):]
        self.assertIn('env -i "${env[@]}" "${argv[@]}" &\nserver=$!\n', body)
        reporter = body[body.index("(\n"):body.index(") &\n", body.index("(\n"))]
        self.assertLess(reporter.index("/dev/tcp/127.0.0.1/3000"),
                        reporter.index('nouring.py" --report mfapp "$server"'))
        self.assertTrue(reporter.rstrip().endswith("exec sleep infinity"))

    def test_a_microvm_starts_it_from_its_configuration_drive(self):
        for server, db_host in (("fc", B.FC_HOST), ("fc_both", "127.0.0.1")):
            with self.subTest(server):
                files = B.fc_cfg_files(self.PROF, {}, server, "/data/app/x", 1)
                argv = files["argv"].split("\0")
                self.assertEqual(argv[-1], "")
                self.wrapped(argv[:-1], here=B.FC_CFG)
                env = dict(kv.split("=", 1) for kv in files["env"].split("\0") if kv)
                self.assertEqual(env["PGHOST"], db_host)
                # fc-init.sh makes the run-time home and temporary folder the environment
                # names.
                self.assertEqual((files["home"], files["tmp"]), (env["HOME"], env["TMPDIR"]))
                self.assertEqual((env["HOME"], env["TMPDIR"]), ("/data/run/x/home", "/data/run/x/tmp"))

    def test_a_microvms_init_starts_the_procstate_loop_in_a_quick_run_only(self):
        # The loop changes what each microVM's snapshot holds, so a full run leaves it out.
        # fc-init.sh's own lines run against stand-ins for python3 and sleep, with the
        # configuration drive's diagnostics as a stage of each mode writes it.
        with open(os.path.join(B.HERE, "fc-init.sh")) as f:
            init = f.read()
        part = init[init.index('if [[ $(cat "$cfg/diagnostics"'):init.index("wait -n")]
        root = tempfile.mkdtemp(prefix="mf-stage-b-init.")
        self.addCleanup(shutil.rmtree, root)
        bin_dir, cfg = os.path.join(root, "bin"), os.path.join(root, "cfg")
        os.makedirs(bin_dir)
        for name, body in (("python3", 'printf "%s\\n" "$*" >> "$MF_RAN"\n'), ("sleep", "exit 0\n")):
            with open(os.path.join(bin_dir, name), "w") as f:
                f.write("#!/bin/bash\n" + body)
            os.chmod(os.path.join(bin_dir, name), 0o755)

        def loops(diagnostics):
            shutil.rmtree(cfg, ignore_errors=True)
            os.makedirs(cfg)
            if diagnostics is not None:
                with open(os.path.join(cfg, "diagnostics"), "w") as f:
                    f.write(diagnostics)
            ran = os.path.join(root, "ran")
            with contextlib.suppress(FileNotFoundError):
                os.remove(ran)
            subprocess.run(["bash", "-c", f'cfg="$1"\n{part}wait', "init", cfg], check=True, timeout=30,
                           env={"PATH": f"{bin_dir}:/usr/bin:/bin", "MF_RAN": ran})
            with contextlib.suppress(FileNotFoundError), open(ran) as f:
                return f.read().splitlines()
            return []
        loop = [f"-I {cfg}/procstate.py --loop mfapp 5432 2"]
        for mode in B.MODES_B:
            with self.subTest(mode):
                st = B.StageB.__new__(B.StageB)
                st.prof, st.sec, st.mode = self.PROF, {}, mode
                for server in B.FC_SERVERS:
                    drive = st.cfg_drive_files(server, "/data/app/x")["diagnostics"]
                    self.assertEqual(loops(drive), loop if mode == "quick" else [])
        self.assertEqual(loops(None), [])   # a drive without the file: no loop


class MicroVMRules(unittest.TestCase):
    def test_reflinked_drives_on_btrfs_pass(self):
        ok, facts = B.reflinked("btrfs", 10_000_000, 4096)
        self.assertTrue(ok)
        self.assertEqual(facts, {"btrfs": 1, "drive_bytes": 10_000_000, "drive_exclusive_bytes": 4096})

    def test_a_full_copy_another_filesystem_or_no_data_fails(self):
        for label, args in (("a full copy", ("btrfs", 10_000_000, 10_000_000)),
                            ("a tenth exclusive", ("btrfs", 10_000_000, 1_000_000)),
                            ("not btrfs", ("ext4", 10_000_000, 0)),
                            ("no data", ("btrfs", 0, 0))):
            with self.subTest(label):
                self.assertFalse(B.reflinked(*args)[0])

    def test_a_copy_holds_its_own_drives_open(self):
        d = "/data/app/x/copy1"
        links = [f"{d}/rootfs.ext4", f"{d}/cfg.ext4", f"{d}/app.ext4", "/dev/kvm", "socket:[1]", f"{d}/vm.mem"]
        ok, facts = B.own_drives(links, d, B.FC_DRIVES["fc"])
        self.assertTrue(ok)
        self.assertEqual(facts, {"drives_open": 3, "drives_outside_copy": 0})
        self.assertTrue(B.own_drives([f"{d}/{n} (deleted)" for n in B.FC_DRIVES["fc"]], d, B.FC_DRIVES["fc"])[0])

    def test_a_drive_of_the_source_or_one_missing_fails(self):
        d, src = "/data/app/x/copy1", "/data/app/x/fcsrc1"
        for label, links in (("the source's drive", [f"{d}/rootfs.ext4", f"{d}/cfg.ext4", f"{src}/app.ext4"]),
                             ("a drive missing", [f"{d}/rootfs.ext4", f"{d}/cfg.ext4"]),
                             ("an extra drive", [f"{d}/{n}" for n in B.FC_DRIVES["fc_both"]]),
                             ("the source's drive beside its own", [f"{d}/{n}" for n in B.FC_DRIVES["fc"]]
                              + [f"{src}/rootfs.ext4"])):
            with self.subTest(label):
                self.assertFalse(B.own_drives(links, d, B.FC_DRIVES["fc"])[0])
        self.assertEqual(B.own_drives([f"{d}/rootfs.ext4", f"{src}/app.ext4"], d, ["rootfs.ext4"])[1],
                         {"drives_open": 2, "drives_outside_copy": 1})

    def test_a_microvms_database_connections_are_those_to_its_links_end(self):
        ss = ("0 0 172.16.0.1:5432 172.16.0.2:41000\n"
              "0 0 172.16.0.2:41000 172.16.0.1:5432\n"
              "0 0 127.0.0.1:3000 127.0.0.1:50000\n"
              "0 0 172.16.0.1:3080 172.16.0.2:41001\n"
              "short line\n")
        self.assertEqual(B.fc_db_pairs(ss), {("172.16.0.1:5432", "172.16.0.2:41000")})

    def test_backends_are_matched_by_the_client_port_of_the_local_end(self):
        rows = [["10", "41000"], ["11", "41002"], ["12", "-1"]]
        self.assertEqual(B.backends_of(rows, {("127.0.0.1:41002", "127.0.0.1:5432"), ("127.0.0.1:41000", "x")}), [10, 11])
        self.assertEqual(B.backends_of(rows, set()), [])

    def test_a_failed_step_names_its_tool_and_command(self):
        self.assertEqual(B.server_failure("criu", "dump"), ("CRIU's dump failed", B.SERVER_COMMANDS[("criu", "dump")]))
        for server in B.FC_SERVERS:
            self.assertEqual(B.server_failure(server, "snapshot"),
                             ("Firecracker's snapshot failed", B.SERVER_COMMANDS[("fc", "snapshot")]))

    def test_a_source_microVM_opens_its_drives_relative_to_its_folder_the_config_read_only(self):
        for server in B.FC_SERVERS:
            with self.subTest(server):
                cfg = B.fc_config(server, 3, 999)
                drives = cfg["drives"]
                self.assertEqual([d["path_on_host"] for d in drives], list(B.FC_DRIVES[server]))
                self.assertTrue(all("/" not in d["path_on_host"] for d in drives))
                self.assertEqual([d["drive_id"] for d in drives if d["is_root_device"]], ["rootfs"])
                self.assertEqual([d["drive_id"] for d in drives if d["is_read_only"]], ["cfg"])
                self.assertEqual(cfg["machine-config"], {"vcpu_count": 3, "mem_size_mib": 999})
                self.assertEqual(cfg["network-interfaces"][0]["host_dev_name"], "tap0")
        # The order of the drives is the order fc-init.sh reads them in: vdc the
        # application, vdd the database.
        self.assertEqual(B.FC_DRIVES["fc_both"][2:], ("app.ext4", "pg.ext4"))

    def test_fc_both_gets_the_app_microVMs_size_plus_what_the_process_arms_database_gets(self):
        # fc: the application's microVM alone, whatever the database's size.
        self.assertEqual(B.fc_machine("fc", 128 * 2**20, 5 * 2**30, cpus=8), (2, 768))
        # fc_both: 768 + the shared buffers + the data directory, each rounded up to a
        # MiB, on fc's 2 vCPUs.
        self.assertEqual(B.fc_machine("fc_both", 128 * 2**20, 1166 * 2**20 + 1, cpus=4), (2, 768 + 128 + 1167))
        self.assertEqual(B.fc_machine("fc_both", 128 * 2**20, 0, cpus=16)[0], 2)

    def test_a_microVM_source_leaves_two_of_the_VMs_CPUs_free(self):
        # With 2 of the VM's CPUs left free, the guests' steal fell (the real profile's
        # quick run 3; that run's source was still never ready, so the CPUs were not the
        # cause): no microVM takes more than the VM's CPUs less 2, and each gets at least 1.
        for server in B.FC_SERVERS:
            for cpus in range(1, 17):
                with self.subTest(server=server, cpus=cpus):
                    vcpus = B.fc_machine(server, 128 * 2**20, 2**30, cpus=cpus)[0]
                    self.assertEqual(vcpus, max(1, min(2, cpus - 2)))
                    if cpus > 2:
                        self.assertGreaterEqual(cpus - vcpus, 2)

    def test_a_tree_size_counts_each_file_rounded_up_to_a_block_and_every_entry(self):
        root = tempfile.mkdtemp(prefix="mf-tree.")
        self.addCleanup(shutil.rmtree, root)
        os.makedirs(f"{root}/d")
        for name, n in (("a", 1), ("d/b", 4097)):
            with open(f"{root}/{name}", "wb") as f:
                f.write(b"x" * n)
        size, entries = B.tree_size(root)
        self.assertEqual(entries, 3)
        self.assertGreaterEqual(size, 4096 + 8192)

    def test_a_sources_fingerprint_is_timed_on_its_own(self):
        clock = iter([10.0, 12.5])
        with mock.patch.object(B, "fingerprint", lambda pg: {"t": (1, 1, 1)}), \
                mock.patch.object(B.time, "monotonic", lambda: next(clock)):
            self.assertEqual(B.timed_fingerprint(object()), ({"t": (1, 1, 1)}, 2500))

    def test_a_Neon_compute_must_have_the_process_arms_shared_buffers(self):
        self.assertEqual(B.buffers_facts(128 * 2**20, 128 * 2**20), (True, {"neon_mib": 128, "local_mib": 128}))
        self.assertEqual(B.buffers_facts(2**20, 128 * 2**20), (False, {"neon_mib": 1, "local_mib": 128}))


# ---------------------------------------------------------------- the driver and slice 1's code

class FakeError(Exception):
    def __init__(self, msg, sqlstate=None):
        super().__init__(msg)
        self.sqlstate = sqlstate
        self.diag = types.SimpleNamespace(message_primary=msg, message_detail=None)


class FakeCursor:
    def __init__(self, row):
        self.row = row
        self.description = None if row is None else [("x",)]

    def fetchone(self):
        return self.row


class FakeConn:
    """A connection that records what it is sent and raises for statements given in
    `fails` (prefix: SQLSTATE)."""

    def __init__(self, log, fails, kwargs):
        self.log, self.fails, self.kwargs = log, fails, kwargs
        self.info = types.SimpleNamespace(server_version=160004)

    def execute(self, sql, params=None):
        self.log.append((self.kwargs.get("host"), self.kwargs.get("user"), self.kwargs.get("dbname"), sql))
        for prefix, state in self.fails.items():
            if sql.startswith(prefix):
                raise FakeError("refused", state)
        return FakeCursor((16384,) if "pg_database" in sql else (1,))

    def close(self):
        pass

    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


class DriverRules(unittest.TestCase):
    def setUp(self):
        self.log = []
        self.fails = {}

    def driver(self, major):
        return B.Driver(FakeConn(self.log, self.fails, {}), major)

    def sent(self):
        return [x[3] for x in self.log]

    def test_before_18_the_copy_setting_is_not_sent_and_the_clone_setting_is(self):
        d = self.driver(16)
        self.assertIsNone(d.execute("SET file_copy_method = copy"))
        d.execute("SET file_copy_method = clone")
        self.assertEqual(self.sent(), ["SET file_copy_method = clone"])

    def test_from_18_both_settings_are_sent(self):
        self.driver(18).execute("SET file_copy_method = copy")
        self.assertEqual(self.sent(), ["SET file_copy_method = copy"])

    def test_a_copys_database_is_owned_by_the_applications_role(self):
        d = self.driver(16)
        d.execute('CREATE DATABASE "copy3" TEMPLATE "app" STRATEGY WAL_LOG')
        d.execute('CREATE DATABASE "other"')
        self.assertEqual(self.sent(), [f'CREATE DATABASE "copy3" TEMPLATE "app" STRATEGY WAL_LOG OWNER {mf.ROLE}',
                                       'CREATE DATABASE "other"'])

    def test_a_refusal_keeps_its_statement_and_sqlstate_and_a_success_clears_them(self):
        d = self.driver(16)
        self.fails["CREATE"] = "55006"
        with self.assertRaises(FakeError):
            d.execute('CREATE DATABASE "copy1"')
        self.assertEqual((d.sqlstate, d.last), ("55006", f'CREATE DATABASE "copy1" OWNER {mf.ROLE}'))
        d.execute("SELECT 1")
        self.assertEqual((d.sqlstate, d.last), (None, "SELECT 1"))

    def test_an_error_without_sqlstate_is_unknown(self):
        self.fails["SELECT"] = None
        d = self.driver(16)
        with self.assertRaises(FakeError):
            d.execute("SELECT 1")
        self.assertEqual(d.sqlstate, "unknown")


def slice1_code(dest):
    """Slice 1's guest code from the commit run.sh pins, with the hash run.sh checks."""
    commit = run_sh_value("S1_COMMIT")
    top = subprocess.run(["git", "-C", SLICE, "rev-parse", "--show-toplevel"], capture_output=True, text=True,
                         check=True).stdout.strip()
    tar = os.path.join(dest, "s1.tar")
    subprocess.run(["git", "-C", top, "archive", "-o", tar, commit, "measurements/database-fork/guest"], check=True)
    with tarfile.open(tar) as t:
        t.extractall(dest)
    d = os.path.join(dest, "measurements", "database-fork", "guest")
    h = subprocess.run(["bash", "-c", f'SLICE="{SLICE}"; . "{SLICE}/lib.sh"; tree_hash "$1"', "-", d],
                       capture_output=True, text=True, check=True).stdout.strip()
    if h != run_sh_value("S1_SHA"):
        raise AssertionError("slice 1's code does not have the hash run.sh records")
    return d


class SliceOneCommit(unittest.TestCase):
    def test_the_pinned_commit_is_reachable_from_a_ref(self):
        # ab724eb was reachable from no ref: a gc could prune it, and stage B would then refuse every run
        commit = run_sh_value("S1_COMMIT")
        git = ["git", "-C", SLICE]
        exists = subprocess.run(git + ["cat-file", "-e", f"{commit}^{{commit}}"], capture_output=True)
        self.assertEqual(exists.returncode, 0, f"S1_COMMIT {commit} is not a commit of this repository")
        refs = subprocess.run(git + ["for-each-ref", "--contains", commit, "--format=%(refname)"],
                              capture_output=True, text=True, check=True).stdout.split()
        self.assertTrue(refs, f"S1_COMMIT {commit} is reachable from no ref (tag it: real-app-stage-b-slice1)")


@unittest.skipIf(sys.version_info < (3, 12), "slice 1's code needs Python 3.12 or later, as the VM has")
class SliceOneFork(unittest.TestCase):
    """stage B's make_bench around slice 1's own Bench.fork, with a stand-in for the
    database driver: what each database method sends, and what a copy's first answer is."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="mf-stage-b-s1.")
        cls.s1 = slice1_code(cls.tmp)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp)
        for name in ("bench", "common", "check"):
            sys.modules.pop(name, None)
        if B.S1 in sys.path:
            sys.path.remove(B.S1)

    def setUp(self):
        self.log, self.fails = [], {}
        fake = types.ModuleType("psycopg")
        fake.Error = FakeError
        fake.connect = lambda **kw: FakeConn(self.log, self.fails, kw)
        for name in ("bench", "common", "check"):
            sys.modules.pop(name, None)
        p = mock.patch.dict(sys.modules, {"psycopg": fake})
        p.start()
        self.addCleanup(p.stop)
        p = mock.patch.object(B, "S1", self.s1)
        p.start()
        self.addCleanup(p.stop)
        self.C, self.b = B.make_bench(os.path.join(self.tmp, "pg"), self.tmp, "pw")
        self.src = self.C.Target(self.b.src, mf.DB, "source")

    def test_slice_ones_methods_are_the_ones_stage_b_reports(self):
        self.assertEqual(B.load_slice1()[1].DB_METHODS, B.DB_METHODS)

    def test_a_template_copy_refused_while_the_source_is_in_use(self):
        self.fails["CREATE DATABASE"] = "55006"
        fork, elapsed, err = self.b.fork("file_copy", self.src, "copy1", deadline_s=5)
        self.assertEqual((fork, elapsed), (None, None))
        self.assertTrue(err)
        drv = self.b.driver
        sent = [x[3] for x in self.log]
        self.assertEqual(sent, [f'CREATE DATABASE "copy1" TEMPLATE "{mf.DB}" STRATEGY FILE_COPY OWNER {mf.ROLE}'])
        self.assertTrue(B.outcome_ok("file_copy", False, drv.sqlstate))
        self.assertEqual(B.public_command("file_copy", drv.sqlstate, drv.last),
                         "CREATE DATABASE <copy> TEMPLATE <source> STRATEGY FILE_COPY")

    def test_the_clone_setting_refused_by_a_server_before_18_leaves_slice_ones_code(self):
        # Slice 1 sends the setting outside its own error handling: make_copy takes the
        # refusal from the driver.
        self.fails["SET file_copy_method"] = "42704"
        with self.assertRaises(FakeError):
            self.b.fork("file_clone", self.src, "copy1", deadline_s=5)
        self.assertEqual(self.b.driver.sqlstate, "42704")
        self.assertTrue(B.outcome_ok("file_clone", False, self.b.driver.sqlstate))
        self.assertEqual(B.public_command("file_clone", "42704", self.b.driver.last), "SET file_copy_method = clone")

    def test_a_copy_answers_to_the_applications_role_over_tcp_in_the_callers_namespace(self):
        fork, elapsed, err = self.b.fork("wal_log", self.src, "copy2", deadline_s=5)
        self.assertIsNone(err)
        self.assertIsNotNone(elapsed)
        first = [x for x in self.log if x[2] == "copy2"]
        self.assertEqual(first, [("127.0.0.1", mf.ROLE, "copy2", "SELECT 1")])
        self.assertEqual(fork.files, [os.path.join(self.tmp, "pg", "bsrc", "base", "16384")])


class NeonMark(unittest.TestCase):
    """The stage reads Neon as set up only from the marker of run.sh's key (MF_NEON_KEY),
    which is the one setup-neon.sh writes; tests/fullrun.sh proves the key changes."""

    def test_a_key_of_sixteen_hex_digits_names_the_setup_marker(self):
        self.assertEqual(B.neon_mark("0123456789abcdef"), "/var/lib/mf/setup-b-neon-0123456789abcdef")

    def test_net_sh_check_looks_for_the_marker_setup_neon_sh_writes(self):
        texts = {}
        for name in ("net.sh", "setup-neon.sh"):
            with open(os.path.join(SLICE, "guest", name)) as f:
                texts[name] = f.read()
        marks = re.search(r"^MARKS=(\S+)", texts["net.sh"], re.M).group(1)
        self.assertIn('for m in "$MARKS"/setup-b-neon-*; do', texts["net.sh"])
        self.assertIn("\nMARK=/var/lib/mf/setup-b-neon-$KEY\n", texts["setup-neon.sh"])
        self.assertEqual(f"{marks}/setup-b-neon-0123456789abcdef", B.neon_mark("0123456789abcdef"))

    def test_no_key_or_a_malformed_one_never_reads_as_set_up(self):
        for key in (None, "", "v1", "0123456789abcde", "0123456789abcdef0", "0123456789ABCDEF", "../../etc/passwd0"):
            with self.subTest(key=key):
                mark = B.neon_mark(key)
                self.assertFalse(mark.startswith("/var/lib/mf/"), mark)
                self.assertFalse(os.path.exists(mark))

    def test_the_stage_reads_the_marker_of_the_key_in_its_environment(self):
        for key, want in (("0123456789abcdef", "/var/lib/mf/setup-b-neon-0123456789abcdef"),
                          (None, "/nonexistent/setup-b-neon")):
            with self.subTest(key=key):
                env = {k: v for k, v in os.environ.items() if k != "MF_NEON_KEY"}
                if key:
                    env["MF_NEON_KEY"] = key
                r = subprocess.run([sys.executable, "-B", "-c", "import stage_b; print(stage_b.NEON_MARK)"],
                                   cwd=os.path.join(SLICE, "guest"), env=env, capture_output=True, text=True)
                self.assertEqual((r.returncode, r.stdout.strip()), (0, want), r.stderr[-500:])


class NeonSetupMark(unittest.TestCase):
    """setup-neon.sh's own handling of its key and markers: its lines before the first
    step's constants and its last line (the marker it leaves), run with /var/lib/mf in a
    scratch folder; the steps between need the VM."""

    def run_setup(self, key, *present):
        with open(os.path.join(SLICE, "guest", "setup-neon.sh")) as f:
            lines = f.read().splitlines()
        head = lines[:next(i for i, x in enumerate(lines) if x.startswith("STORAGE="))]
        script = "\n".join(head + ["echo steps-ran", lines[-1]]) + "\n"
        with tempfile.TemporaryDirectory() as tmp:
            lib = os.path.join(tmp, "lib")
            os.makedirs(lib)
            for name in present:
                open(os.path.join(lib, name), "w").close()
            r = subprocess.run(["bash", "-c", script.replace("/var/lib/mf", lib), "setup-neon.sh"] + ([key] if key else []),
                               capture_output=True, text=True)
            return r.returncode, "steps-ran" in r.stdout, sorted(os.listdir(lib))

    def test_a_key_that_is_not_sixteen_hex_digits_is_refused_before_anything_changes(self):
        for key in (None, "v1", "0123456789abcde", "0123456789ABCDEF", "0123456789abcdef0"):
            with self.subTest(key=key):
                self.assertEqual(self.run_setup(key, "setup-b-neon-v1"), (2, False, ["setup-b-neon-v1"]))

    def test_its_keys_marker_skips_the_setup(self):
        self.assertEqual(self.run_setup("0123456789abcdef", "setup-b-neon-0123456789abcdef"),
                         (0, False, ["setup-b-neon-0123456789abcdef"]))

    def test_another_keys_marker_and_a_failure_are_removed_and_the_setup_leaves_its_keys_marker(self):
        self.assertEqual(self.run_setup("0123456789abcdef", "setup-b-neon-v1", "setup-b-neon-fedcba9876543210",
                                        "setup-neon-failed", "setup-b-v3"),
                         (0, True, ["setup-b-neon-0123456789abcdef", "setup-b-v3"]))


class RootfsBuild(unittest.TestCase):
    """setup-b.sh makes the microVMs' root filesystem from this VM's root: only while
    nothing of a subject application is on disk or running, and without any folder data
    can lie in."""

    def script(self):
        with open(os.path.join(SLICE, "guest", "setup-b.sh")) as f:
            return f.read()

    def test_the_root_filesystem_is_not_made_while_appdata_finds_anything(self):
        lines = self.script().splitlines()
        start = lines.index("mountpoint -q /data")
        end = lines.index("rm -rf /data/fc")
        for rc, built in ((1, False), (0, True)):
            with self.subTest(appdata_exit=rc), tempfile.TemporaryDirectory() as tmp:
                fake = os.path.join(tmp, "appdata.py")
                with open(fake, "w") as f:
                    f.write(f"import sys\nprint('appdata databases 1')\nprint(*sys.argv[1:])\nsys.exit({rc})\n")
                body = "\n".join(lines[start + 1:end]).replace("/opt/mf/appdata.py", fake)
                r = subprocess.run(["bash", "-c", "set -euo pipefail\nRUN=r-1\n" + body + "\necho built\n"],
                                   capture_output=True, text=True)
                self.assertEqual(("built" in r.stdout, r.returncode == 0), (built, built))
                # the run's own folder is allowed its earlier windows' records (appdata.py run RUN)
                self.assertIn("run r-1\n", r.stderr)

    def test_the_setup_takes_the_run_it_belongs_to(self):
        lines = self.script().splitlines()
        head = "\n".join(lines[:lines.index("MARK=/var/lib/mf/setup-b-v4")]) + '\necho "run=$RUN"\n'
        for args, want in (([], None), (["r-1"], "run=r-1\n")):
            with self.subTest(args=args):
                r = subprocess.run(["bash", "-c", head, "setup-b.sh", *args], capture_output=True, text=True)
                self.assertEqual(r.stdout or None, want)
                self.assertEqual(r.returncode == 0, want is not None)

    def test_every_folder_data_can_lie_in_is_left_out_of_the_copy(self):
        m = re.search(r"^rsync .*?/ /data/fc/root/$", self.script(), re.S | re.M)
        excluded = set(re.findall(r"--exclude=(\S+)", m.group(0)))
        for path in ("/data", "/tmp", "/var/tmp", "/run", "/dev", "/home", "/root", "/var/log", "/srv",
                     "/var/spool", "/var/crash", "/var/lib/postgresql", "/var/lib/systemd/coredump",
                     "/var/lib/docker", "/var/lib/containerd", "/var/lib/mf", "/opt/mf-neon", "/mnt", "/media"):
            with self.subTest(path=path):
                self.assertIn(path, excluded)

    def test_every_store_of_core_dumps_is_left_out_of_the_copy(self):
        # A core dump holds a crashed process's memory; the scrub's stores are the list.
        m = re.search(r"^rsync .*?/ /data/fc/root/$", self.script(), re.S | re.M)
        excluded = set(re.findall(r"--exclude=(\S+)", m.group(0)))
        for store in B.mf.corequiet.STORES:
            with self.subTest(store=store):
                self.assertIn("/" + store, excluded)


def neon_config_step():
    """The python setup-neon.sh runs on the copied config.json (its heredoc)."""
    with open(os.path.join(SLICE, "guest", "setup-neon.sh")) as f:
        m = re.search(r'^step "python3 autovacuum huge_pages shared_buffers config\.json" python3 - '
                      r'"\$DIR/compute_wrapper/var/db/postgres/'
                      r'configs/config\.json" <<\'EOF\'\n(.*?)^EOF$', f.read(), re.S | re.M)
    return m.group(1)


class NeonConfig(unittest.TestCase):
    """setup-neon.sh's step that turns autovacuum and huge pages off in every Neon compute
    (README.md, Database conditions) and gives it the process arm's shared buffers (Stage
    B's sizes), on slice 1's config.json from the pinned commit."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="mf-neon-config.")
        cls.conf = os.path.join(slice1_code(cls.tmp), "neon", "compute_wrapper", "var", "db", "postgres", "configs",
                                "config.json")
        with open(cls.conf) as f:
            cls.pinned = f.read()

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp)

    def apply(self, text):
        path = os.path.join(self.tmp, "config.json")
        with open(path, "w") as f:
            f.write(text)
        script = os.path.join(self.tmp, "step.py")
        with open(script, "w") as f:
            f.write(neon_config_step())
        rc = subprocess.run([sys.executable, "-I", script, path], capture_output=True).returncode
        with open(path) as f:
            return rc, f.read()

    def settings(self, text):
        import json
        return [(s["name"], s["value"]) for s in json.loads(text)["spec"]["cluster"]["settings"]]

    def test_the_entries_are_added_after_fsync_once_and_nothing_else_changes(self):
        names = [n for n, _ in self.settings(self.pinned)]
        if "autovacuum" in names or "huge_pages" in names:
            self.skipTest("the pinned slice 1 has an entry; the step leaves it as it is")
        rc, out = self.apply(self.pinned)
        self.assertEqual(rc, 0)
        want = [(n, "128MB" if n == "shared_buffers" else v) for n, v in self.settings(self.pinned)]
        want[names.index("fsync") + 1:names.index("fsync") + 1] = [("autovacuum", "off"), ("huge_pages", "off")]
        self.assertEqual(self.settings(out), want)
        # slice 1's compute had 1MB, smaller than the process arm's database
        self.assertEqual(dict(self.settings(self.pinned))["shared_buffers"], "1MB")
        # database-fork's own entry, in its layout: only those ten lines are added (each
        # entry's name the one line no pinned entry has), and the one value changed in place
        added = [line for line in out.splitlines() if line not in self.pinned.splitlines()]
        self.assertEqual(added, ['                    "name": "autovacuum",', '                    "name": "huge_pages",',
                                 '                    "value": "128MB",'])
        self.assertEqual(len(out.splitlines()), len(self.pinned.splitlines()) + 10)
        self.assertEqual(self.apply(out), (0, out))

    def test_a_config_with_an_entry_already_keeps_it_and_adds_the_other(self):
        # A pinned copy that came to have huge_pages off (as it came to have autovacuum's).
        once = self.apply(self.pinned)[1]
        start = once.index('                {\n                    "name": "autovacuum",')
        without = once[:start] + once[once.index("},\n", start) + len("},\n"):]
        rc, out = self.apply(without)
        self.assertEqual((rc, out), (0, once))

    def test_a_config_that_sets_autovacuum_or_huge_pages_on_or_lacks_shared_buffers_fails_the_step(self):
        for name in ("autovacuum", "huge_pages"):
            with self.subTest(name=name):
                rc, out = self.apply(self.apply(self.pinned)[1].replace(
                    f'"name": "{name}",\n                    "value": "off"', f'"name": "{name}",\n                    "value": "on"'))
                self.assertEqual(rc, 1)
        rc, _ = self.apply(self.pinned.replace('"name": "fsync",', '"name": "fsync_off",'))
        self.assertNotEqual(rc, 0)
        rc, _ = self.apply(self.pinned.replace('"name": "shared_buffers",', '"name": "shared_buffers_x",'))
        self.assertEqual(rc, 1)


# ---------------------------------------------------------------- the forwarder

class Forwarder(unittest.TestCase):
    @staticmethod
    def free_port():
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            return s.getsockname()[1]

    def echo_through(self, listen_arg, connect_arg, listen_addr, upstream):
        def echo():
            c, _ = upstream.accept()
            while True:
                data = c.recv(65536)
                if not data:
                    break
                c.sendall(data)
            c.close()
        threading.Thread(target=echo, daemon=True).start()
        p = subprocess.Popen([sys.executable, "-I", os.path.join(SLICE, "guest", "nsfwd.py"), "-", listen_arg,
                              connect_arg], stdout=subprocess.PIPE, text=True)
        self.addCleanup(p.wait)
        self.addCleanup(p.kill)
        self.assertEqual(p.stdout.readline().strip(), "ready")
        with socket.create_connection(listen_addr, timeout=10) as c:
            c.sendall(b"x" * 200000)
            c.shutdown(socket.SHUT_WR)
            got = b""
            while True:
                data = c.recv(65536)
                if not data:
                    break
                got += data
        self.assertEqual(got, b"x" * 200000)

    def test_bytes_and_the_end_of_a_stream_go_both_ways(self):
        upstream = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(upstream.close)
        listen = self.free_port()
        self.echo_through(str(listen), str(upstream.getsockname()[1]), ("127.0.0.1", listen), upstream)

    def test_an_address_with_its_host_listens_and_connects_there(self):
        # 127.0.0.2 is loopback too, on Linux; macOS has 127.0.0.1 only, where the host
        # form is still parsed and used.
        host = "127.0.0.2" if sys.platform.startswith("linux") else "127.0.0.1"
        upstream = socket.create_server((host, 0))
        self.addCleanup(upstream.close)
        listen = self.free_port()
        self.echo_through(f"127.0.0.1:{listen}", f"{host}:{upstream.getsockname()[1]}", ("127.0.0.1", listen), upstream)

    def test_bad_arguments_are_refused(self):
        for args in (["-", "x", "1"], ["-", "1", "2", "nodb"], ["-", "1", "2", "a=b=c"], ["-", "1", "2", "=b"],
                     ["-", "host:1", "2"], ["-", "1", "10.0.0:2"], ["-", "1", "10.0.0.256:2"], ["-", "1", "10.0.0.1:"]):
            with self.subTest(args):
                r = subprocess.run([sys.executable, "-I", os.path.join(SLICE, "guest", "nsfwd.py"), *args],
                                   capture_output=True, text=True)
                self.assertEqual(r.returncode, 2)

    @staticmethod
    def startup(version=196608, **params):
        body = b"".join(k.encode() + b"\0" + v.encode() + b"\0" for k, v in params.items()) + b"\0"
        return struct.pack("!II", 8 + len(body), version) + body

    def test_a_startup_message_naming_the_source_database_names_the_copys(self):
        nsfwd = B.nsfwd
        msg = self.startup(user="app", database="app", application_name="x")
        self.assertEqual(nsfwd.rename_startup(msg, b"app", b"copy1"),
                         self.startup(user="app", database="copy1", application_name="x"))

    def test_any_other_message_or_database_is_left_alone(self):
        nsfwd = B.nsfwd
        for label, msg in (("another database", self.startup(user="app", database="other")),
                           ("the user named like the database", self.startup(user="app")),
                           ("a cancel request", struct.pack("!IIII", 16, 80877102, 1, 2)),
                           ("another protocol version", self.startup(version=196609, database="app")),
                           ("cut short", self.startup(database="app")[:-1])):
            with self.subTest(label):
                self.assertEqual(nsfwd.rename_startup(msg, b"app", b"copy1"), msg)

    def test_with_a_rename_an_encryption_request_is_declined_and_the_startup_renamed(self):
        upstream = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(upstream.close)
        got = []

        def first():
            c, _ = upstream.accept()
            c.settimeout(10)
            data = b""
            while len(data) < 4 or len(data) < struct.unpack("!I", data[:4])[0]:
                data += c.recv(65536)
            got.append(data)
            c.sendall(b"R")
            c.close()
        t = threading.Thread(target=first, daemon=True)
        t.start()
        listen = self.free_port()
        p = subprocess.Popen([sys.executable, "-I", os.path.join(SLICE, "guest", "nsfwd.py"), "-", str(listen),
                              str(upstream.getsockname()[1]), "app=copy3"], stdout=subprocess.PIPE, text=True)
        self.addCleanup(p.wait)
        self.addCleanup(p.kill)
        self.assertEqual(p.stdout.readline().strip(), "ready")
        with socket.create_connection(("127.0.0.1", listen), timeout=10) as c:
            c.sendall(struct.pack("!II", 8, 80877103))
            self.assertEqual(c.recv(1), b"N")
            c.sendall(self.startup(user="app", database="app"))
            self.assertEqual(c.recv(1), b"R")
        t.join(10)
        self.assertEqual(got, [self.startup(user="app", database="copy3")])

    def test_the_probe_through_a_renaming_forwarder_tells_a_stuck_database_from_one_that_answers(self):
        # The forwarder answers the SSL request itself, so only the startup's answer can
        # come from the database's server.
        for backend, db_answered, db_error in (("stuck", 0, 1), ("answers", 1, 0)):
            with self.subTest(backend):
                upstream = socket.create_server(("127.0.0.1", 0))
                self.addCleanup(upstream.close)
                done, got = threading.Event(), []

                def serve(backend=backend, upstream=upstream, done=done, got=got):
                    c, _ = upstream.accept()
                    with c:
                        c.settimeout(10)
                        if backend == "answers":
                            got.append(pg_session(c, auth="scram")[0])
                        else:
                            got.append(pg_read_startup(c))
                        done.wait(10)
                t = threading.Thread(target=serve, daemon=True)
                t.start()
                listen = self.free_port()
                p = subprocess.Popen([sys.executable, "-I", os.path.join(SLICE, "guest", "nsfwd.py"), "-", str(listen),
                                      str(upstream.getsockname()[1]), f"{mf.DB}=copy3"], stdout=subprocess.PIPE,
                                     text=True)
                self.addCleanup(p.wait)
                self.addCleanup(p.kill)
                self.assertEqual(p.stdout.readline().strip(), "ready")
                probe = B.probe_db("127.0.0.1", (mf.ROLE, "pw", mf.DB), listen, 1.0)
                done.set()
                t.join(10)
                self.assertEqual({k: probe[k] for k in ("probe_read", "probe_connected", "probe_answered",
                                                        "probe_db_answered", "probe_db_error")},
                                 {"probe_read": 1, "probe_connected": 1, "probe_answered": 1,
                                  "probe_db_answered": db_answered, "probe_db_error": db_error})
                self.assertEqual(probe["probe_db_ms"] >= 0, bool(db_answered))
                self.assertEqual(len(got), 1)
                self.assertIn(b"database\0copy3\0", got[0])   # the probe's startup, renamed onward


# ---------------------------------------------------------------- CRIU

class CriuCommands(unittest.TestCase):
    def test_the_dump_leaves_the_source_running_with_its_connections(self):
        cmd = B.criu_dump_cmd(4321, "/dev/shm/mfb-criu/copy1")
        self.assertEqual(cmd[:2], ["criu", "dump"])
        for flag in ("--leave-running", "--tcp-established"):
            self.assertIn(flag, cmd)
        for opt, value in (("-t", "4321"), ("-D", "/dev/shm/mfb-criu/copy1"), ("--network-lock", B.CRIU_LOCK)):
            self.assertEqual(cmd[cmd.index(opt) + 1], value)

    def test_the_dumps_environment_keeps_the_callers_and_turns_the_pagemap_cache_off(self):
        env = B.criu_dump_env({"PATH": "/usr/sbin:/usr/bin", "CRIU_PMC_OFF": ""})
        self.assertEqual(env, {"PATH": "/usr/sbin:/usr/bin", "CRIU_PMC_OFF": "1"})
        self.assertEqual(B.criu_dump_env()["PATH"], os.environ["PATH"])

    def test_the_restore_runs_in_the_copys_namespace_on_the_copys_files_with_the_copys_log(self):
        tmp = tempfile.mkdtemp(prefix="mf-stage-b-criu.")
        self.addCleanup(shutil.rmtree, tmp)
        bin_dir, log = os.path.join(tmp, "bin"), os.path.join(tmp, "calls")
        os.mkdir(bin_dir)
        for name, extra in (("mount", ""), ("criu", 'echo written >&5\n')):
            with open(os.path.join(bin_dir, name), "w") as f:
                f.write(f'#!/bin/sh\necho "{name} $*" >> "{log}"\n{extra}')
            os.chmod(os.path.join(bin_dir, name), 0o755)
        cmd = B.criu_restore_cmd("mfb2", "/data/app/x/copy2", "/data/app/x/live", "/dev/shm/mfb-criu/copy2",
                                 "/data/private/x/server-001.log", 5)
        self.assertEqual(cmd[:4], ["ip", "netns", "exec", "mfb2"])
        out = os.path.join(tmp, "copy.log")
        with open(out, "w") as f:
            os.dup2(f.fileno(), 5)
            try:
                r = subprocess.run(cmd[4:], env={"PATH": f"{bin_dir}:/usr/bin:/bin"}, pass_fds=(5,))
            finally:
                os.close(5)
        self.assertEqual(r.returncode, 0)
        with open(log) as f:
            calls_ = f.read().splitlines()
        self.assertEqual(calls_[0], "mount --bind /data/app/x/copy2 /data/app/x/live")
        crit = calls_[1].split()
        self.assertEqual(crit[:2], ["criu", "restore"])
        for flag in ("--restore-detached", "--tcp-established"):
            self.assertIn(flag, crit)
        for opt, value in (("-D", "/dev/shm/mfb-criu/copy2"), ("--network-lock", B.CRIU_LOCK),
                           ("--inherit-fd", "fd[5]:data/private/x/server-001.log")):
            self.assertEqual(crit[crit.index(opt) + 1], value)
        with open(out) as f:
            self.assertEqual(f.read(), "written\n")

    def test_no_restore_when_the_files_cannot_be_put_in_place(self):
        tmp = tempfile.mkdtemp(prefix="mf-stage-b-criu.")
        self.addCleanup(shutil.rmtree, tmp)
        log = os.path.join(tmp, "calls")
        for name, rc in (("mount", 32), ("criu", 0)):
            with open(os.path.join(tmp, name), "w") as f:
                f.write(f'#!/bin/sh\necho "{name}" >> "{log}"\nexit {rc}\n')
            os.chmod(os.path.join(tmp, name), 0o755)
        cmd = B.criu_restore_cmd("mfb1", "/a", "/b", "/c", "/d", 1)
        r = subprocess.run(cmd[4:], env={"PATH": f"{tmp}:/usr/bin:/bin"})
        self.assertEqual(r.returncode, 32)
        with open(log) as f:
            self.assertEqual(f.read(), "mount\n")


class StopPostmaster(unittest.TestCase):
    """The copy_db_stopped fault's stop of a copy's database server."""

    def test_stopping_a_database_server_waits_for_the_process_its_pid_file_names(self):
        d = tempfile.mkdtemp(prefix="mf-stage-b-pm.")
        self.addCleanup(shutil.rmtree, d)
        # a server process, reaped as soon as it ends (the postmaster is not stage B's child)
        proc = subprocess.Popen(["sleep", "60"])
        self.addCleanup(proc.kill)
        threading.Thread(target=proc.wait, daemon=True).start()
        with open(f"{d}/postmaster.pid", "w") as f:
            f.write(f"{proc.pid}\n{d}\n")
        self.assertTrue(B.stop_postmaster(d, wait_s=10))
        with self.assertRaises(ProcessLookupError):
            os.kill(proc.pid, 0)
        with mock.patch.object(B, "note", lambda msg: None):
            self.assertFalse(B.stop_postmaster(os.path.join(d, "absent")))


class CriuConnections(unittest.TestCase):
    SS = ("0      0      127.0.0.1:41000   127.0.0.1:5432  users:((\"node\",pid=200,fd=21))\n"
          "0      0      127.0.0.1:41002   127.0.0.1:5432  users:((\"python3\",pid=300,fd=5))\n"
          "0      0      127.0.0.1:5432    127.0.0.1:41000 users:((\"postgres\",pid=400,fd=9))\n"
          "0      0      [::1]:41004       [::1]:5432      users:((\"node\",pid=201,fd=22))\n"
          "0      0      127.0.0.1:3000    127.0.0.1:50000\n"
          "garbage line\n")

    def test_connections_to_the_database_port_of_the_given_processes(self):
        self.assertEqual(B.ss_pairs(self.SS, 5432, [200, 201]),
                         {("127.0.0.1:41000", "127.0.0.1:5432"), ("[::1]:41004", "[::1]:5432")})

    def test_without_processes_every_connection_to_the_port(self):
        self.assertEqual(len(B.ss_pairs(self.SS, 5432)), 3)
        self.assertEqual(B.ss_pairs(self.SS, 6000), set())

    def test_what_the_connections_do_across_the_fork(self):
        a, b, c = ("l:1", "p:5432"), ("l:2", "p:5432"), ("l:3", "p:5432")
        facts = B.fork_facts({a, b}, {a, c}, {b, c}, [10, 11], [11, 12])
        self.assertEqual(facts, {"restored_connections": 2, "restored_still_open": 1, "restored_db_open": 1,
                                 "new_connections": 1, "source_connections_kept": 1, "source_backends_before": 2,
                                 "source_backends_kept": 1})

    def test_a_criu_copy_counts_the_database_ends_of_its_restored_connections(self):
        # ss's listing in the copy: the application's end of a (local port 40001, to 5432)
        # and the database's end of b (local 5432, to port 40002); restored_still_open sees
        # the application's ends, restored_db_open the database's only.
        a, b = ("127.0.0.1:40001", "127.0.0.1:5432"), ("127.0.0.1:40002", "127.0.0.1:5432")
        listing = ("0 0 127.0.0.1:40001 127.0.0.1:5432\n"
                   "0 0 127.0.0.1:5432 127.0.0.1:40002\n"
                   "0 0 127.0.0.1:8000 127.0.0.1:40003\n")
        self.assertEqual(B.db_end_pairs(listing, 5432), {b})
        facts = B.fork_facts({a, b}, set(), B.ss_pairs(listing, 5432), [], [], db_side=B.db_end_pairs(listing, 5432))
        self.assertEqual((facts["restored_connections"], facts["restored_db_open"]), (2, 1))

    def test_the_first_process_of_a_namespace_is_found_by_its_inner_number(self):
        self.assertEqual(B.ns_init([(10, "Name:\tbash\nNSpid:\t10\n"), (12, "NSpid:\t12\t2\n"),
                                    (11, "NSpid:\t11\t1\n")]), 11)
        self.assertIsNone(B.ns_init([(1, "NSpid:\t1\n"), (12, "NSpid:\t12\t2\n"), (13, "Name:\tx\n")]))

    def test_a_restored_servers_first_process_is_found_though_it_runs_as_root(self):
        # The restored tree's first process is SERVER_INIT's shell, as root; the application
        # under it runs as its user. A process gone before its status is read is skipped.
        root = tempfile.mkdtemp(prefix="mf-proc.")
        for pid, uids, nspid in ((13, "0\t0\t0\t0", "13"), (11, "0\t0\t0\t0", "11\t1"),
                                 (12, "1000\t1000\t1000\t1000", "12\t2")):
            os.makedirs(f"{root}/{pid}")
            with open(f"{root}/{pid}/status", "w") as f:
                f.write(f"Name:\tx\nUid:\t{uids}\nNSpid:\t{nspid}\n")
        self.assertEqual(B.restored_init([13, 99, 12, 11], proc=root), 11)
        self.assertIsNone(B.restored_init([13, 12, 99], proc=root))


class FakeSourceVM:
    """A source microVM's API: records the calls, writes the snapshot's files, and fails
    the step named by fail."""

    def __init__(self, calls, fail=None):
        self.calls, self.fail = calls, fail

    def api(self, method, path, body):
        self.calls.append(("source-api", path, body.get("state") or body.get("snapshot_type")))
        if path == self.fail:
            raise RuntimeError("Firecracker refused a call")
        if path == "/snapshot/create":
            for key, size in (("snapshot_path", 1000), ("mem_file_path", 2000)):
                with open(body[key], "wb") as f:
                    f.write(b"\0" * size)


class CopyTiming(unittest.TestCase):
    """A microVM copy's times from its restore, what its database's log says, and its
    console as counts: the records that tell whether a copy's first requests can reach a
    database still starting."""

    E = calendar.timegm((2026, 11, 28, 10, 0, 0, 0, 0, 0))   # 10:00:00 UTC, as seconds since the epoch

    def log(self, text):
        root = tempfile.mkdtemp(prefix="mf-stage-b-dblog.")
        self.addCleanup(shutil.rmtree, root)
        path = os.path.join(root, "copy1.log")
        with open(path, "w") as f:
            f.write(text)
        return path

    RECOVERY = ("2026-11-28 10:00:00.100 UTC [12] LOG:  starting PostgreSQL\n"
                "2026-11-28 10:00:00.150 UTC [12] LOG:  database system was interrupted\n"
                "2026-11-28 10:00:00.200 UTC [14] FATAL:  the database system is starting up\n"
                "2026-11-28 10:00:00.210 UTC [15] FATAL:  the database system is starting up\n"
                "2026-11-28 10:00:00.300 UTC [13] LOG:  redo done at 0/3000100\n"
                "2026-11-28 10:00:00.400 UTC [12] LOG:  database system is ready to accept connections\n")

    def test_a_copy_databases_log_gives_its_recovery_and_readiness_from_the_restore(self):
        # this VM's monotonic 1000.0 is 10:00:00 UTC; the restore at 1000.25
        got = B.db_log_times(self.log(self.RECOVERY), 1000.25, wall_minus_mono=self.E - 1000.0)
        self.assertEqual(got, {"db_log_read": 1, "db_ready_ms": 150.0, "db_redo_done_ms": 50.0, "db_starting_up_lines": 2})
        # a server that needed no redo
        clean = "\n".join(x for x in self.RECOVERY.splitlines() if "redo" not in x)
        got = B.db_log_times(self.log(clean), 1000.5, wall_minus_mono=self.E - 1000.0)
        self.assertEqual((got["db_redo_done_ms"], got["db_ready_ms"], got["db_log_read"]), (None, -100.0, 1))

    def test_a_log_that_cannot_be_read_or_placed_in_time_is_unread(self):
        for label, path in (("none: no server of its own", None), ("absent", "/nonexistent/copy1.log"),
                            ("another zone", self.log(self.RECOVERY.replace(" UTC ", " XYZT "))),
                            ("no time on its lines", self.log("LOG:  database system is ready to accept connections\n"))):
            with self.subTest(label):
                self.assertEqual(B.db_log_times(path, 1000.0, wall_minus_mono=0.0), B.DB_LOG_UNREAD)

    def test_a_log_time_is_read_in_utc_and_in_no_zone_but_utc_or_this_vms(self):
        self.assertEqual(B.pg_log_epoch("2026-11-28 10:00:00.250 UTC [1] LOG:  x"), self.E + 0.25)
        self.assertEqual(B.pg_log_epoch("2026-11-28 10:00:00 GMT [1] LOG:  x"), self.E)
        self.assertIsNone(B.pg_log_epoch("2026-11-28 10:00:00.250 XYZT [1] LOG:  x"))
        self.assertIsNone(B.pg_log_epoch("LOG:  x"))

    def test_a_copys_timing_is_in_ms_from_its_restore_and_unknown_times_are_none(self):
        answer = {"start": 99.0, "end": 99.2, "failed_tries": 4, "answered": 1}
        log = {"db_log_read": 1, "db_ready_ms": -900.0, "db_redo_done_ms": -950.0, "db_starting_up_lines": 3}
        self.assertEqual(B.copy_timing(100.0, 100.5, answer, log, 101.0, 101.5), {
            "load_end_ms": 500.0, "db_check_start_ms": -1000.0, "db_check_end_ms": -800.0, "db_check_failed_tries": 4,
            "db_check_answered": 1, **log, "first_response_ms": 1000.0, "page_ms": 1500.0})
        none = B.copy_timing(100.0, 100.5, {}, B.DB_LOG_UNREAD, None, None)
        self.assertEqual([none[k] for k in ("db_check_start_ms", "db_check_failed_tries", "db_check_answered",
                                            "db_ready_ms", "first_response_ms", "page_ms")], [None, -1, -1, None, None, None])

    CONSOLE = ("[    1.234567] random: crng init done\n"
               "2026-11-28T10:00:00.123456789 [anonymous-instance:main] Running Firecracker\n"
               f"{procstate.PREFIX} a=1\n"
               f"{nouring.REPORT_PREFIX} b=2\n"
               "\n"
               " GET /a 200 in 5ms\n"
               "POST /b 500 in 12ms\n"
               "GET /c 302 in 1ms\n"
               "GET /d 404 in 1ms\n"
               "TypeError: fetch failed\n"
               "PrismaClientKnownRequestError: x\n"
               "SomeAppOwnError: y, then a TypeError and AnotherOwnException\n"
               "Error: connect ECONNREFUSED 127.0.0.1:5432\n"
               "error: the database system is starting up\n"
               "Error: Connection terminated unexpectedly\n"
               "ready on 3000\n")

    def test_a_console_is_counted_by_whose_lines_and_what_they_name(self):
        got = B.app_log_counts(self.CONSOLE)
        self.assertEqual(set(got), set(B.app_log_counts("")))
        self.assertEqual({k: v for k, v in got.items() if v}, {
            "lines": 15, "kernel_lines": 1, "firecracker_lines": 1, "harness_lines": 2, "app_lines": 11,
            "status_ok": 1, "status_server_error": 1, "status_500": 1, "status_redirect": 1, "status_client_error": 1,
            "error_type": 2, "error_orm_known": 1, "error_other": 1, "error_base": 2, "code_refused": 1,
            "message_starting_up": 1, "message_connection_ended": 1, "app_plain": 1})
        self.assertTrue(all(type(v) is int for v in got.values()))

    def test_a_console_is_read_from_where_it_was(self):
        path = self.log("before\n")
        self.assertEqual(B.console_size(path), 7)
        with open(path, "a") as f:
            f.write("after\n")
        self.assertEqual(B.console_from(path, 7), ("after\n", 13))
        self.assertEqual(B.console_from("/nonexistent/fc.log", 7), ("", 7))
        self.assertEqual(B.console_size(None), 0)


class MakeCopyServers(unittest.TestCase):
    """make_copy's server step, with the machine stubbed: what a CRIU copy dumps and a
    microVM copy snapshots, how each copy's database is reached, and how a failed step is
    reported."""

    DU = ("     Total   Exclusive  Set shared  Filename\n"
          "  30000000       4096    29995904  /x\n")

    def stage(self, dump_rc=0, restore=True, fc_fail=None, du=DU, restored_net=GOOD_RESTORED):
        st = B.StageB.__new__(B.StageB)
        st.fault, st.fault_route_done = "", False
        st.live, st.checks, st.samples = [], [], []
        st.private = tempfile.mkdtemp(prefix="mf-stage-b-make.")
        self.addCleanup(shutil.rmtree, st.private)
        app_root = os.path.join(st.private, "app")
        os.makedirs(app_root)
        st.prof = types.SimpleNamespace(app_root=app_root, pg_root="/data/pg/x", p={})
        st.sec, st.login_tables = {}, []
        st.server = types.SimpleNamespace(init=777, logpath="/data/private/x/server-001.log")
        st.calls = []
        st.dump_envs = []
        # what a microVM copy's console gets as its Firecracker starts, and once it is restored
        st.console_lines = ("2026-01-01T00:00:00.000000000 [anonymous-instance:main] Running Firecracker\n",
                            "GET /a 500 in 12ms\nTypeError: fetch failed\n")
        fp = {"t": (1, 1, 1)}
        proc = B.Source("process")
        proc.cookies, proc.fp, proc.srv, proc.live = {"s": "1"}, fp, st.server, f"{app_root}/live"
        st.sources = {"process": proc}
        for k, server in enumerate(B.FC_SERVERS, start=1):
            src = st.sources[server] = B.Source(server, f"mfbs{k}")
            src.dir, src.cookies, src.fp = f"/data/app/x/fcsrc{k}", {"s": "2"}, fp
            src.vm = FakeSourceVM(st.calls, fc_fail if fc_fail and fc_fail.startswith("/") else None)
            src.bound_mib = 426 * k   # as reserve_pool leaves it
        nproc = st.sources["neon-process"] = B.Source("process", "mfbs3", neon=True)
        nproc.cookies, nproc.fp, nproc.live = {"s": "3"}, fp, f"{app_root}/nlive"
        nproc.srv = types.SimpleNamespace(init=555, logpath="/data/private/x/server-002.log")
        nproc.nfork = types.SimpleNamespace(timeline="tl-nsrc1")
        nfc = st.sources["neon-fc"] = B.Source("fc", "mfbs4", neon=True)
        nfc.dir, nfc.cookies, nfc.fp = "/data/app/x/fcsrc4", {"s": "4"}, fp
        nfc.vm = FakeSourceVM(st.calls)
        nfc.nfork = types.SimpleNamespace(timeline="tl-nsrc2")
        nfc.bound_mib = 426

        class FakeNeon:
            next_port = 55501

            def fork(env, parent, name, deadline_s):
                st.calls.append(("neon-fork", parent.timeline, name))
                port = env.next_port
                env.next_port += 1
                server = types.SimpleNamespace(port=port)
                return (types.SimpleNamespace(container=f"mfneon_c_{name}", timeline=f"tl-{name}",
                                              target=types.SimpleNamespace(server=server)), 7e6, None)

            def components(env, tl):
                st.calls.append(("components", tl))
                return {"local": 100, "remote": 200, "safekeeper": 300}
        st.neon = FakeNeon()
        st.fc_both = False
        fork = types.SimpleNamespace(files=["/f"], datadir="/d")
        st.bench = types.SimpleNamespace(driver=types.SimpleNamespace(last=None, sqlstate=None), next_port=0,
                                         fork=lambda *a, **k: (st.calls.append(("fork",) + a[:1]), (fork, 5e6, None))[1])
        st.src_target = None

        def start_forwarder(ns, listen, connect, rename=None, inside=False):
            st.calls.append(("forwarder", ns, listen, connect, rename, inside))
            return types.SimpleNamespace(pid=1)
        st.start_forwarder = start_forwarder
        st.warm_source = lambda src: True
        st.src_pairs = lambda src: {("l:1", "p:5432")}
        st.src_backends = lambda src: [10]
        st.app_backends = lambda pg, db=mf.DB: [["20", "41000"]]
        st.keep_criu_logs = lambda img, tag: 1000

        def criu_restore(c, img, logpath):
            st.calls.append(("restore", c.ns, img))
            return (B.RestoredServer(888) if restore else None), (0 if restore else 1)
        st.criu_restore = criu_restore

        def wait_page(c, deadline, src):
            st.calls.append(("page", c.ns, src.server))
            return {"answered": True, "t": B.time.monotonic(), "first": B.time.monotonic(), "not_ok": 1, "kept": 1}
        st.wait_page = wait_page
        st.copy_connections = lambda c: 1
        st.backends = lambda db: []

        def start_handler(ns, sock, mem, log):
            st.calls.append(("handler", ns, sock, mem))
            if fc_fail == "handler":
                raise RuntimeError("the uffd handler did not open its socket")
            return types.SimpleNamespace(pid=998)
        st.start_handler = start_handler

        class FakeMicroVM:
            def __init__(vm, ns, cwd, sock, console):
                vm.ns, vm.cwd, vm.pid, vm.console = ns, cwd, 999, console

            def start(vm, *args):
                st.calls.append(("microvm", vm.ns, vm.cwd) + args)
                with open(vm.console, "a") as f:
                    f.write(st.console_lines[0])

            def api(vm, method, path, body):
                st.calls.append(("copy-api", path, body["snapshot_path"], body["mem_backend"]["backend_type"],
                                 body["mem_backend"]["backend_path"]))
                if fc_fail == "restore":
                    raise RuntimeError("Firecracker refused a call")
                with open(vm.console, "a") as f:
                    f.write(st.console_lines[1])

            def alive(vm):
                return True

        def run(cmd, **kw):
            st.calls.append(("run",) + tuple(cmd[:2]) + ((cmd[cmd.index("-t") + 1],) if "-t" in cmd else ()))
            if cmd[:2] == ["criu", "dump"]:
                st.dump_envs.append(kw.get("env"))
            out = du if cmd[:2] == ["btrfs", "filesystem"] else "4096\n" if "{{.SizeRw}}" in cmd else ""
            return types.SimpleNamespace(returncode=dump_rc if cmd[:2] == ["criu", "dump"] else 0, stdout=out, stderr="")
        good = types.SimpleNamespace(stdout=GOOD_NET, stderr="", returncode=0)
        good_tap = types.SimpleNamespace(stdout=GOOD_NET.replace("links 1", "links 2"), stderr="", returncode=0)

        def netns(*args, check=True):
            st.calls.append(("netns",) + args)
            if args[0] == "restored":
                return types.SimpleNamespace(stdout=restored_net, stderr="", returncode=int(restored_net != GOOD_RESTORED))
            return good_tap if "tap" in args else good
        self.open_files = None
        self.maintenance = dict.fromkeys(B.MAINTENANCE_COUNTS, 0)
        for target, name, value in (
                (B, "netns", netns), (B, "run", run), (B, "in_netns", lambda ns: st.calls.append(("in", ns))
                                                       or contextlib.nullcontext()),
                (B, "meminfo_available", lambda: 0), (B, "fs_used", lambda: 0), (B, "netns_pids", lambda ns: []),
                (B, "pss_bytes", lambda pids: 0), (B, "exclusive_bytes", lambda paths: 0),
                (B, "fingerprint", lambda pg: {"t": (1, 1, 1)}), (B, "say", lambda msg: None), (mf, "say", lambda msg: None),
                (B, "note", lambda msg: None), (B, "MicroVM", FakeMicroVM), (B, "fs_type", lambda path: "btrfs"),
                (B, "proc_memory", lambda pid: {**B.PROC_MEMORY_UNREAD, "minflt": pid, "hugetlb_kib": 10 * pid,
                                                "hwm_kib": 2 * pid}),
                # the copy's drives, unless a test gives other open files
                (B, "open_files", lambda pid: self.open_files if self.open_files is not None else
                 [f"{app_root}/copy1/{d}" for d in B.FC_DRIVES["fc_both" if st.fc_both else "fc"]]),
                (B, "maintenance_state", lambda pg: st.calls.append(("maintenance", pg)) or dict(self.maintenance)),
                (mf, "settle", lambda: None), (mf, "btrfs_snapshot", lambda a, b: st.calls.append(("snapshot", b, a))),
                (B, "CRIU_IMG", st.private)):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)
        return st

    def checks(self, st, cid):
        return [c for c in st.checks if c["check"] == cid]

    def copy_sample(self, st):
        return [s for s in st.samples if s["kind"] == "copy"][0]

    def forwarders(self, st):
        return [x[1:] for x in st.calls if x[0] == "forwarder"]

    # -- Database conditions

    def test_maintenance_in_a_live_cluster_stops_the_run_before_the_measured_window(self):
        for field in B.MAINTENANCE_COUNTS:
            with self.subTest(field=field):
                st = self.stage()
                self.maintenance[field] = 1
                window = []
                with mock.patch.object(B, "meminfo_available", lambda: window.append(1) or 0), \
                        self.assertRaises(mf.Abort):
                    st.make_copy("criu", "snap", 1, 1)
                (chk,) = self.checks(st, "no_maintenance")
                self.assertEqual((chk["ok"], chk["clusters"], chk[field]), (False, 1, 1))
                self.assertEqual(window, [])
                self.assertNotIn("fork", [x[0] for x in st.calls])

    def unread_cluster(self, st, unread):
        """make_copy("criu", "snap", 1, 2) with the cluster unread not answering; its
        result, the states failure_state was asked for and the pairs left."""
        for name, sock in (("process", mf.SOCK), ("fc", mf.SOCK), ("fc_both", B.FC_GUEST)):
            st.sources[name].pg = B.PgAt(sock, mf.DB, ns=None if name != "fc_both" else "mfbs2")
        st.pairs = (("cold", "snap"), ("criu", "snap"), ("criu", "dump"), ("fc", "cpreflink"), ("fc_both", B.IN_VM),
                    ("cold", B.NEON), ("fc", B.NEON))
        asked = []
        st.source_state = lambda src: asked.append(("source", src.server)) or {"server_running": 1}
        st.copy_state = lambda c: asked.append(("copy", c.k)) or {"server_running": 0}

        def maintenance(pg):
            if B.cluster_of(pg) == B.cluster_of(unread):
                raise B.DbUnread("psql did not end in time")
            return dict(self.maintenance)
        with mock.patch.object(B, "maintenance_state", maintenance):
            got = st.make_copy("criu", "snap", 1, 2)
        return got[1], asked, st.pairs

    def test_a_source_cluster_that_does_not_answer_fails_no_maintenance_and_ends_only_the_pairs_that_need_it(self):
        st = self.stage()
        status, asked, pairs = self.unread_cluster(st, B.PgAt(mf.SOCK, mf.DB))
        self.assertEqual(status, "failed")
        (chk,) = self.checks(st, "no_maintenance")
        self.assertEqual({k: chk[k] for k in ("ok", "clusters", "db_read", "unread_where", "source_cluster")},
                         {"ok": False, "clusters": 0, "db_read": 0, "unread_where": B.UNREAD_WHERE["maintenance"],
                          "source_cluster": 1})
        state = [s for s in st.samples if s["kind"] == "failure_state"]
        self.assertEqual([(s["during"], s["copy"], s["server_running"]) for s in state],
                         [(B.DURING["maintenance"], 2, 1)])
        self.assertEqual(asked, [("source", "process")])
        # the process source's cluster serves cold, criu and fc; fc_both's and Neon's go on
        self.assertEqual(pairs, (("fc_both", B.IN_VM), ("cold", B.NEON), ("fc", B.NEON)))
        gone = sorted((s["server"], s["method"], s["reason"]) for s in st.samples if s["kind"] == "unavailable")
        self.assertEqual(gone, sorted((sv, m, B.SOURCE_UNREAD[0]) for sv, m in (("cold", "snap"), ("criu", "snap"),
                                                                                ("criu", "dump"), ("fc", "cpreflink"))))
        self.assertNotIn("fork", [x[0] for x in st.calls])

    def test_an_earlier_copys_cluster_that_does_not_answer_fails_this_copy_only(self):
        st = self.stage()
        earlier = B.Copy("criu", "snap", 1, 1)
        st.live.insert(0, earlier)
        status, asked, pairs = self.unread_cluster(st, B.copy_pg(earlier))
        self.assertEqual(status, "failed")
        (chk,) = self.checks(st, "no_maintenance")
        self.assertEqual((chk["ok"], chk["clusters"], chk["source_cluster"]), (False, 1, 0))   # the source was read
        self.assertEqual(asked, [("copy", 1)])
        self.assertEqual(len(pairs), 7)
        self.assertEqual([s for s in st.samples if s["kind"] == "unavailable"], [])
        self.assertNotIn("fork", [x[0] for x in st.calls])

    def test_the_pairs_dropped_while_the_forks_run_are_not_forked(self):
        st = self.stage()
        st.pairs, st.n, ran = (("cold", "snap"), ("cold", "dump")), {"reps": 2}, []

        def fork_method(server, method, rep):
            ran.append((server, method, rep))
            st.pairs = (("cold", "dump"),)
        st.fork_method = fork_method
        st.fork_pairs(list(st.pairs))
        self.assertEqual(ran, [("cold", "snap", 1), ("cold", "dump", 1), ("cold", "dump", 2)])

    def test_the_maintenance_check_reads_the_source_and_each_earlier_copy_with_a_server_of_its_own(self):
        st = self.stage()
        src = st.sources["process"]
        src.pg = "source-pg"
        earlier = []
        for method, k in (("snap", 1), ("dump", 2), (B.NEON, 3)):
            c = B.Copy("criu", method, 1, k)
            c.fork = types.SimpleNamespace(target=types.SimpleNamespace(server=types.SimpleNamespace(port=55500 + k)))
            earlier.append(c)
        st.live = list(earlier)
        current = B.Copy("criu", "snap", 1, 4)
        st.live.append(current)
        clusters = st.live_clusters(src, current)
        # the source; the cluster copy and the Neon copy; not the database inside the source's cluster
        self.assertEqual([whose for whose, _ in clusters], [src, earlier[0], earlier[2]])
        self.assertEqual(clusters[0][1], "source-pg")
        self.assertEqual((clusters[1][1].sock, clusters[2][1].port), (f"{B.COPY_SOCK}/{earlier[0].name}", 55503))
        st.live = [current]
        self.assertEqual(st.live_clusters(src, current), [(src, "source-pg")])

    def test_a_cluster_reports_its_maintenance_as_counts_and_no_cluster_is_no_pass(self):
        class OnePg:
            def __init__(pg, row):
                pg.row, pg.dbs = row, []

            def rows(pg, sql, db=None):
                pg.dbs.append(db)
                return [pg.row]
        quiet, busy = OnePg(["off", "0", "0", "0"]), OnePg(["on", "2", "1", "3"])
        self.assertEqual(B.maintenance_state(busy), {"autovacuum_on": 1, "autovacuum_workers": 2,
                                                     "vacuums_running": 1, "analyzes_running": 3})
        self.assertEqual(busy.dbs, ["postgres"])
        self.assertEqual(B.maintenance_facts([B.maintenance_state(quiet)] * 2),
                         (True, {"clusters": 2, **dict.fromkeys(B.MAINTENANCE_COUNTS, 0)}))
        self.assertFalse(B.maintenance_facts([B.maintenance_state(quiet), B.maintenance_state(busy)])[0])
        self.assertEqual(B.maintenance_facts([]), (False, {"clusters": 0, **dict.fromkeys(B.MAINTENANCE_COUNTS, 0)}))

    def test_the_maintenance_check_passes_when_every_cluster_is_quiet(self):
        st = self.stage()
        c, status = st.make_copy("criu", "snap", 1, 1)
        self.assertEqual(status, "answered")
        (chk,) = self.checks(st, "no_maintenance")
        self.assertEqual((chk["ok"], chk["clusters"]), (True, 1))
        self.assertEqual(sum(1 for x in st.calls if x[0] == "maintenance"), 1)

    # -- CRIU and cold

    def test_a_criu_copy_dumps_the_source_tree_and_restores_it_in_its_namespace(self):
        st = self.stage()
        c, status = st.make_copy("criu", "dump", 1, 1)
        self.assertEqual(status, "answered")
        self.assertIn(("run", "criu", "dump", "777"), st.calls)
        self.assertIn(("restore", "mfb1", os.path.join(st.private, "copy1")), st.calls)
        # the dump comes before the copy's files and database
        names = [x[0] if x[0] != "run" else x[1] for x in st.calls]
        self.assertLess(names.index("criu"), names.index("snapshot"))
        self.assertLess(names.index("snapshot"), names.index("fork"))
        self.assertEqual([x["ok"] for x in self.checks(st, "server_made")], [True])
        copy = self.copy_sample(st)
        self.assertEqual((copy["server"], copy["image_bytes"], copy["restored_connections"], copy["source_backends_kept"]),
                         ("criu", 1000, 1, 1))
        self.assertIn("capture_ms", copy)
        self.assertNotIn("paused_ms", copy)

    def test_a_copys_sample_records_its_own_servers_huge_pages_and_its_vm_is_checked_for_hugetlb(self):
        # A cluster copy's own server (its socket), one in the source's server (its
        # database's name) and a Neon compute (its port) are each asked; a failed
        # db_no_hugetlb is recorded and the copy goes on.
        for server, method, flag, asked_by, answer, want in (
                ("criu", "snap", "-h", lambda c: f"{B.COPY_SOCK}/copy1", "off", 0),
                ("criu", "wal_log", "-h", lambda c: mf.SOCK, "try", 1),
                ("criu", B.NEON, "-p", lambda c: str(c.fork.target.server.port), "on", 2),
                ("criu", "snap", "-h", lambda c: f"{B.COPY_SOCK}/copy1", "unknown", -1)):
            with self.subTest(method=method, answer=answer):
                st = self.stage()
                asked = []

                def rows(cmd, sql, timeout, **env):
                    if "huge_pages" not in sql:
                        raise AssertionError("only the setting goes through psql here")
                    asked.append(cmd)
                    return [[answer]]
                held = {"postgres_processes": 3, "postgres_unread": 0, "postgres_hugetlb_kib": 2048,
                        "postgres_hugetlb_areas": 1}
                given = []
                with mock.patch.object(B, "psql_rows", rows), \
                        mock.patch.object(B, "db_hugetlb_facts",
                                          lambda setting, expected: given.append((setting, expected)) or (answer == "off", held)):
                    c, status = st.make_copy(server, method, 1, 1)
                self.assertEqual(status, "answered")
                self.assertEqual(given, [(want, True)])
                self.assertEqual(self.copy_sample(st)["huge_pages_setting"], want)
                (cmd,) = asked
                self.assertEqual(cmd[cmd.index(flag) + 1], asked_by(c))
                (chk,) = self.checks(st, "db_no_hugetlb")
                self.assertEqual(chk, {"check": "db_no_hugetlb", "ok": answer == "off", "server": server,
                                       "method": method, "rep": 1, "copy": 1, **held})

    def test_a_timed_copy_whose_database_does_not_answer_keeps_its_sample_and_fails_its_own_database(self):
        for where in ("connections", "fingerprint"):
            with self.subTest(where):
                st = self.stage()

                def unread(*a, **k):
                    raise B.DbUnread("psql did not end in time")
                if where == "connections":
                    st.copy_connections = unread
                    fp = lambda pg: {"t": (1, 1, 1)}  # noqa: E731
                else:
                    fp = unread
                with mock.patch.object(B, "fingerprint", fp):
                    c, status = st.make_copy("criu", "snap", 1, 1)
                self.assertEqual(status, "failed")
                (chk,) = self.checks(st, "copy_own_database")
                self.assertEqual({k: chk[k] for k in ("ok", "db_read", "unread_where")},
                                 {"ok": False, "db_read": 0, "unread_where": B.UNREAD_WHERE["copy"]})
                copy = self.copy_sample(st)
                self.assertEqual((copy["db_read"], copy["connections"]), (0, -1 if where == "connections" else 1))
                self.assertIn("page_ms", copy)

    def test_the_dump_runs_with_the_pagemap_cache_off(self):
        # CRIU 4.2 aborts (BUG in pagemap-cache.c) on about one dump in four with the cache on
        st = self.stage()
        st.make_copy("criu", "dump", 1, 1)
        self.assertEqual(len(st.dump_envs), 1)
        self.assertEqual((st.dump_envs[0] or {}).get("CRIU_PMC_OFF"), "1")

    def test_a_restored_copys_route_is_checked_once_it_answers_with_the_servers_port_as_control(self):
        st = self.stage()
        st.make_copy("criu", "dump", 1, 1)
        restored = st.calls.index(("netns", "restored", "mfb1", str(mf.APP_PORT)))
        self.assertLess(st.calls.index(("page", "mfb1", "process")), restored)
        self.assertEqual([(x["ok"], x["control"]) for x in self.checks(st, "restored_route_closed")], [(True, 1)])

    def test_a_restored_copy_with_a_way_out_or_no_control_stops_the_stage(self):
        for label, out in (("a probe reached", GOOD_RESTORED.replace("name-lookup as app: blocked",
                                                                      "name-lookup as app: reached")),
                           ("the control failed", GOOD_RESTORED.replace("answered", "failed"))):
            with self.subTest(label):
                st = self.stage(restored_net=out)
                with self.assertRaises(mf.Abort):
                    st.make_copy("criu", "snap", 1, 1)
                self.assertEqual([x["ok"] for x in self.checks(st, "restored_route_closed")], [False])
                self.assertFalse([s for s in st.samples if s["kind"] == "copy"])

    def test_every_kind_of_server_forks_a_database_method_by_the_same_path(self):
        for method in B.METHODS + (B.NEON,):
            want = "mfb1" if method in B.CLUSTER_METHODS else B.ROOT_NS
            for server in ("cold", "criu", "fc"):
                with self.subTest(server=server, method=method):
                    st = self.stage()
                    with mock.patch.object(B, "CopyServer") as cs:
                        cs.return_value.alive.return_value = True
                        c, status = st.make_copy(server, method, 1, 1)
                    self.assertEqual(status, "answered")
                    fork = [i for i, x in enumerate(st.calls) if x[0] in ("fork", "neon-fork")]
                    self.assertEqual(len(fork), 1)
                    self.assertEqual(st.calls[fork[0] - 1], ("in", want))
                    self.assertIn("db_ms", self.copy_sample(st))

    def test_a_cold_copy_has_no_restored_route_check(self):
        st = self.stage()
        with mock.patch.object(B, "CopyServer") as cs:
            cs.return_value.alive.return_value = True
            st.make_copy("cold", "dump", 1, 1)
        self.assertFalse([x for x in st.calls if x[:2] == ("netns", "restored")])
        self.assertEqual(self.checks(st, "restored_route_closed"), [])

    def test_a_restored_server_is_led_to_the_copys_database_by_the_forwarder(self):
        st = self.stage()
        st.make_copy("criu", "wal_log", 1, 2)
        self.assertEqual(self.forwarders(st), [("mfb2", "5432", "5432", f"{mf.DB}=copy2", False)])

    def test_a_cold_copy_has_no_dump_and_no_rename(self):
        st = self.stage()
        with mock.patch.object(B, "CopyServer") as cs:
            cs.return_value.alive.return_value = True
            c, status = st.make_copy("cold", "dump", 1, 1)
        self.assertEqual(status, "answered")
        self.assertEqual(self.forwarders(st), [("mfb1", "5432", "5432", None, False)])
        self.assertFalse([x for x in st.calls if x[:2] == ("run", "criu")])
        self.assertEqual(self.checks(st, "server_made"), [])
        self.assertNotIn("capture_ms", self.copy_sample(st))

    def test_a_process_copy_of_a_second_server_has_no_forwarder(self):
        st = self.stage()
        st.make_copy("criu", "snap", 1, 1)
        self.assertEqual(self.forwarders(st), [])

    def test_a_failed_dump_is_reported_and_forks_no_database(self):
        st = self.stage(dump_rc=1)
        c, status = st.make_copy("criu", "snap", 1, 1)
        self.assertEqual(status, "failed")
        self.assertFalse([x for x in st.calls if x[0] in ("fork", "restore")])
        self.assertEqual([(x["ok"], x["step"], x["exit"]) for x in self.checks(st, "server_made")], [(False, "dump", 1)])
        un = [s for s in st.samples if s["kind"] == "unavailable"]
        self.assertEqual([(s["server"], s["method"], s["reason"], s["command"]) for s in un],
                         [("criu", "snap", "CRIU's dump failed", B.SERVER_COMMANDS[("criu", "dump")])])

    def test_a_failed_restore_is_reported_and_waits_for_no_page(self):
        st = self.stage(restore=False)
        c, status = st.make_copy("criu", "snap", 1, 1)
        self.assertEqual(status, "failed")
        self.assertEqual([(x["ok"], x["step"]) for x in self.checks(st, "server_made")], [(False, "restore")])
        self.assertEqual(self.checks(st, "copy_answered"), [])
        self.assertFalse([x for x in st.calls if x[0] == "page"])

    # -- microVMs

    def test_an_fc_copy_is_a_snapshot_of_the_paused_source_and_reflinks_of_its_drives_then_resumed(self):
        st = self.stage()
        clock = itertools.count(1000.0, 1.0)  # each reading one second later
        with mock.patch.object(B.time, "monotonic", lambda: next(clock)):
            c, status = st.make_copy("fc", "wal_log", 1, 1)
        self.assertEqual(status, "answered")
        cdir = f"{st.prof.app_root}/copy1"
        self.assertIn(("run", "cp", "--reflink=always"), st.calls)
        src_api = [x[1:] for x in st.calls if x[0] == "source-api"]
        self.assertEqual(src_api, [("/vm", "Paused"), ("/snapshot/create", "Full"), ("/vm", "Resumed")])
        order = [x[0] if x[0] != "run" else x[1] for x in st.calls]
        create, resume = [i for i, x in enumerate(st.calls) if x[0] == "source-api"][1:]
        self.assertLess(create, order.index("cp"))
        self.assertLess(order.index("cp"), resume)
        # the database is forked after the source runs again, and the copy restored after it
        self.assertLess(resume, order.index("fork"))
        self.assertLess(order.index("fork"), order.index("microvm"))
        self.assertIn(("microvm", "mfb1", cdir), st.calls)
        # restored by Uffd: a handler of the copy's own serves the snapshot's memory file,
        # started before the copy's Firecracker
        sock = f"{B.FC_RUN}/copy1.uffd"
        self.assertLess(order.index("handler"), order.index("microvm"))
        self.assertIn(("handler", "mfb1", sock, f"{cdir}/vm.mem"), st.calls)
        self.assertIn(("copy-api", "/snapshot/load", f"{cdir}/vm.state", "Uffd", sock), st.calls)
        self.assertEqual((c.bound_kib, c.handler.pid), (426 * 1024, 998))
        self.assertIn(("netns", "create", "mfb1", "tap"), st.calls)
        self.assertIn(("page", "mfb1", "fc"), st.calls)
        for cid in ("copy_route_closed", "server_made", "copy_answered", "microvm_own_drives", "drives_reflinked",
                    "copy_own_database"):
            self.assertEqual([x["ok"] for x in self.checks(st, cid)], [True], cid)
        copy = self.copy_sample(st)
        self.assertEqual((copy["server"], copy["image_bytes"]), ("fc", 3000))
        for key in ("capture_ms", "paused_ms", "files_ms", "db_ms", "restore_ms", "server_ms", "restored_connections"):
            self.assertIn(key, copy)
        # Firecracker's (pid 999) and the handler's (998) faults and memory at the page
        self.assertEqual((copy["fc_hugetlb_kib"], copy["fc_minflt"], copy["fc_hwm_kib"]), (9990, 999, 1998))
        self.assertEqual((copy["handler_hugetlb_kib"], copy["handler_minflt"], copy["handler_hwm_kib"]),
                         (9980, 998, 1996))
        # the source is paused until its resume, after the snapshot and the drives' copy
        self.assertGreater(copy["paused_ms"], copy["capture_ms"] + copy["files_ms"])

    def test_an_fc_copy_is_timed_from_its_restore_and_its_console_counted_from_then(self):
        # The quick run of 2026-11-28 had fc copies answer a sign-in with 500: whether
        # their database was still starting is told by these times from the restore
        st = self.stage()
        fork = types.SimpleNamespace(files=["/f"], datadir="/d", logfile=None)

        def bench_fork(method, *a, **k):
            st.calls.append(("fork", method))
            B.timed_answer(lambda counted: (counted(), counted(), 1)[2])   # two refused tries, then the answer
            return fork, 5e6, None
        st.bench.fork = bench_fork
        clock = itertools.count(1000.0, 1.0)
        with mock.patch.object(B.time, "monotonic", lambda: next(clock)):
            c, status = st.make_copy("fc", "snap", 1, 1)
        self.assertEqual(status, "answered")
        timing = [s for s in st.samples if s["kind"] == "copy_timing"]
        self.assertEqual(len(timing), 1)
        t = timing[0]
        self.assertEqual((t["server"], t["method"], t["copy"]), ("fc", "snap", 1))
        self.assertEqual((t["db_check_failed_tries"], t["db_check_answered"], t["db_log_read"]), (2, 1, 0))
        # the database was answered before the restore was asked for; the load and the page after
        self.assertLess(t["db_check_start_ms"], t["db_check_end_ms"])
        self.assertLess(t["db_check_end_ms"], 0)
        self.assertGreater(t["load_end_ms"], 0)
        self.assertGreater(min(t["page_ms"], t["first_response_ms"]), t["load_end_ms"])
        # the console since the restore: not Firecracker's start, but what the copy wrote once restored
        logs = [s for s in st.samples if s["kind"] == "app_log"]
        self.assertEqual([(s["window"], s["firecracker_lines"], s["status_500"], s["error_type"], s["app_lines"])
                          for s in logs], [(B.APP_LOG_WINDOWS["page"], 0, 1, 1, 2)])
        self.assertEqual(c.console_at, os.path.getsize(f"{st.private}/fc-fc-snap-1-1.log"))

    def test_an_fc_copy_whose_page_fails_still_has_its_console_counted(self):
        st = self.stage()
        st.wait_page = lambda c, deadline, src: {"answered": False, "not_ok": 0}
        c, status = st.make_copy("fc", "wal_log", 1, 1)
        self.assertEqual(status, "failed")
        self.assertEqual([s["status_500"] for s in st.samples if s["kind"] == "app_log"], [1])
        self.assertEqual([s["page_ms"] for s in st.samples if s["kind"] == "copy_timing"], [None])

    def test_an_fc_copys_microvm_reaches_its_database_at_its_links_end(self):
        for method, db_fwd in (("dump", ("mfb1", "172.16.0.1:5432", "5432", f"{mf.DB}=copy1", False)),
                               ("snap", ("mfb1", "172.16.0.1:5432", "127.0.0.1:5432", None, True))):
            with self.subTest(method):
                st = self.stage()
                st.make_copy("fc", method, 1, 1)
                self.assertEqual(self.forwarders(st),
                                 [db_fwd, ("mfb1", "127.0.0.1:3000", "172.16.0.2:3080", None, True)])
                # a second server is started in the copy's namespace; a database in the
                # source's server is made from the root namespace
                fork = [i for i, x in enumerate(st.calls) if x[0] == "fork"][0]
                self.assertEqual(st.calls[fork - 1] == ("in", "mfb1"), method == "snap")

    def test_an_fc_both_copy_forks_no_database_and_has_only_its_page_relayed(self):
        st = self.stage()
        st.fc_both = True
        c, status = st.make_copy("fc_both", B.IN_VM, 1, 1)
        self.assertEqual(status, "answered")
        self.assertFalse([x for x in st.calls if x[0] == "fork"])
        self.assertEqual(self.forwarders(st), [("mfb1", "127.0.0.1:3000", "172.16.0.2:3080", None, True)])
        self.assertEqual((c.pg.sock, c.pg.ns), (B.FC_GUEST, "mfb1"))
        self.assertNotIn("db_ms", self.copy_sample(st))
        self.assertEqual([x["ok"] for x in self.checks(st, "method_outcome")], [True])

    def test_drives_fallen_back_to_a_full_copy_fail_drives_reflinked(self):
        st = self.stage(du="     Total   Exclusive  Set shared  Filename\n  30000000   30000000           0  /x\n")
        st.make_copy("fc", "dump", 1, 1)
        self.assertEqual([(x["ok"], x["drive_exclusive_bytes"]) for x in self.checks(st, "drives_reflinked")],
                         [(False, 30000000)])

    def test_a_copy_holding_the_sources_drive_fails_microvm_own_drives(self):
        st = self.stage()
        self.open_files = [f"{st.prof.app_root}/copy1/rootfs.ext4", f"{st.prof.app_root}/copy1/cfg.ext4",
                           "/data/app/x/fcsrc1/app.ext4"]
        st.make_copy("fc", "dump", 1, 1)
        self.assertEqual([(x["ok"], x["drives_outside_copy"]) for x in self.checks(st, "microvm_own_drives")],
                         [(False, 1)])

    def test_a_microVM_copys_pss_leaves_its_uffd_handler_out_and_records_it_apart(self):
        # The handler (998) runs in the copy's namespace beside its Firecracker (999); its
        # PSS is the page cache of the snapshot's memory, which the guest's hugetlb pages
        # hold again, so the copy's PSS that is summed with hugetlb must not hold it.
        mib = 2**20
        pss = {998: 300 * mib, 999: 40 * mib, 5: 10 * mib, 1: 2 * mib}   # 1: the fc copy's forwarder
        for server, method, copy, handler in (("fc", "dump", 52.0, 300.0), ("criu", "snap", 50.0, 0.0)):
            st = self.stage()   # which patches both, so they are patched again after it
            with self.subTest(server), \
                    mock.patch.object(B, "netns_pids", lambda ns: [998, 999, 5] if server == "fc" else [999, 5]), \
                    mock.patch.object(B, "pss_bytes", lambda pids: sum(pss.get(p, 0) for p in set(pids))):
                st.make_copy(server, method, 1, 1)
                s = self.copy_sample(st)
                self.assertEqual((s["pss_mib"], s["handler_pss_mib"]), (copy, handler))

    def test_a_restored_copy_gets_the_ports_of_the_connections_its_restore_brought_back(self):
        # criu restores the process's end of the source's pairs, fc's microVM is their peer;
        # fc_both restores its database too: from before[0], through make_copy
        pairs = {("127.0.0.1:40001", "127.0.0.1:40002")}   # (local, peer)
        for server, method, want in (("criu", "snap", {40001}), ("fc", "dump", {40002}),
                                     ("fc_both", B.IN_VM, set())):
            with self.subTest(server):
                st = self.stage()
                st.fc_both = server == "fc_both"
                st.src_pairs = lambda src: set(pairs)
                c, status = st.make_copy(server, method, 1, 1)
                self.assertEqual((status, c.restored_ports), ("answered", want))

    def test_a_failed_snapshot_resumes_the_source_and_forks_nothing(self):
        for step in ("/snapshot/create", "/vm"):
            with self.subTest(step):
                st = self.stage(fc_fail=step)
                c, status = st.make_copy("fc", "dump", 1, 1)
                self.assertEqual(status, "failed")
                self.assertFalse([x for x in st.calls if x[0] in ("fork", "microvm", "page")])
                if step == "/snapshot/create":
                    self.assertEqual([x[1:] for x in st.calls if x[0] == "source-api"][-1], ("/vm", "Resumed"))
                self.assertEqual([(x["ok"], x["step"]) for x in self.checks(st, "server_made")], [(False, "snapshot")])
                un = [s for s in st.samples if s["kind"] == "unavailable"]
                self.assertEqual([(s["reason"], s["command"]) for s in un],
                                 [("Firecracker's snapshot failed", B.SERVER_COMMANDS[("fc", "snapshot")])])

    # -- Neon

    def test_a_neon_copy_by_criu_dumps_the_neon_source_in_its_namespace_and_forks_its_branch(self):
        st = self.stage()
        st.bench = None   # the source server's bench is closed by then
        c, status = st.make_copy("criu", B.NEON, 1, 1)
        self.assertEqual(status, "answered")
        dump = st.calls.index(("run", "criu", "dump", "555"))
        self.assertEqual(st.calls[dump - 1], ("in", "mfbs3"))
        app_root = st.prof.app_root
        self.assertIn(("snapshot", f"{app_root}/copy1", f"{app_root}/nlive"), st.calls)
        fork = st.calls.index(("neon-fork", "tl-nsrc1", "copy1"))
        self.assertEqual(st.calls[fork - 1], ("in", B.ROOT_NS))
        self.assertEqual(self.forwarders(st), [("mfb1", "5432", "55501", None, False)])
        self.assertIn(("page", "mfb1", "process"), st.calls)
        self.assertEqual((type(c.pg), c.pg.port, c.pg.db), (B.NeonPg, 55501, mf.DB))
        copy = self.copy_sample(st)
        self.assertEqual((copy["method"], copy["db_ms"], copy["neon_branch_bytes"], copy["container_writable_bytes"],
                          copy["exclusive_bytes"]), (B.NEON, 7.0, 600, 4096, 4696))
        self.assertIn(("components", "tl-copy1"), st.calls)
        self.assertEqual([x["ok"] for x in self.checks(st, "method_outcome")], [True])

    def test_a_neon_copy_by_fc_snapshots_the_neon_microvm_source_and_reaches_its_compute(self):
        st = self.stage()
        st.bench = None
        c, status = st.make_copy("fc", B.NEON, 1, 2)
        self.assertEqual(status, "answered")
        self.assertIn(("neon-fork", "tl-nsrc2", "copy2"), st.calls)
        self.assertEqual(self.forwarders(st), [("mfb2", "172.16.0.1:5432", "55501", None, False),
                                               ("mfb2", "127.0.0.1:3000", "172.16.0.2:3080", None, True)])
        self.assertIn(("page", "mfb2", "fc"), st.calls)
        self.assertEqual((type(c.pg), c.pg.port), (B.NeonPg, 55501))
        self.assertEqual(len([x for x in st.calls if x[0] == "source-api"]), 3)
        self.assertEqual(self.copy_sample(st)["neon_branch_bytes"], 600)

    def test_a_neon_fork_that_fails_is_reported_with_neons_command(self):
        st = self.stage()
        st.bench = None
        st.neon.fork = lambda parent, name, deadline_s: (None, None, "HTTP 500")
        with mock.patch.object(B, "CopyServer") as cs:
            c, status = st.make_copy("cold", B.NEON, 1, 1)
        cs.assert_not_called()
        self.assertEqual(status, "failed")
        self.assertEqual([x["ok"] for x in self.checks(st, "method_outcome")], [False])
        un = [s for s in st.samples if s["kind"] == "unavailable"]
        self.assertEqual([(s["sqlstate"], s["reason"], s["command"]) for s in un],
                         [("none", B.public_reason(None), B.COMMANDS[B.NEON])])

    def test_a_criu_restore_uses_its_sources_folder_and_log(self):
        st = self.stage()
        for method, live, log in (("snap", "live", "/data/private/x/server-001.log"),
                                  (B.NEON, "nlive", "/data/private/x/server-002.log")):
            with self.subTest(method):
                c = B.Copy("criu", method, 1, 1)
                seen = []
                with mock.patch.object(B, "criu_restore_cmd", lambda *a: seen.append(a) or ["true"]), \
                        mock.patch.object(B.subprocess, "run", lambda *a, **k: types.SimpleNamespace(returncode=1,
                                                                                                    stderr="")):
                    B.StageB.criu_restore(st, c, "/img", os.devnull)
                self.assertEqual((seen[0][2], seen[0][4]), (f"{st.prof.app_root}/{live}", log))

    def test_a_source_that_no_longer_keeps_the_session_fails_the_pair_before_its_window(self):
        for server, method in (("cold", "dump"), ("criu", "snap"), ("fc", "snap"), ("cold", B.NEON)):
            with self.subTest(server=server, method=method):
                st = self.stage()
                st.warm_source = lambda src: False
                c, status = st.make_copy(server, method, 1, 1)
                self.assertEqual(status, "failed")
                self.assertEqual([x["ok"] for x in self.checks(st, "source_session_kept")], [False])
                self.assertFalse([x for x in st.calls if x[0] in ("fork", "neon-fork", "source-api", "page")])

    def test_a_copy_that_did_not_keep_the_session_has_no_page_time(self):
        for server, method in (("cold", "dump"), ("criu", "snap"), ("fc", "snap"), ("fc_both", B.IN_VM)):
            for kept in (1, 0):
                with self.subTest(server=server, method=method, kept=kept):
                    st = self.stage()
                    t_page = []

                    def wait_page(c, deadline, src, kept=kept):
                        t_page.append(B.time.monotonic())
                        res = {"answered": True, "first": t_page[0], "not_ok": 0, "kept": kept}
                        return {**res, "t": t_page[0]} if kept else res
                    st.wait_page = wait_page
                    with mock.patch.object(B, "CopyServer") as cs:
                        cs.return_value.alive.return_value = True
                        c, status = st.make_copy(server, method, 1, 1)
                    self.assertEqual(status, "answered")
                    row = self.copy_sample(st)
                    self.assertEqual((row["session_kept"], "page_ms" in row, "server_ms" in row),
                                     (kept, bool(kept), bool(kept)))

    def test_a_failed_restore_of_a_microvm_is_reported_and_waits_for_no_page(self):
        # the load refused, or the copy's uffd handler not listening: no Firecracker starts then
        for fail, started in (("restore", True), ("handler", False)):
            with self.subTest(fail):
                st = self.stage(fc_fail=fail)
                c, status = st.make_copy("fc_both", B.IN_VM, 1, 1)
                self.assertEqual(status, "failed")
                self.assertEqual([(x["ok"], x["step"]) for x in self.checks(st, "server_made")], [(False, "restore")])
                self.assertFalse([x for x in st.calls if x[0] == "page"])
                self.assertEqual(any(x[0] == "microvm" for x in st.calls), started)
                self.assertIsNotNone(c.server)   # left for remove_copy to stop


# Stand-ins for net.sh's Docker probes, each a Python script on PATH. FAKE_* in the
# environment and the files in $FAKE_ST set what they answer.
DOCKER_FAKE = """
import os, sys
st, a = os.environ["FAKE_ST"], sys.argv[1:]
with open(os.path.join(st, "docker.log"), "a") as f:
    f.write(" ".join(a) + "\\n")
if a[:2] == ["image", "inspect"]:
    sys.exit(os.environ.get("FAKE_IMAGE") == "0")
if a[0] != "run":
    sys.exit(0)
net = a[a.index("--network") + 1]
if os.environ.get("FAKE_BROKEN") == net:
    sys.exit(125)   # no container runs on that network
if "-d" in a:
    port = a[a.index("-p") + 1].split(":")[1]
    open(os.path.join(st, "listening-" + port), "w").close()
    sys.exit(0)
script = a[a.index("-c") + 1]
if "mfpong" in script:
    sys.exit(0)     # the control: a container reaching another
sys.exit(0 if os.environ.get("FAKE_EGRESS") == net else 1)
"""

TIMEOUT_FAKE = """
import os, subprocess, sys
st, cmd = os.environ["FAKE_ST"], sys.argv[2:]
if cmd[0] == "bash" and "127.0.0.1" in cmd[2]:
    # a published-port control: answered when a container listens on that port
    port = cmd[2].split("127.0.0.1 ")[1].split(" ")[0].split(";")[0]
    sys.exit(0 if os.path.exists(os.path.join(st, "listening-" + port)) else 1)
if cmd[0] == "ip":
    sys.exit(0 if "mfpong" in " ".join(cmd) else 1)   # the namespace: its control answers
sys.exit(subprocess.call(cmd))
"""

SYSTEMCTL_FAKE = """
import os, sys
sys.exit(os.environ.get("FAKE_ACTIVE") == "0")
"""

IP_FAKE = "import sys\nsys.exit(0)\n"

NSFWD_FAKE = "import time\nprint('ready', flush=True)\ntime.sleep(3)\n"


class DockerProbes(unittest.TestCase):
    """net.sh check's Docker probes, run with Docker, systemctl, ip and timeout replaced:
    required once the Neon setup is done, and a probe on a network where no container ran
    is not taken for blocked."""

    def run_probes(self, marked=True, docker=True, **fake):
        with open(os.path.join(SLICE, "guest", "net.sh")) as f:
            whole = f.read()
        func = re.search(r"^docker_probes\(\) \{\n.*?^\}\n", whole, re.M | re.S).group(0)
        probe = re.search(r"^    probe\(\) \{.*?^    \}\n", whole, re.M | re.S).group(0)
        # macOS's bash 3.2 has no named descriptors ({fwd}); the VM's has. Fd 9 stands in.
        func = func.replace("{fwd}", "9").replace('"$fwd"', "9")
        tmp = tempfile.mkdtemp(prefix="mf-docker-probes.")
        self.addCleanup(shutil.rmtree, tmp)
        bin_dir, marks, here, st = (os.path.join(tmp, d) for d in ("bin", "marks", "here", "st"))
        for d in (bin_dir, marks, here, st):
            os.makedirs(d)
        fakes = {"timeout": TIMEOUT_FAKE, "systemctl": SYSTEMCTL_FAKE, "ip": IP_FAKE}
        if docker:
            fakes["docker"] = DOCKER_FAKE
        for name, text in fakes.items():
            path = os.path.join(bin_dir, name)
            with open(path, "w") as f:
                f.write(f"#!{sys.executable}\n{text}")
            os.chmod(path, 0o755)
        with open(os.path.join(here, "nsfwd.py"), "w") as f:
            f.write(NSFWD_FAKE)
        if marked:
            open(os.path.join(marks, "setup-b-neon-k1"), "w").close()
        script = (f"ok=1\nMARKS={marks}\nHERE={here}\nPROBE_IMAGE=built-compute\n{probe}{func}"
                  "docker_probes\necho \"ok=$ok\"\n")
        env = {"PATH": f"{bin_dir}:{os.path.dirname(sys.executable)}:/usr/bin:/bin", "FAKE_ST": st,
               **{f"FAKE_{k.upper()}": v for k, v in fake.items()}}
        r = subprocess.run(["bash", "-c", script], capture_output=True, text=True, env=env, timeout=120)
        lines = r.stdout.splitlines()
        return lines[:-1], lines[-1] == "ok=1"

    def test_with_docker_the_image_and_no_egress_every_probe_is_blocked_and_every_control_answers(self):
        lines, ok = self.run_probes()
        self.assertTrue(ok, lines)
        self.assertEqual(sorted(x for x in lines if x.startswith("control")),
                         ["control bridge-published-port: answered", "control container-to-container: answered",
                          "control namespace-forward: answered", "control published-port: answered"])
        self.assertEqual(sum(1 for x in lines if x.endswith(": blocked")), 6)

    def test_once_the_neon_setup_is_done_the_probes_cannot_be_skipped(self):
        for fake in ({"docker": False}, {"active": "0"}, {"image": "0"}):
            with self.subTest(fake=fake):
                lines, ok = self.run_probes(**fake)
                self.assertEqual((lines, ok), (["docker probes: not run, though the Neon setup is done"], False))

    def test_without_the_neon_setup_no_docker_is_not_a_failure(self):
        for fake in ({"docker": False}, {"image": "0"}):
            with self.subTest(fake=fake):
                lines, ok = self.run_probes(marked=False, **fake)
                self.assertEqual((lines, ok), (["docker probes: none, no Neon setup"], True))

    def test_a_network_where_no_container_runs_fails_its_control(self):
        for net, control in (("bridge", "bridge-published-port"), ("mfprobe", "published-port")):
            with self.subTest(net=net):
                lines, ok = self.run_probes(broken=net)
                self.assertFalse(ok)
                self.assertIn(f"control {control}: no answer", lines)
                # its probes read blocked, which alone would have passed
                self.assertIn(f"probe container-{net}-tcp as root: blocked", lines)

    def test_a_container_that_reaches_out_fails_the_check(self):
        for net in ("bridge", "mfprobe"):
            with self.subTest(net=net):
                lines, ok = self.run_probes(egress=net)
                self.assertFalse(ok)
                self.assertIn(f"probe container-{net}-tcp as root: reached", lines)


# ---------------------------------------------------------------- the sessions

class Clock:
    """time.monotonic and time.sleep on a clock of the test's own."""

    def __init__(self):
        self.t = 1000.0

    def monotonic(self):
        return self.t

    def sleep(self, s):
        self.t += s


def run_session_guard_misses(tree):
    """Calls of run_session in tree that sign in outside StageB.sign_in: each as the
    name of the function it is in. A call with login=False does not sign in."""
    out = []
    for f in ast.walk(tree):
        if isinstance(f, ast.FunctionDef) and f.name != "sign_in":
            for c in calls(f, "run_session"):
                if not any(k.arg == "login" and isinstance(k.value, ast.Constant) and k.value.value is False
                           for k in c.keywords):
                    out.append(f.name)
    return out


def source_sign_ins(tree):
    """The functions in tree that sign in through a client of their own, by source_sign_in
    or directly: a source's sign-in, whose cookies are kept."""
    return [f for f in ast.walk(tree) if isinstance(f, ast.FunctionDef) and f.name != "source_sign_in"
            and (list(calls(f, "source_sign_in")) or any(c.args for c in calls(f, "sign_in")))]


def source_sign_ins_not_kept(tree):
    """Those of them that do not pass the client to keep_session."""
    return [f.name for f in source_sign_ins(tree) if not list(calls(f, "keep_session"))]


def source_sign_ins_unrecorded(tree):
    """Those of them that sign in or check the session themselves, so without
    source_sign_in's records of the database's rows and of each step."""
    return [f.name for f in source_sign_ins(tree)
            if any(c.args for c in calls(f, "sign_in")) or list(calls(f, "session_ok"))]


class SourceSamples(unittest.TestCase):
    """Each kind of source's sample, written once it has signed in: the process source
    (phase_source), a microVM source (start_microvm_source) and a Neon process source
    (start_neon_process_source) each record their own server's huge_pages setting and
    are followed by db_no_hugetlb, whose failure is recorded and the source still used."""

    HELD = {"postgres_processes": 5, "postgres_unread": 0, "postgres_hugetlb_kib": 2048, "postgres_hugetlb_areas": 1}

    class Pg:
        """A source's database, answering the huge_pages setting it was given."""

        def __init__(self, answer):
            self.answer, self.asked = answer, 0

        def rows(self, sql, db=None):
            if "huge_pages" not in sql or db != "postgres":
                raise AssertionError("only the setting is read here")
            self.asked += 1
            return [[self.answer]]

    class Server:
        def __init__(self, *a, **k):
            pass

        def start(self):
            pass

        def init_pid(self):
            pass

        def wait_ready(self, path):
            pass

        def pids(self):
            return []

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-stage-b-source.")
        self.addCleanup(shutil.rmtree, self.root)
        self.given = []

        def snapshot(src, dst):
            os.makedirs(dst)
            for name in ("pg_hba.conf", "pg_ident.conf"):
                with open(os.path.join(dst, name), "w") as f:
                    f.write("")
        for target, name, value in (
                (B, "say", lambda msg: None), (mf, "say", lambda msg: None), (B, "note", lambda msg: None),
                (mf, "btrfs_snapshot", snapshot), (mf, "settle", lambda: None), (B, "http_client", lambda: object()),
                (B.nouring, "report", lambda *a: None), (B, "app_uid", lambda: 0),
                (B, "app_user", lambda report: (True, {})), (B, "io_uring_off", lambda report: (True, {})),
                (B, "timed_fingerprint", lambda pg: ({"a.t": (1, 1, 1)}, 1.0)),
                (B, "shared_buffers_bytes", lambda pg: 2**27), (B, "meminfo_available", lambda: 2**31),
                (B, "remove_tree", lambda p: None), (B, "in_netns", lambda ns: contextlib.nullcontext()),
                (B, "netns", lambda *a, check=True: types.SimpleNamespace(stdout="", stderr="", returncode=0)),
                (B, "copy_route_facts", lambda out, rc: (True, {})), (B, "SourceServer", self.Server),
                (B, "db_hugetlb_facts", lambda setting, expected: self.given.append((setting, expected))
                 or (False, dict(self.HELD)))):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)

    def stage(self):
        st = B.StageB.__new__(B.StageB)
        st.CHECK_IDS = B.CHECK_IDS_B
        st.checks, st.samples, st.sources, st.servers = [], [], {}, 0
        st.prof = types.SimpleNamespace(pg_root=os.path.join(self.root, "pg"), app_root=os.path.join(self.root, "app"),
                                        p={"ready_path": "/"})
        st.private, st.sec, st.local_buffers = self.root, None, 2**27
        st.pg = types.SimpleNamespace(start=lambda d: None)
        st.new_server = self.Server
        st.source_sign_in = lambda *a, **k: True
        st.keep_session = lambda src, client: None
        st.src_backends = lambda src: [1, 2]
        st.start_forwarder = lambda *a: object()
        return st

    def assert_recorded(self, st, pg, want, where):
        self.assertEqual(pg.asked, 1)
        (sample,) = [s for s in st.samples if s["kind"] == "source"]
        self.assertEqual({k: sample.get(k) for k in ("server", "method", "huge_pages_setting")},
                         {"server": where["server"], "method": where.get("method"), "huge_pages_setting": want})
        (chk,) = [c for c in st.checks if c["check"] == "db_no_hugetlb"]
        self.assertEqual(chk, {"check": "db_no_hugetlb", "ok": False, **where, **self.HELD})
        # checked against the setting just read; a server in this VM unless it is fc_both's
        self.assertEqual(self.given, [(want, where["server"] != "fc_both")])

    def test_the_process_source_records_its_servers_setting_and_is_checked_for_hugetlb(self):
        st = self.stage()
        pg = self.Pg("off")
        with mock.patch.object(B, "PgAt", lambda sock, db, **k: pg if (sock, db) == (mf.SOCK, mf.DB) else None):
            st.phase_source()
        self.assert_recorded(st, pg, 0, {"server": "process"})
        self.assertIs(st.sources["process"].pg, pg)   # the source is still used

    def test_a_microvm_source_records_its_own_servers_setting_and_is_checked_for_hugetlb(self):
        st = self.stage()
        pg = self.Pg("try")
        st.open_source_ns = lambda src: None
        st.build_source_drives = lambda server, folder: 2**30
        st.source_vm = lambda src, config, console: setattr(src, "vm", types.SimpleNamespace(start=lambda *a: None))
        st.wait_ready = lambda src, pg, t0: time.monotonic()
        st.console_report = lambda vm: None
        src = B.Source("fc_both", "mfbs1")
        src.dir = os.path.join(self.root, "fcsrc")
        with mock.patch.object(B, "PgAt", lambda *a, **k: pg):   # the database in the microVM
            self.assertTrue(st.start_microvm_source(src))
        self.assert_recorded(st, pg, 1, {"server": "fc_both"})

    def test_a_neon_process_source_records_its_computes_setting_and_is_checked_for_hugetlb(self):
        st = self.stage()
        src = B.Source("process", "nsrc1", neon=True)
        src.pg = pg = self.Pg("on")
        self.assertTrue(st.start_neon_process_source(src))
        self.assert_recorded(st, pg, 2, {"server": "process", "method": B.NEON})


class Sessions(unittest.TestCase):
    """Stage B's sign-ins: all of them under one budget over the run, the kept cookies
    refreshed, and no sign-in in a copy's timed window."""

    def setUp(self):
        self.clock = Clock()
        for target, name, value in ((B.time, "monotonic", self.clock.monotonic), (B.time, "sleep", self.clock.sleep),
                                    (B, "say", lambda msg: None), (mf, "say", lambda msg: None),
                                    (B, "note", lambda msg: None)):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)

    def stage(self):
        st = B.StageB.__new__(B.StageB)
        st.checks, st.samples, st.sign_ins, st.sources = [], [], [], {}
        st.prof = types.SimpleNamespace(p={"session": {"login": {"http": {"path": "/in", "json": {"u": "x"}}},
                                                       "steps": [{"path": "/a"}, {"path": "/w", "workspace": True}]}})
        st.creds, st.sec = {}, {}
        st.ws_index, st.ws_step = 2, {"path": "/w", "workspace": True}
        return st

    def fake_client(self, answers, sent):
        """session_http.Client answering each request with the next of answers (a status,
        or OSError), the last one again once they run out; sent gets the cookies of each."""
        clock = self.clock

        class FakeClient:
            def __init__(cl, base_url, timeout=None):
                cl.cookies, cl.origin = {}, base_url

            def request(cl, method, path, body=None, headers=None, deadline=None):
                clock.t += 0.1
                sent.append(dict(cl.cookies))
                a = answers.pop(0) if len(answers) > 1 else answers[0]
                if a is OSError:
                    raise OSError("refused")
                if a == 200:
                    cl.cookies["s"] = cl.cookies.get("s", "") + "+"   # a session renewed on each page
                return a, [], b"", 1.0
        return mock.patch.object(B.session_http, "Client", FakeClient)

    # -- the budget

    def test_the_windows_count_is_the_most_times_in_any_span(self):
        self.assertEqual([B.most_in_window(t, 60.0) for t in ([], [5.0], [0.0, 30.0, 59.9], [0.0, 30.0, 60.0],
                                                               [100.0, 0.0, 50.0, 90.0])], [0, 1, 3, 2, 3])

    def test_sign_ins_wait_for_the_budget_so_the_run_stays_under_the_limit(self):
        st, begun = self.stage(), []

        def run_session(*a, **k):
            begun.append(self.clock.t)
            self.clock.t += 10.0   # a slow login: the budget counts from its end
            return []
        with mock.patch.object(B.session_http, "run_session", run_session):
            for _ in range(7):
                st.sign_in()
        self.assertEqual(len(begun), 7)
        self.assertEqual(len(st.sign_ins), 7)
        self.assertLess(B.most_in_window(begun, B.SIGN_IN_LIMIT[1]), B.SIGN_IN_LIMIT[0])
        # each sign-in begins a budget's span after the end of the one two before it
        self.assertTrue(all(begun[i] - (begun[i - 2] + 10.0) >= B.SIGN_IN_BUDGET[1] for i in range(2, 7)))

    # -- each source's records of its sign-in

    SECRET = "visitor-login-value"
    STEPS = [{"step": "A", "status": 200, "expect_status": 200, "expect_items": None, "items": None},
             {"step": "B", "status": 500, "expect_status": 200, "expect_items": 3, "items": 3},
             {"step": "C", "status": 200, "expect_status": 200, "expect_items": 3, "items": 2},
             {"step": "D", "status": 0, "expect_status": 200, "expect_items": None, "items": None,
              "capture_failed": True}]

    def signed_in_sources(self, unreadable=()):
        """Stage B's three kinds of source sign-in, as the process source, a microVM source
        and a Neon source call it, with every step's record carrying a header, a body and
        a path that name the visitor; a source in unreadable has a database that cannot be
        read. Returns (stage, verdicts)."""
        st = self.stage()
        st.CHECK_IDS = B.CHECK_IDS_B
        st.golden_fp = {"a.t": (4, 10, 11), "a.u": (2, 5, 6), "a.v": (1, 1, 1)}
        st.pre_seed_fp = {"a.t": (2, 9, 11), "a.u": (2, 5, 6), "a.v": (1, 1, 1)}   # the seed wrote a.t
        recs = [dict(r, headers=[("set-cookie", self.SECRET)], body=self.SECRET.encode(), spec={"json": self.SECRET})
                for r in self.STEPS]

        def counts(pg):
            st.order.append("rows")
            if pg in unreadable:
                raise OSError("could not connect")
            return {"a.t": 2, "a.u": 2}   # a.v missing, a.t two rows short
        def run_session(*a, **k):
            st.order.append("sign-in")
            return [dict(r) for r in recs]
        verdicts, st.order = [], []
        st.failure_state = lambda *a, **k: {"server_running": 1}
        with mock.patch.object(B, "row_counts", counts), \
                mock.patch.object(B, "fingerprint", lambda pg, only=None: {"a.t": (2, 9, 11)}), \
                mock.patch.object(B, "in_netns", lambda ns: contextlib.nullcontext()), \
                mock.patch.object(B.session_http, "run_session", run_session):
            for where, server, key, pg in (({"source": 1}, "process", {}, "pg-process"),
                                           ({"source": "fc_both"}, "fc_both", {}, "pg-fc_both"),
                                           ({"source": "process", "method": "neon"}, "process", {"method": "neon"},
                                            "pg-neon")):
                verdicts.append(st.source_sign_in(where, server, key, pg, object(), ns="ns-x"))
        return st, verdicts

    def test_every_source_records_each_sign_in_step_as_numbers_and_letters_only(self):
        st, verdicts = self.signed_in_sources()
        self.assertEqual(verdicts, [False, False, False])
        steps = [s for s in st.samples if s["kind"] == "sign_in_step"]
        by_source = collections.Counter((s["server"], s.get("method")) for s in steps)
        self.assertEqual(by_source, {("process", None): 4, ("fc_both", None): 4, ("process", "neon"): 4})
        self.assertEqual([(s["step"], s["status"], s["expect_status"], s["count_expected"], s["count_matched"],
                           s["capture_failed"]) for s in steps[:4]],
                         [("A", 200, 200, 0, 1, 0), ("B", 500, 200, 1, 1, 0), ("C", 200, 200, 1, 0, 0),
                          ("D", 0, 200, 0, 1, 1)])
        self.assertEqual([c["failing"] for c in st.checks if c["check"] == "session_steps"], [3, 3, 3])

    def test_every_source_records_its_databases_rows_before_signing_in_as_counts(self):
        st, _ = self.signed_in_sources(unreadable=("pg-neon",))
        rows = [s for s in st.samples if s["kind"] == "source_rows"]
        self.assertEqual([(s["server"], s.get("method"), s["read"]) for s in rows],
                         [("process", None, 1), ("fc_both", None, 1), ("process", "neon", 0)])
        kinds = [s["kind"] for s in st.samples if s["kind"] in ("source_rows", "sign_in_step")]
        self.assertEqual(kinds, (["source_rows"] + ["sign_in_step"] * 4) * 3)
        self.assertEqual(st.order, ["rows", "sign-in"] * 3)   # each database read before its sign-in
        self.assertEqual({k: rows[0][k] for k in ("tables", "golden_tables", "tables_missing", "tables_fewer_rows",
                                                  "rows_fewer", "tables_more_rows", "seeded_known", "seeded_tables",
                                                  "seeded_missing", "seeded_fewer_rows", "seeded_rows_golden",
                                                  "seeded_rows", "seeded_same", "seeded_same_without_time")},
                         {"tables": 2, "golden_tables": 3, "tables_missing": 1, "tables_fewer_rows": 1, "rows_fewer": 2,
                          "tables_more_rows": 0, "seeded_known": 1, "seeded_tables": 1, "seeded_missing": 0,
                          "seeded_fewer_rows": 1, "seeded_rows_golden": 4, "seeded_rows": 2, "seeded_same": 0,
                          "seeded_same_without_time": 0})
        self.assertEqual(set(rows[2]) - {"kind", "server", "method"},
                         {"read", "golden_tables", "seeded_known", "seeded_tables", "seeded_rows_golden"})

    def test_the_sources_records_hold_no_string_but_their_kind_server_method_and_step_letter(self):
        st, _ = self.signed_in_sources(unreadable=("pg-neon",))
        allowed = {"sign_in_step", "source_rows", "process", "fc_both", B.NEON} | set(B.session_http.LETTERS)
        recs = [s for s in st.samples if s["kind"] in ("sign_in_step", "source_rows")]
        self.assertEqual(len(recs), 15)
        for s in recs:
            for k, v in s.items():
                with self.subTest(kind=s["kind"], key=k):
                    if isinstance(v, str):
                        self.assertIn(v, allowed)
                        self.assertTrue(k in ("kind", "server", "method", "step"))
                    else:
                        self.assertIs(type(v), int)
        self.assertNotIn(self.SECRET, json.dumps(st.samples))

    def test_a_step_record_never_carries_an_unexpected_value(self):
        odd = {"step": "AB", "status": None, "expect_status": "200", "expect_items": None, "items": None,
               "capture_failed": "yes"}
        self.assertEqual(B.step_record(odd), {"step": None, "status": -1, "expect_status": -1, "ms": -1,
                                              "count_expected": 0, "count_matched": 1, "capture_failed": 1})
        # a step's time in whole milliseconds, -1 for one not requested or of another type
        self.assertEqual([B.step_record(dict(odd, ms=v))["ms"] for v in (12.6, 3, None, True, "9")],
                         [13, 3, -1, -1, -1])

    def test_no_source_signs_in_without_its_records(self):
        tree = ast.parse(SRC)
        self.assertEqual(sorted(f.name for f in source_sign_ins(tree)),
                         ["phase_source", "start_microvm_source", "start_neon_process_source"])
        self.assertEqual(source_sign_ins_unrecorded(tree), [])
        # the guard catches the form every source used before the records
        old = "def f(self):\n    recs = self.sign_in(client)\n    if not self.session_ok({}, recs):\n        return\n"
        self.assertEqual(source_sign_ins_unrecorded(ast.parse(old)), ["f"])

    def test_a_failed_sign_in_counts_too(self):
        st = self.stage()
        with mock.patch.object(B.session_http, "run_session", mock.Mock(side_effect=OSError("refused"))):
            with self.assertRaises(B.SessionFailed):
                st.sign_in()
        self.assertEqual(st.sign_ins, [self.clock.t])

    def test_the_runs_sign_ins_are_checked_against_the_limit_and_reported(self):
        for times, ok in (([0.0, 65.0, 130.0], True), ([0.0, 30.0, 59.0], False)):
            with self.subTest(times=times), mock.patch.object(mf.StageA, "write_outputs", lambda self: None):
                st = self.stage()
                st.CHECK_IDS = B.CHECK_IDS_B
                st.sign_ins = list(times)
                st.write_outputs()
                self.assertEqual([(c["ok"], c["sign_ins"]) for c in st.checks if c["check"] == "sign_ins_under_limit"],
                                 [(ok, 3)])
                self.assertEqual([x["count"] for x in st.samples if x["kind"] == "sign_ins"], [3])

    def test_the_run_records_its_bounds_and_the_longest_request_query_and_fingerprint(self):
        B.LONGEST.update(step_ms=0, query_ms=0, fingerprint_ms=[])
        self.addCleanup(B.LONGEST.update, step_ms=0, query_ms=0, fingerprint_ms=[])

        class Client:
            def __init__(cl, base_url, timeout):
                cl.ms = iter((812.4, 20.0))

            def request(cl, *a, **k):
                return 200, [], b"", next(cl.ms)
        with mock.patch.object(B.session_http, "Client", Client):
            client = B.http_client()
            client.request("GET", "/a")
            client.request("GET", "/b")
        with mock.patch.object(B, "run_group", lambda *a, **k: (self.clock.sleep(4.21), types.SimpleNamespace(
                returncode=0, stdout="1\n", stderr=""))[1]):
            B.psql_rows(["psql"], "SELECT 1", 5)
        for ms in (3.9, 0.5):
            with mock.patch.object(mf, "fingerprint", lambda pg, ms=ms, **kw: self.clock.sleep(ms) or {}):
                B.fingerprint(None)
        self.assertEqual(B.bounds_record(), {"request_s": B.REQUEST_S, "query_s": B.QUERY_S, "longest_step_ms": 812,
                                             "longest_query_ms": 4210, "longest_fingerprint_ms": 3900,
                                             "fingerprints": 2})
        with mock.patch.object(mf.StageA, "write_outputs", lambda self: None):
            st = self.stage()
            st.CHECK_IDS = B.CHECK_IDS_B
            st.write_outputs()
        self.assertEqual([x for x in st.samples if x["kind"] == "bounds"], [{"kind": "bounds", **B.bounds_record()}])
        self.assertEqual([x["ms"] for x in st.samples if x["kind"] == "fingerprint_time"], [3900, 500])
        # a psql call that did not end is no measure of how long one takes
        def hung(*a, **k):
            self.clock.sleep(100)
            raise subprocess.TimeoutExpired("psql", 12)
        with mock.patch.object(B, "run_group", hung), self.assertRaises(B.DbUnread):
            B.psql_rows(["psql"], "SELECT 1", 5)
        self.assertEqual(B.LONGEST["query_ms"], 4210)
        lines = B.summary_b(summary_samples(), [], "full").splitlines()
        self.assertIn("Bounds: 30 s for each socket operation of a request (the longest answered request took 812 ms), "
                      "300 s for a psql call's connection and each statement (the longest call took 4210 ms; the "
                      "longest of 14 fingerprints 3900 ms).", lines)

    def test_stage_b_signs_in_only_through_its_budget(self):
        self.assertEqual(run_session_guard_misses(ast.parse(SRC)), [])
        # the guard scans the real calls, and catches one that signs in on its own
        self.assertGreaterEqual(sum(1 for _ in calls(ast.parse(SRC), "run_session")), 2)
        bad = "def f():\n    session_http.run_session(p, u, c, client=x)\n"
        self.assertEqual(run_session_guard_misses(ast.parse(bad)), ["f"])

    def test_without_login_the_session_runs_its_steps_on_the_clients_cookies(self):
        paths = []

        class Recorder:
            origin = "http://x"
            cookies = {"s": "1"}

            def request(self, method, path, body=None, headers=None):
                paths.append(path)
                return 200, [], b"", 1.0
        prof = self.stage().prof.p
        for login, want in ((True, ["/in", "/a", "/w"]), (False, ["/a", "/w"])):
            with self.subTest(login=login):
                paths.clear()
                recs = B.session_http.run_session(prof, "http://x", {}, client=Recorder(), login=login)
                self.assertEqual((paths, len(recs)), (want, len(want)))

    # -- the kept cookies

    def test_the_source_keeps_the_session_only_when_its_page_comes(self):
        for answer, kept, cookies in ((200, True, {"s": "1+"}), (401, False, {"s": "1"}), (OSError, False, {"s": "1"})):
            with self.subTest(answer=answer):
                st, sent = self.stage(), []
                src = B.Source("process")
                src.cookies = {"s": "1"}
                with self.fake_client([answer], sent):
                    self.assertEqual(st.warm_source(src), kept)
                self.assertEqual((sent, src.cookies), ([{"s": "1"}], cookies))

    def test_after_a_sign_in_a_source_on_the_same_database_that_lost_its_session_takes_the_new_one(self):
        for still_kept, want in ((True, {"s": "old"}), (False, {"s": "new"})):
            with self.subTest(still_kept=still_kept):
                st, warmed = self.stage(), []
                shared, other = object(), object()
                for name, pg, cookies in (("process", shared, {"s": "old"}), ("fc", shared, None),
                                          ("fc_both", other, {"s": "own"})):
                    src = st.sources[name] = B.Source(name)
                    src.pg, src.cookies = pg, cookies
                st.warm_source = lambda src: warmed.append(src.server) or still_kept
                st.keep_session(st.sources["fc"], types.SimpleNamespace(cookies={"s": "new"}))
                self.assertEqual(warmed, ["process"])
                self.assertEqual([st.sources[n].cookies for n in ("process", "fc", "fc_both")],
                                 [want, {"s": "new"}, {"s": "own"}])

    def test_every_source_that_signs_in_keeps_its_session(self):
        self.assertEqual(source_sign_ins_not_kept(ast.parse(SRC)), [])
        self.assertEqual(len(source_sign_ins(ast.parse(SRC))), 3)
        bad = "def f(self):\n    recs = self.sign_in(client)\n    src.cookies = dict(client.cookies)\n"
        self.assertEqual(source_sign_ins_not_kept(ast.parse(bad)), ["f"])

    # -- no sign-in in a timed window

    def copy(self, alive=True):
        c = B.Copy("cold", "dump", 1, 1)
        c.server = types.SimpleNamespace(alive=lambda: alive)
        return c

    def test_the_page_time_is_the_first_page_on_the_kept_cookies_with_no_sign_in(self):
        st, sent = self.stage(), []
        st.sign_in = mock.Mock(side_effect=AssertionError("a sign-in in the window"))
        src = B.Source("process")
        src.cookies = {"s": "1"}
        with self.fake_client([503, 401, 200], sent):
            res = st.wait_page(self.copy(), self.clock.t + 120, src)
        self.assertEqual((res["kept"], res["not_ok"], res["t"]), (1, 2, self.clock.t))
        self.assertEqual(sent, [{"s": "1"}] * 3)
        st.sign_in.assert_not_called()

    def test_a_copy_that_lost_the_session_is_signed_in_only_after_its_window_and_has_no_page_time(self):
        for page, answered in ((200, True), (500, False)):
            with self.subTest(page=page):
                st, sent, at = self.stage(), [], []
                recs = [{}, {}, {"status": page, "items": None, "expect_status": 200, "expect_items": None}]
                st.sign_in = lambda: at.append(self.clock.t) or recs
                st.copy_state = lambda c: {"server_running": 1}
                src = B.Source("process")
                src.cookies = {"s": "1"}
                deadline = self.clock.t + 5
                with self.fake_client([401], sent):
                    res = st.wait_page(self.copy(), deadline, src)
                self.assertEqual((res["answered"], res["kept"], "t" in res), (answered, 0, False))
                self.assertEqual(len(at), 1)
                self.assertGreaterEqual(at[0], deadline)

    def test_a_copy_that_never_answers_is_not_signed_in(self):
        st = self.stage()
        st.sign_in = mock.Mock(side_effect=AssertionError("a sign-in"))
        src = B.Source("process")
        src.cookies = {"s": "1"}
        with self.fake_client([OSError], []):
            res = st.wait_page(self.copy(), self.clock.t + 5, src)
        self.assertEqual(res, {"answered": False, "not_ok": 0})


# ---------------------------------------------------------------- the faults

class Faults(unittest.TestCase):
    """A copy or a copy's microVM left running fails copies_cleaned; a copy's route left
    open fails copy_route_closed before anything is forked."""

    def stage(self, fault):
        st = B.StageB.__new__(B.StageB)
        st.fault, st.fault_left_done, st.fault_route_done, st.fault_vm_done = fault, False, False, False
        st.live, st.checks, st.samples = [], [], []
        st.n = {"copies": 2}
        st.prof = types.SimpleNamespace(p={})
        st.creds = {}
        st.private = tempfile.mkdtemp(prefix="mf-stage-b-fault.")
        self.addCleanup(shutil.rmtree, st.private)
        st.removed, st.written = [], []

        def make_copy(server, method, rep, k):
            c = B.Copy(server, method, rep, k)
            st.live.append(c)
            return c, "answered"

        def remove_copy(c):
            st.removed.append(c.name)
            st.live.remove(c)
        st.make_copy, st.remove_copy = make_copy, remove_copy
        st.sources = {"process": B.Source("process")}
        st.sources["process"].cookies = {"s": "1"}
        st.write_test = lambda src, c1, c2: st.written.append((src.server, c1.name, c2.name))
        st.cleanup_state = lambda: {"namespaces": sum(1 for c in st.live)}
        for target, name in ((B, "say"), (mf, "say")):
            p = mock.patch.object(target, name, lambda msg: None)
            p.start()
            self.addCleanup(p.stop)
        p = mock.patch.object(B.session_http, "run_session", lambda *a, **k: [])
        p.start()
        self.addCleanup(p.stop)
        return st

    def results(self, st, cid):
        return [c["ok"] for c in st.checks if c["check"] == cid]

    def test_without_the_fault_every_copy_is_removed(self):
        st = self.stage("")
        st.fork_method("criu", "snap", 1)
        self.assertEqual((st.removed, st.written, st.live), (["copy2", "copy1"], [("process", "copy1", "copy2")], []))
        self.assertEqual(self.results(st, "copies_cleaned"), [True])
        self.assertEqual(self.results(st, "source_still_serves"), [True])

    def test_the_source_still_serves_on_its_kept_cookies_without_signing_in(self):
        st = self.stage("")
        seen = []

        def run_session(*a, client=None, login=True, **k):
            seen.append((login, dict(client.cookies)))
            client.cookies["s"] = "renewed"
            return []
        with mock.patch.object(B.session_http, "run_session", run_session):
            st.fork_method("cold", "snap", 1)
        self.assertEqual(seen, [(False, {"s": "1"})])
        self.assertEqual(st.sources["process"].cookies, {"s": "renewed"})

    def test_a_copy_left_running_fails_copies_cleaned_and_stops_the_stage(self):
        st = self.stage("copy_left")
        st.fork_method("criu", "dump", 1)   # the fault waits for a method with a server of its own
        self.assertEqual(st.live, [])
        with self.assertRaises(mf.Abort):
            st.fork_method("cold", "snap", 1)
        self.assertEqual([c.name for c in st.live], ["copy2"])
        self.assertTrue(st.live[0].left)
        self.assertEqual(self.results(st, "copies_cleaned"), [True, False])

    def test_a_copys_route_left_open_fails_before_anything_is_forked(self):
        st = self.stage("copy_route_open")
        sent = []

        def netns(*args, check=True):
            sent.append(args[0])
            opened = "fault-open" in sent
            out = GOOD_NET.replace("routes 0", "routes 1").replace("guard as written", "guard absent") if opened else GOOD_NET
            return types.SimpleNamespace(stdout=out, stderr="", returncode=int(opened))
        with mock.patch.object(B, "netns", netns), mock.patch.object(B.StageB, "start_forwarder") as fwd:
            with self.assertRaises(mf.Abort):
                B.StageB.make_copy(st, "cold", "dump", 1, 1)
            fwd.assert_not_called()
        self.assertEqual(sent, ["create", "fault-open", "check"])
        self.assertEqual(self.results(st, "copy_route_closed"), [False])

    def microvm_stage(self, fault):
        """fork_method over fc_both copies whose microVMs are fake processes, removed by the
        real remove_copy; cleanup_state counts the microVMs still running."""
        st = self.stage(fault)
        st.sources["fc_both"] = B.Source("fc_both", "mfbs1")
        st.sources["fc_both"].cookies = {"s": "2"}
        st.prof = types.SimpleNamespace(p={}, app_root=st.private, pg_root=st.private)
        st.remove_copy = types.MethodType(B.StageB.remove_copy, st)
        st.procs, st.killed = {}, []

        class FakeProc:
            def __init__(p, pid):
                p.pid, p.running = pid, True

            def poll(p):
                return None if p.running else -9

            def kill(p):
                p.running = False

            def wait(p):
                return -9

        def make_copy(server, method, rep, k):
            c = B.Copy(server, method, rep, k)
            c.server = B.MicroVM(c.ns, st.private, os.path.join(st.private, f"{c.name}.sock"), os.devnull)
            c.server.proc = st.procs[c.ns] = FakeProc(900 + k)
            st.live.append(c)
            return c, "answered"
        st.make_copy = make_copy
        st.cleanup_state = lambda: {"microvms": sum(1 for p in st.procs.values() if p.running)}
        for target, name, value in (
                (B, "netns_pids", lambda ns: [p.pid for n, p in st.procs.items() if n == ns and p.running] + [50]),
                (B, "netns", lambda *a, check=True: types.SimpleNamespace(stdout="dropped 0\n", stderr="", returncode=0)),
                (B, "run", lambda *a, **k: types.SimpleNamespace(stdout="", stderr="", returncode=0)),
                (B, "remove_tree", lambda path: None), (B.time, "sleep", lambda s: None),
                (B, "in_netns", lambda ns: contextlib.nullcontext()),
                (B.os, "kill", lambda pid, sig: st.killed.append(pid))):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)
        return st

    def test_without_the_fault_every_microvm_is_stopped(self):
        st = self.microvm_stage("")
        st.fork_method("fc_both", B.IN_VM, 1)
        self.assertEqual([p.running for p in st.procs.values()], [False, False])
        self.assertEqual(self.results(st, "copies_cleaned"), [True])

    def test_a_microvm_left_running_fails_copies_cleaned_and_stops_the_stage(self):
        st = self.microvm_stage("microvm_left")
        with self.assertRaises(mf.Abort):
            st.fork_method("fc_both", B.IN_VM, 1)
        left = [ns for ns, p in st.procs.items() if p.running]
        self.assertEqual(left, ["mfb2"])                      # the first copy removed
        self.assertNotIn(902, st.killed)                      # nor killed with its namespace's processes
        self.assertIn(50, st.killed)
        self.assertEqual(st.live, [])
        self.assertEqual(self.results(st, "copies_cleaned"), [False])
        # once only: a later pair's microVMs are stopped
        st.procs.clear()
        st.fork_method("fc_both", B.IN_VM, 2)
        self.assertEqual([p.running for p in st.procs.values()], [False, False])


# ---------------------------------------------------------------- the deadline of a timed wait

TRICKLED = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"


def timed_wait_requests(tree):
    """(function, call) for each request made in a timed wait: a function named wait_*."""
    return [(f.name, c) for f in ast.walk(tree) if isinstance(f, ast.FunctionDef) and f.name.startswith("wait_")
            for c in calls(f, "request")]


def undeadlined_waits(tree):
    """The timed waits in tree with a request that does not pass deadline=."""
    return [name for name, c in timed_wait_requests(tree) if not any(k.arg == "deadline" for k in c.keywords)]


@contextlib.contextmanager
def loopback_server(how, gap=0.05):
    """A server on loopback whose every connection reads the request, then is "silent"
    (never answers) or "trickles" a whole 200 answer (TRICKLED), one byte each gap
    seconds; yields its base URL."""
    ls = socket.socket()
    ls.bind(("127.0.0.1", 0))
    ls.listen(8)
    ls.settimeout(0.05)
    stop, served = threading.Event(), []

    def serve(c):
        try:
            c.recv(65536)
            if how == "silent":
                stop.wait()
            for b in TRICKLED:
                if stop.is_set():
                    break
                c.sendall(bytes([b]))
                time.sleep(gap)
        except OSError:
            pass
        finally:
            c.close()

    def accept():
        while not stop.is_set():
            try:
                c, _ = ls.accept()
            except socket.timeout:
                continue
            t = threading.Thread(target=serve, args=(c,), daemon=True)
            t.start()
            served.append(t)
    acceptor = threading.Thread(target=accept, daemon=True)
    acceptor.start()
    try:
        yield f"http://127.0.0.1:{ls.getsockname()[1]}"
    finally:
        stop.set()
        acceptor.join()
        ls.close()
        for t in served:
            t.join()


class TimedWaitDeadline(unittest.TestCase):
    """A timed wait (a microVM source's ready page, a copy's signed-in page) ends by its
    deadline whatever the server does, and an answer after the deadline is not in time.
    Each socket operation alone was bounded by REQUEST_S (104 s), so a silent server, a
    stalled connection or an answer trickled out held the wait up to 104 s past its
    deadline, and an answer that came after it counted as ready or as the page. REQUEST_S
    is 2 s here, far over the windows, so a wait bounded by it alone fails the bound."""

    WINDOW_S = 0.4
    SLACK_S = 0.4    # the bound: the deadline plus this

    def setUp(self):
        for target, name, value in ((B, "REQUEST_S", 2.0), (B, "note", lambda msg: None)):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)

    def ready(self, url):
        """wait_ready_at against url: (what it returned or raised, seconds past the deadline)."""
        st = B.StageB.__new__(B.StageB)
        st.prof = types.SimpleNamespace(p={"ready_path": "/ready"})
        deadline = self.deadline = time.monotonic() + self.WINDOW_S
        with mock.patch.object(B.mf, "BASE_URL", url):
            try:
                got = st.wait_ready_at(types.SimpleNamespace(alive=lambda: True), deadline)
            except B.NotReady as e:
                got = e
        return got, time.monotonic() - deadline

    def page(self, url):
        """wait_page against url: (its result, the failed session it recorded or None,
        seconds past the deadline)."""
        st = B.StageB.__new__(B.StageB)
        st.ws_path, st.ws_step, st.ws_index = (lambda: "/w"), {"path": "/w"}, 1
        st.ws_ok = lambda status, body: status == 200
        st.sign_in = mock.Mock(side_effect=AssertionError("a sign-in after a window with no page"))
        st.copy_state = lambda c: {"server_running": 1}
        failed = []
        st.session_failed = lambda during, where, e, state: failed.append(e.facts)
        c = B.Copy("cold", "dump", 1, 1)
        c.server = types.SimpleNamespace(alive=lambda: True)
        src = B.Source("process")
        src.cookies = {"s": "1"}
        deadline = self.deadline = time.monotonic() + self.WINDOW_S
        with mock.patch.object(B.mf, "BASE_URL", url):
            res = st.wait_page(c, deadline, src)
        return res, (failed or [None])[0], time.monotonic() - deadline

    def assertNotReadyInTime(self, got, past):
        self.assertIsInstance(got, B.NotReady)
        self.assertEqual(str(got), "the microVM was not ready in time")
        self.assertEqual((got.wait["answered"], got.wait["last_error"]), (0, 1))
        self.assertLess(past, self.SLACK_S)

    def assertNoPageInTime(self, res, failed, past):
        self.assertEqual(res, {"answered": False, "not_ok": 0})
        self.assertEqual((failed["error"], failed["answered"]), (1, 0))
        self.assertLess(past, self.SLACK_S)

    def test_a_silent_server_ends_the_wait_at_its_deadline(self):
        with loopback_server("silent") as url:
            self.assertNotReadyInTime(*self.ready(url))
            self.assertNoPageInTime(*self.page(url))

    def test_a_connection_that_stalls_ends_the_wait_at_its_deadline(self):
        given = []

        def stalled(address, timeout=None, source_address=None, **k):
            given.append(timeout)
            time.sleep(timeout)
            raise socket.timeout("timed out")
        with mock.patch.object(socket, "create_connection", stalled):
            self.assertNotReadyInTime(*self.ready("http://127.0.0.1:9"))
            self.assertNoPageInTime(*self.page("http://127.0.0.1:9"))
        self.assertTrue(given)
        self.assertLessEqual(max(given), self.WINDOW_S)

    def test_an_answer_trickled_out_past_the_deadline_is_not_in_time(self):
        self.assertGreater(len(TRICKLED) * 0.05, self.WINDOW_S + self.SLACK_S)   # it would end past the bound
        with loopback_server("trickle") as url:
            self.assertNotReadyInTime(*self.ready(url))
            self.assertNoPageInTime(*self.page(url))

    def test_a_whole_answer_that_comes_after_the_deadline_is_not_in_time(self):
        test = self

        class Late:
            """A client whose answer, 200, is complete just after the wait's deadline."""
            cookies = {}

            def request(cl, method, path, body=None, headers=None, deadline=None):
                time.sleep(max(0.0, test.deadline - time.monotonic()) + 0.01)
                return 200, [], b"", 1.0
        with mock.patch.object(B, "http_client", Late):
            self.assertNotReadyInTime(*self.ready("http://127.0.0.1:9"))
            self.assertNoPageInTime(*self.page("http://127.0.0.1:9"))

    def test_every_request_of_a_timed_wait_passes_its_deadline(self):
        self.assertEqual(undeadlined_waits(ast.parse(SRC)), [])
        self.assertGreaterEqual(len(timed_wait_requests(ast.parse(SRC))), 2)
        bad = "def wait_x(self, deadline):\n    client.request('GET', '/r')\n"
        self.assertEqual(undeadlined_waits(ast.parse(bad)), ["wait_x"])

    def test_a_server_that_answers_in_time_is_ready_and_gives_the_page(self):
        with loopback_server("trickle", gap=0.0) as url:
            got, past = self.ready(url)
            self.assertIsInstance(got, float)
            self.assertLess(past, 0)
            res, failed, past = self.page(url)
            self.assertEqual((res["answered"], res["kept"], failed), (True, 1, None))


# ---------------------------------------------------------------- a session whose request fails

STATE_LINE = "mfstate " + " ".join(f"{k}={i}" for i, k in enumerate(procstate.STATE_KEYS))
PROBED = {**B.PROBE_UNREAD, "probe_read": 1, "probe_connected": 1, "probe_error": 1}
REAL_PROBE_DB = B.probe_db   # FailedSessions replaces B.probe_db in its setUp


# A database's server, as much of PostgreSQL's protocol 3.0 as probe_db meets.
def pg_msg(kind, body=b""):
    return kind + struct.pack("!i", 4 + len(body)) + body


def pg_error(code):
    return pg_msg(b"E", b"SFATAL\0C" + code.encode() + b"\0Mrefused\0\0")


PG_READY = pg_msg(b"Z", b"I")


def pg_recv(conn, n):
    data = b""
    while len(data) < n:
        chunk = conn.recv(n - len(data))
        if not chunk:
            raise ConnectionResetError("the client closed")
        data += chunk
    return data


def pg_read_startup(conn):
    head = pg_recv(conn, 4)
    return head + pg_recv(conn, struct.unpack("!i", head)[0] - 4)


def pg_read(conn):
    head = pg_recv(conn, 5)
    return head[:1], pg_recv(conn, struct.unpack("!i", head[1:])[0] - 4)


def pg_scram(conn, password, signature_ok=True):
    """SCRAM-SHA-256 as a server checks it (RFC 5802): whether the client's proof holds,
    with the server's signature sent (a wrong one unless signature_ok)."""
    salt, iterations = b"a salt of 16 b.", 4096
    conn.sendall(pg_msg(b"R", struct.pack("!i", 10) + b"SCRAM-SHA-256\0\0"))
    _, body = pg_read(conn)
    rest = body.split(b"\0", 1)[1]
    first_bare = rest[4:4 + struct.unpack("!i", rest[:4])[0]].decode()[3:]   # after "n,,"
    nonce = dict(a.split("=", 1) for a in first_bare.split(","))["r"] + "server"
    server_first = f"r={nonce},s={base64.b64encode(salt).decode()},i={iterations}"
    conn.sendall(pg_msg(b"R", struct.pack("!i", 11) + server_first.encode()))
    _, body = pg_read(conn)
    without_proof, _, proof = body.decode().rpartition(",p=")
    salted = hashlib.pbkdf2_hmac("sha256", password.encode(), salt, iterations)
    stored = hashlib.sha256(hmac.new(salted, b"Client Key", "sha256").digest()).digest()
    auth = f"{first_bare},{server_first},{without_proof}".encode()
    signature = hmac.new(stored, auth, "sha256").digest()
    client_key = bytes(a ^ b for a, b in zip(base64.b64decode(proof), signature))
    if without_proof != f"c=biws,r={nonce}" or hashlib.sha256(client_key).digest() != stored:
        return False
    server_sig = hmac.new(hmac.new(salted, b"Server Key", "sha256").digest(), auth, "sha256").digest()
    conn.sendall(pg_msg(b"R", struct.pack("!i", 12) + b"v=" + base64.b64encode(server_sig if signature_ok else
                                                                               bytes(32))))
    return True


def pg_session(conn, auth="trust", user="app", password="pw", refuse=None, row=True, signature_ok=True):
    """A database's server once it answered the SSL request: reads the startup, signs the
    client in by auth (trust, password, md5 or scram, checking user's password), answers
    its query (with its row unless not row) and reads its terminate. refuse: an error
    instead, at "startup" (starting up), "auth" (a wrong password gets it too) or "query"
    (out of connections). Returns what the client sent: the startup, then each
    message's type."""
    sent = [pg_read_startup(conn)]
    if refuse == "startup":
        conn.sendall(pg_error("57P03"))
        return sent
    ok = True
    if auth == "password":
        conn.sendall(pg_msg(b"R", struct.pack("!i", 3)))
        ok = pg_read(conn)[1] == password.encode() + b"\0"
    elif auth == "md5":
        salt = b"\x01\x02\x03\x04"
        conn.sendall(pg_msg(b"R", struct.pack("!i", 5) + salt))
        inner = hashlib.md5((password + user).encode()).hexdigest().encode()
        ok = pg_read(conn)[1] == b"md5" + hashlib.md5(inner + salt).hexdigest().encode() + b"\0"
    elif auth == "scram":
        ok = pg_scram(conn, password, signature_ok)
    if not ok or refuse == "auth":
        conn.sendall(pg_error("28P01"))
        return sent
    conn.sendall(pg_msg(b"R", struct.pack("!i", 0)) + pg_msg(b"S", b"server_version\x0016\0")
                 + pg_msg(b"K", bytes(8)) + PG_READY)
    kind, body = pg_read(conn)
    sent.append(kind)
    if refuse == "query":
        conn.sendall(pg_error("53300") + PG_READY)
        return sent
    conn.sendall(pg_msg(b"T", b"\0\x01?column?\0" + bytes(18)) + (pg_msg(b"D", b"\0\x01\0\0\0\x011") if row else b"")
                 + pg_msg(b"C", b"SELECT 1\0") + PG_READY)
    sent.append(pg_read(conn)[0])
    return sent


# The strings a record of a failed session may hold, and the keys they may be under.
STRING_KEYS = ("kind", "server", "method", "step", "outcome")


def unbounded_clients(tree):
    """Lines of the calls of session_http.Client in tree that do not pass timeout=REQUEST_S."""
    return [c.lineno for c in calls(tree, "Client")
            if not any(k.arg == "timeout" and isinstance(k.value, ast.Name) and k.value.id == "REQUEST_S"
                       for k in c.keywords)]


def run_sessions_on_their_own_client(tree):
    """Lines of the calls of run_session in tree with no client given: run_session's own
    is unbounded by REQUEST_S."""
    return [c.lineno for c in calls(tree, "run_session") if not any(k.arg == "client" for k in c.keywords)]


def self_pg_reads(tree):
    """Lines of tree that read stage A's mf.Pg (self.pg), whose psql calls have no bound,
    for anything but starting or stopping its server."""
    kept = {id(n.value) for n in ast.walk(tree) if isinstance(n, ast.Attribute) and n.attr in ("start", "stop")}
    return [n.lineno for n in ast.walk(tree)
            if isinstance(n, ast.Attribute) and n.attr == "pg" and isinstance(n.value, ast.Name)
            and n.value.id == "self" and isinstance(n.ctx, ast.Load) and id(n) not in kept]


def methods_of(tree, cls):
    node = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == cls)
    return {f.name: f for f in node.body if isinstance(f, ast.FunctionDef)}


def self_calls(node, receiver="self"):
    """The names of the methods node calls on self (receiver "self") or on super()."""
    out = set()
    for c in ast.walk(node):
        if isinstance(c, ast.Call) and isinstance(c.func, ast.Attribute):
            v = c.func.value
            if (receiver == "self" and isinstance(v, ast.Name) and v.id == "self") or \
                    (receiver == "super" and isinstance(v, ast.Call) and getattr(v.func, "id", "") == "super"):
                out.add(c.func.attr)
    return out


def stage_a_queries(mf_tree):
    """The methods of stage A that query self.pg with no bound, themselves or through
    another of its methods they call."""
    methods = methods_of(mf_tree, "StageA")
    out = {name for name, f in methods.items() if self_pg_reads(f)}
    while True:
        more = {name for name, f in methods.items() if name not in out and self_calls(f) & out}
        if not more:
            return out
        out |= more


def unbounded_queries(tree, a_queries=frozenset(), overrides=frozenset()):
    """Lines of tree that would query a database with no bound: self.pg read (self_pg_reads);
    a call of a stage A method in a_queries through super(), or through self when tree's
    class does not override it (overrides); stage A's mf.Pg made at all; or a PgAt or
    NeonPg, by its name or an alias of it, made with a timeout of None, 0 or False, by
    keyword or by position."""
    handles, unbounded_types = {"PgAt": 3, "NeonPg": 2}, {"Pg"}
    for n in ast.walk(tree):   # aliases: X = PgAt, from m import PgAt as X
        if isinstance(n, ast.Assign) and isinstance(n.value, (ast.Name, ast.Attribute)):
            name = n.value.id if isinstance(n.value, ast.Name) else n.value.attr
            for t in n.targets:
                if isinstance(t, ast.Name) and name in handles:
                    handles[t.id] = handles[name]
                elif isinstance(t, ast.Name) and name in unbounded_types:
                    unbounded_types.add(t.id)
        if isinstance(n, ast.ImportFrom):
            for a in n.names:
                if a.asname and a.name in handles:
                    handles[a.asname] = handles[a.name]
                elif a.asname and a.name in unbounded_types:
                    unbounded_types.add(a.asname)

    def no_bound(v):
        return isinstance(v, ast.Constant) and v.value in (None, 0, False)
    out = self_pg_reads(tree)
    for c in ast.walk(tree):
        if not isinstance(c, ast.Call):
            continue
        f = c.func
        name = f.attr if isinstance(f, ast.Attribute) else getattr(f, "id", "")
        if name in unbounded_types:
            out.append(c.lineno)
        elif name in handles and (any(k.arg == "timeout" and no_bound(k.value) for k in c.keywords)
                                  or (len(c.args) > handles[name] and no_bound(c.args[handles[name]]))):
            out.append(c.lineno)
        if isinstance(f, ast.Attribute) and f.attr in a_queries:
            v = f.value
            on_self = isinstance(v, ast.Name) and v.id == "self" and f.attr not in overrides
            on_super = isinstance(v, ast.Call) and getattr(v.func, "id", "") == "super"
            if on_self or on_super:
                out.append(c.lineno)
    return sorted(set(out))


class FailedSessions(unittest.TestCase):
    """A request of a session that gets no answer in REQUEST_S, or a broken one, fails the
    check it is for with counted facts and the state of the server it went to, and the
    phase goes on: the first real-profile quick run lost its forks phase, and with it the
    fc_both and Neon pairs, to one sign-in through an fc copy that never answered."""

    def setUp(self):
        self.clock, self.netns, self.probed, self.logins, self.ran = Clock(), [], [], [], []
        # resets: the copy namespaces' resets per port (netns-b.sh resets), None for unread
        self.answers, self.timeouts, self.resets = [200], [], None

        def run(cmd, **k):
            kind = ("procstate" if any(str(a).endswith("procstate.py") for a in cmd)
                    else "psql" if any(str(a).endswith("/psql") for a in cmd) else "other")
            self.ran.append((kind, k.get("timeout")))
            out = {"procstate": "a line of the kernel\n" + STATE_LINE + "\n", "psql": "3\t1\t1\t1\t0\t42\n"}.get(kind, "")
            if any(str(a).endswith("netns-b.sh") for a in cmd) and "resets" in cmd:
                out = ("resets unread\n" if self.resets is None else
                       "resets read\n" + "".join(f"port {p} {n}\n" for p, n in sorted(self.resets.items())))
            return types.SimpleNamespace(stdout=out, stderr="", returncode=0)
        self.run = run

        def in_netns(ns):
            self.netns.append(ns)
            return contextlib.nullcontext()
        test = self

        class FakeClient:
            """Answers each request with the next of test.answers (the last one again once
            they run out): a status, "hang" (no answer for the client's timeout, or
            until the request's deadline if that is sooner) or "reset";
            a callable answer is called for one of these."""

            def __init__(cl, base_url, timeout=300.0):
                cl.cookies, cl.origin, cl.timeout = {}, base_url, timeout
                test.timeouts.append(timeout)

            def request(cl, method, path, body=None, headers=None, deadline=None):
                a = test.answers.pop(0) if len(test.answers) > 1 else test.answers[0]
                a = a() if callable(a) else a
                if a == "hang":
                    test.clock.t += cl.timeout if deadline is None else min(cl.timeout, max(0, deadline - test.clock.t))
                    raise socket.timeout("timed out")
                if a == "reset":
                    raise ConnectionResetError("reset by peer")
                test.clock.t += 0.1
                if a == 200:
                    cl.cookies["s"] = "renewed"
                return a, [], b"", 100.0
        for target, name, value in ((B.time, "monotonic", self.clock.monotonic), (B.time, "sleep", self.clock.sleep),
                                    (B, "say", lambda msg: None), (mf, "say", lambda msg: None),
                                    (B, "note", lambda msg: None), (B, "run", run), (B, "in_netns", in_netns),
                                    (B, "run_group", lambda cmd, input=None, env=None, timeout=None:
                                        run(cmd, timeout=timeout)),
                                    (B, "probe_db", lambda host, login: self.probed.append(host)
                                        or self.logins.append(login) or dict(PROBED)),
                                    (B, "fingerprint", lambda pg, only=None: {"a.t": (1, 1, 1)}),
                                    (B, "source_rows", lambda *a: {"read": 1}),
                                    (B.session_http, "Client", FakeClient)):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)

    def stage(self):
        st = B.StageB.__new__(B.StageB)
        st.checks, st.samples, st.sign_ins, st.live = [], [], [], []
        st.prof = types.SimpleNamespace(p={"session": {"login": {"http": {"path": "/in", "json": {"u": "x"}}},
                                                       "steps": [{"path": "/a"}, {"path": "/w", "workspace": True}]}})
        st.creds, st.ws_index, st.ws_step, st.login_tables = {}, 2, {"path": "/w", "workspace": True}, LOGIN
        st.sec = {"db_password": "pw"}
        st.fault, st.fault_left_done = "", False
        st.golden_fp = st.pre_seed_fp = {}
        st.n, st.t_start = {"reps": 1, "copies": 2}, time.monotonic()
        st.sources = {}
        for name, ns in (("process", None), ("fc", "mfbs1"), ("fc_both", "mfbs2")):
            src = st.sources[name] = B.Source(name, ns)
            src.cookies, src.pg = {"s": "1"}, B.PgAt(f"/run/{name}", mf.DB)
        st.cleanup_state = lambda: {"namespaces": len(st.live)}

        def make_copy(server, method, rep, k):
            c = B.Copy(server, method, rep, k)
            c.server, c.fp = types.SimpleNamespace(alive=lambda: True), {"a.t": (1, 1, 1)}
            st.live.append(c)
            return c, "answered"
        st.make_copy, st.remove_copy = make_copy, lambda c: st.live.remove(c)
        return st

    def copies(self, server="fc", method="cpreflink"):
        out = [B.Copy(server, method, 1, k) for k in (1, 2)]
        for c in out:
            c.server, c.fp = types.SimpleNamespace(alive=lambda: True), {"a.t": (1, 1, 1)}
        return out

    def only(self, st, kind):
        got = [s for s in st.samples if s["kind"] == kind]
        self.assertEqual(len(got), 1, kind)
        return got[0]

    def assertCounted(self, st):
        """Every record holds numbers only, but its kind, server, method and step letter."""
        for s in st.samples:
            for k, v in s.items():
                with self.subTest(kind=s["kind"], key=k):
                    if k in STRING_KEYS:
                        self.assertIsInstance(v, str)
                    else:
                        self.assertIs(type(v), int)

    # -- the write test

    def test_a_write_test_whose_sign_in_gets_no_answer_fails_with_the_copys_state(self):
        st, (c1, c2) = self.stage(), self.copies()
        self.answers = [200, "hang"]   # the login answers, the next step never does
        st.write_test(st.sources["fc"], c1, c2)
        where = {"server": "fc", "method": "cpreflink", "rep": 1}
        # the failed attempt is still checked for what it changed, and is not retried: no
        # reset was counted, so it is not a stale connection
        counts = {"tables_written": 0, "tables_outside_login": 0, "tables_changed_in_source": 0,
                  "tables_changed_in_other_copy": 0}
        facts = {**counts, "attempts": 1, "stale_first": 0, "attempts_leaking": 0, "sign_in_failed": 1, "error": 1}
        self.assertEqual([c for c in st.checks if c["check"] == "write_isolated"],
                         [{"check": "write_isolated", "ok": False, **where, **facts}])
        self.assertEqual(self.only(st, "write_attempt"),
                         {"kind": "write_attempt", **where, "copy": 1, "attempt": 1, "outcome": B.FAILED, "step": "B",
                          "status": -1, "since_restore_ms": -1, "db_resets": -1, "db_resets_other": -1,
                          "db_resets_wait": -1, "restored_connections": 0,
                          "restored_db_open": 0, "probe_read": 1, "probe_db_answered": 0, **counts})
        self.assertEqual(self.only(st, "session_failure"),
                         {"kind": "session_failure", **where, "copy": 1, "during": B.DURING["write"], "step": "B",
                          "error": 1, "waited_ms": B.REQUEST_S * 1000, "answered": 1})
        self.assertEqual(self.only(st, "session_answer"),
                         {"kind": "session_answer", **where, "copy": 1, "during": B.DURING["write"], "step": "A",
                          "status": 200, "ms": 100})
        state = self.only(st, "failure_state")
        self.assertEqual({k: state[k] for k in ("server_running", "namespace_read", "db_read", "db_backends",
                                                "db_sessions", "probe_connected", "probe_error")},
                         {"server_running": 1, "namespace_read": 1, "db_read": 1, "db_backends": 3,
                          "db_sessions": 42, "probe_connected": 1, "probe_error": 1})
        self.assertEqual([state[f"namespace_{k}"] for k in procstate.STATE_KEYS], list(range(len(procstate.STATE_KEYS))))
        self.assertNotIn("guest_read", state)   # no console: not a microVM
        self.assertEqual(self.only(st, "isolation"), {"kind": "isolation", **where, "isolated": 0, **facts})
        # the copy's state is read in its namespace, the database's activity in the machine's,
        # and the fresh connection from the copy's namespace last
        self.assertEqual(self.netns, [c1.ns, c1.ns, B.ROOT_NS, c1.ns])
        self.assertEqual(self.probed, [B.FC_HOST])
        self.assertEqual([r for r in self.ran if r[0] != "other"],
                         [("procstate", 2 * B.PROBE_S), ("psql", 2 * B.PROBE_S + 2)])
        self.assertEqual(len(st.sign_ins), 1)
        self.assertCounted(st)

    def test_a_write_test_that_signs_in_records_each_step_with_its_time(self):
        st, (c1, c2) = self.stage(), self.copies()
        st.write_test(st.sources["fc"], c1, c2)
        steps = [s for s in st.samples if s["kind"] == "sign_in_step"]
        self.assertEqual([(s["step"], s["ms"], s["copy"], s["during"]) for s in steps],
                         [(x, 100, 1, B.DURING["write"]) for x in "ABC"])
        self.assertEqual(self.only(st, "isolation")["sign_in_failed"], 0)
        self.assertEqual([s for s in st.samples if s["kind"] in ("session_failure", "failure_state")], [])
        self.assertCounted(st)

    def restored(self, c):
        """c as a microVM copy restored 5 s ago, its console holding a line from before."""
        root = tempfile.mkdtemp(prefix="mf-stage-b-console.")
        self.addCleanup(shutil.rmtree, root)
        c.server.console = os.path.join(root, "fc-c1.log")
        with open(c.server.console, "w") as f:
            f.write("GET /old 500 in 1ms\n")
        c.t_restore = self.clock.t - 5.0
        return c

    def write_line(self, c, line, status):
        def answer():
            with open(c.server.console, "a") as f:
                f.write(line)
            return status
        return answer

    def test_a_microvm_copys_write_sign_in_is_timed_from_its_restore_with_its_console_meanwhile(self):
        # The quick run of 2026-11-28 had the write sign-in through fc copies answered 500:
        # when each step began after the copy's restore, and what the application logged then
        for label, answers, letters in (("answered", [200, 200], "ABC"), ("no answer", [200, "hang"], "AB")):
            with self.subTest(label):
                st, (c1, c2) = self.stage(), self.copies()
                self.restored(c1)
                self.answers = [self.write_line(c1, "POST /in 500 in 3ms\nTypeError: x\n", answers[0])] + answers[1:]
                st.write_test(st.sources["fc"], c1, c2)
                starts = [s for s in st.samples if s["kind"] == "copy_step_start"]
                self.assertEqual([(s["step"], s["copy"], s["during"]) for s in starts],
                                 [(x, 1, B.DURING["write"]) for x in letters])
                ms = [s["since_restore_ms"] for s in starts]
                self.assertEqual(ms, sorted(ms))
                self.assertGreaterEqual(ms[0], 5000.0)
                log = self.only(st, "app_log")
                self.assertEqual((log["window"], log["copy"], log["lines"], log["status_500"], log["error_type"]),
                                 (B.APP_LOG_WINDOWS["write"], 1, 2, 1, 1))

    def test_a_copy_that_was_not_restored_has_no_times_from_a_restore(self):
        st, (c1, c2) = self.stage(), self.copies()
        st.write_test(st.sources["fc"], c1, c2)
        self.assertEqual([s for s in st.samples if s["kind"] in ("copy_step_start", "app_log")], [])

    def test_after_a_sign_in_with_no_answer_the_forks_phase_goes_on_to_the_next_pairs_and_neon(self):
        st = self.stage()
        st.pairs = (("fc", "cpreflink"), ("fc_both", B.IN_VM), ("cold", B.NEON))
        root = tempfile.mkdtemp(prefix="mf-stage-b-failed.")
        self.addCleanup(shutil.rmtree, root)
        st.prof.pg_root, st.private, st.sec = root, root, {"db_password": "pw"}
        st.stop_sources, reached = (lambda: None), []
        st.phase_neon = lambda: reached.append("neon")
        bench = types.SimpleNamespace(src=None, driver=types.SimpleNamespace(close=lambda: None))
        self.answers = ["hang", 200]   # the first pair's write test, then every request answers
        with mock.patch.object(B, "make_bench", lambda *a: (types.SimpleNamespace(Target=lambda *a: None), bench)), \
                mock.patch.object(B, "COPY_SOCK", os.path.join(root, "s")), \
                mock.patch.object(B, "CRIU_IMG", os.path.join(root, "i")):
            for phase, fn in st.phase_list():
                if phase in ("forks", "neon"):
                    fn()
        self.assertEqual(reached, ["neon"])
        self.assertEqual([(c["server"], c["ok"], c.get("sign_in_failed", 0)) for c in st.checks
                          if c["check"] == "write_isolated"], [("fc", False, 1), ("fc_both", False, 0)])
        self.assertEqual([c["ok"] for c in st.checks if c["check"] in ("source_still_serves", "copies_cleaned")],
                         [True] * 4)
        self.assertEqual(st.live, [])

    # -- the source after a pair

    def test_a_source_whose_steps_fail_after_a_pair_fails_still_serves_and_the_pair_is_cleaned(self):
        st = self.stage()
        self.answers = [200, 200, 200, "reset"]   # the write test's sign-in, then the source's steps
        st.fork_method("cold", "snap", 1)
        where = {"server": "cold", "method": "snap", "rep": 1}
        self.assertEqual([c for c in st.checks if c["check"] == "source_still_serves"],
                         [{"check": "source_still_serves", "ok": False, **where, "steps": 1, "failing": 1}])
        self.assertEqual(self.only(st, "session_failure"),
                         {"kind": "session_failure", **where, "during": B.DURING["steps"], "step": "B", "error": 3,
                          "waited_ms": 0, "answered": 0})
        self.assertEqual(self.only(st, "failure_state")["server_running"], 0)
        self.assertEqual(self.probed, ["127.0.0.1"])
        self.assertEqual(self.netns[-2:], [B.ROOT_NS, B.ROOT_NS])   # the process source is in the machine's
        self.assertEqual(([c["ok"] for c in st.checks if c["check"] == "copies_cleaned"], st.live), ([True], []))
        self.assertEqual(st.sources["process"].cookies, {"s": "1"})   # the failed steps' cookies are not kept
        self.assertCounted(st)

    # -- a copy's sign-in after its window, a source's sign-in

    def test_a_copys_sign_in_after_its_window_that_gets_no_answer_is_recorded(self):
        st, (c, _) = self.stage(), self.copies("criu", "snap")
        c.server = types.SimpleNamespace(alive=lambda: True)
        deadline = self.clock.t + 0.25
        self.answers = [lambda: 401 if self.clock.t < deadline else "hang"]
        res = st.wait_page(c, deadline, st.sources["process"])
        self.assertEqual(res, {"answered": False, "not_ok": 2})   # the third 401 comes after the deadline
        failure = self.only(st, "session_failure")
        self.assertEqual((failure["during"], failure["copy"], failure["step"], failure["error"]),
                         (B.DURING["page"], 1, "A", 1))
        self.assertEqual(self.only(st, "failure_state")["server_running"], 1)
        self.assertCounted(st)

    def test_a_copy_that_answers_no_request_in_its_window_is_a_failed_session_with_its_state(self):
        for how, alive, answer, error in (("no answer", True, "hang", 1), ("refused", True, "refused", 2),
                                          ("its server stopped", False, 200, 0)):
            with self.subTest(how):
                st, (c, _) = self.stage(), self.copies("criu", "snap")
                c.server = types.SimpleNamespace(alive=lambda: alive)
                t0 = self.clock.t
                deadline = t0 + 0.25

                def refused():
                    self.clock.t += 0.1
                    raise ConnectionRefusedError("refused")
                self.answers = [refused if answer == "refused" else answer]
                self.assertEqual(st.wait_page(c, deadline, st.sources["process"]), {"answered": False, "not_ok": 0})
                failure = self.only(st, "session_failure")
                self.assertEqual({k: failure[k] for k in ("during", "copy", "step", "error", "answered")},
                                 {"during": B.DURING["page"], "copy": 1, "step": "C", "error": error, "answered": 0})
                self.assertEqual(failure["waited_ms"], round((self.clock.t - t0) * 1000))
                self.assertEqual(self.only(st, "failure_state")["server_running"], int(alive))
                self.assertEqual(st.sign_ins, [])   # no sign-in after a window with no answer
                self.assertCounted(st)

    def test_a_write_tests_sign_in_answered_with_wrong_statuses_records_the_copys_state(self):
        st, (c1, c2) = self.stage(), self.copies()
        self.answers = [200, 500]
        st.write_test(st.sources["fc"], c1, c2)
        state = self.only(st, "failure_state")
        self.assertEqual((state["copy"], state["during"], state["server_running"]), (1, B.DURING["write"], 1))
        self.assertEqual([s["status"] for s in st.samples if s["kind"] == "sign_in_step"], [200, 500, 500])
        self.assertEqual([s for s in st.samples if s["kind"] == "session_failure"], [])
        self.assertCounted(st)

    # -- a write attempt on a stale connection

    RESTORED_PORT, NEW_PORT = 40001, 51000   # a restored connection's port, and a new one's

    def restored_pair(self, restored=2, db_open=0, db_answers=True):
        """A stage and a pair whose databases the test changes (self.dbs, by socket): c1
        restored 3 s ago with `restored` of the source's connections (on RESTORED_PORT
        when any), `db_open` of whose database ends it holds; no reset counted yet; a fresh
        connection from c1 completes a query in its database when db_answers."""
        st, (c1, c2) = self.stage(), self.copies()
        for c in (c1, c2):
            c.pg = B.PgAt(f"/run/{c.name}", mf.DB)
        c1.restored_at, c1.restored_connections, c1.restored_db_open = self.clock.t - 3.0, restored, db_open
        c1.restored_ports = frozenset({self.RESTORED_PORT} if restored else ())
        self.dbs = {s: {"public.visits": (1, 1, 1), "public.items": (1, 1, 1)}
                    for s in ("/run/fc", "/run/copy1", "/run/copy2")}
        c1.fp, c2.fp = dict(self.dbs["/run/copy1"]), dict(self.dbs["/run/copy2"])
        self.resets = {}
        for name, value in (("fingerprint", lambda pg, only=None: dict(self.dbs[pg.sock])),
                            ("probe_db", lambda host, login: {**PROBED, "probe_db_answered": int(db_answers)})):
            p = mock.patch.object(B, name, value)
            p.start()
            self.addCleanup(p.stop)
        return st, c1, c2

    def change(self, sock, table="public.visits"):
        n = self.dbs[sock][table][0] + 1
        self.dbs[sock][table] = (n, n, n)

    def reset(self, port=None):
        """The namespace sends a reset from the database's port toward port."""
        port = self.RESTORED_PORT if port is None else port
        self.resets[port] = self.resets.get(port, 0) + 1

    def stale(self, *also, port=None):
        """The login answered 500 on a dead connection: the namespace sends a reset toward
        port (a restored connection's by default), and the databases in `also` change
        meanwhile."""
        def answer():
            self.reset(port)
            for sock in also:
                self.change(sock)
            return 500
        return answer

    def written(self):
        """The login answered and wrote its table in the first copy."""
        def answer():
            self.change("/run/copy1")
            return 200
        return answer

    def attempts(self, st):
        return [s for s in st.samples if s["kind"] == "write_attempt"]

    def write_check(self, st):
        return [c for c in st.checks if c["check"] == "write_isolated"]

    def test_the_stale_connection_rule_refuses_when_any_one_condition_is_missing(self):
        good = {"restored_connections": 2, "restored_db_open": 0, "status": 500, "tables_written": 0,
                "probe_db_answered": 1, "db_resets": 1}
        self.assertTrue(B.stale_connection(**good))
        for label, change in (("cold: nothing restored", {"restored_connections": 0}),
                              ("fc_both: the database restored with it", {"restored_db_open": 2}),
                              ("a 4xx", {"status": 401}), ("a wrong 2xx page", {"status": 200}),
                              ("a request error", {"status": -1}), ("unread evidence", {"db_resets": -1}),
                              ("no reset", {"db_resets": 0}), ("a dead database", {"probe_db_answered": 0}),
                              ("one table written", {"tables_written": 1})):
            with self.subTest(label):
                self.assertFalse(B.stale_connection(**{**good, **change}))

    def test_a_stale_first_attempt_then_a_good_retry_passes_with_two_attempts(self):
        st, c1, c2 = self.restored_pair()
        self.answers = [self.stale(), 500, 500, self.written(), 200, 200]
        st.write_test(st.sources["fc"], c1, c2)
        where = {"server": "fc", "method": "cpreflink", "rep": 1}
        self.assertEqual(self.write_check(st),
                         [{"check": "write_isolated", "ok": True, **where, "tables_written": 1,
                           "tables_outside_login": 0, "tables_changed_in_source": 0,
                           "tables_changed_in_other_copy": 0, "attempts": 2, "stale_first": 1,
                           "attempts_leaking": 0, "sign_in_failed": 0}])
        first, retry = self.attempts(st)
        self.assertEqual({k: first[k] for k in ("attempt", "outcome", "step", "status", "db_resets",
                                                "db_resets_other", "restored_connections", "restored_db_open",
                                                "probe_db_answered", "tables_written")},
                         {"attempt": 1, "outcome": B.STALE, "step": "A", "status": 500, "db_resets": 1,
                          "db_resets_other": 0, "restored_connections": 2, "restored_db_open": 0,
                          "probe_db_answered": 1, "tables_written": 0})
        self.assertGreaterEqual(first["since_restore_ms"], 3000)
        self.assertEqual((retry["attempt"], retry["outcome"], retry["tables_written"], retry["db_resets"]),
                         (2, B.WRITTEN, 1, 0))
        self.assertEqual(self.only(st, "isolation")["isolated"], 1)
        self.assertCounted(st)

    def test_a_stale_first_attempt_that_changed_the_source_fails_though_its_retry_wrote(self):
        st, c1, c2 = self.restored_pair()
        self.answers = [self.stale("/run/fc"), 500, 500, self.written(), 200, 200]
        st.write_test(st.sources["fc"], c1, c2)
        (check,) = self.write_check(st)
        self.assertEqual((check["ok"], check["attempts"], check["attempts_leaking"], check["tables_changed_in_source"]),
                         (False, 2, 1, 1))
        self.assertEqual(self.attempts(st)[0]["tables_changed_in_source"], 1)

    def test_a_failed_attempt_that_changed_the_second_copy_fails_and_is_not_retried(self):
        st, c1, c2 = self.restored_pair(restored=0)
        self.answers = [self.stale("/run/copy2"), 500, 500, self.written()]
        st.write_test(st.sources["fc"], c1, c2)
        (check,) = self.write_check(st)
        self.assertEqual((check["ok"], check["attempts"], check["attempts_leaking"]), (False, 1, 1))
        self.assertEqual([a["outcome"] for a in self.attempts(st)], [B.FAILED])

    def test_a_stale_first_attempt_then_a_failed_retry_fails(self):
        st, c1, c2 = self.restored_pair()
        self.answers = [self.stale(), 500, 500, self.stale()]   # the retry fails the same way
        st.write_test(st.sources["fc"], c1, c2)
        (check,) = self.write_check(st)
        self.assertEqual((check["ok"], check["attempts"], check["stale_first"]), (False, 2, 1))
        self.assertEqual([a["outcome"] for a in self.attempts(st)], [B.STALE, B.FAILED])
        self.assertEqual(self.only(st, "isolation")["isolated"], 0)

    def test_a_failure_that_is_not_classified_is_not_retried(self):
        for label, pair, answers in (("fc_both: its database restored with it", {"db_open": 2}, [self.stale()]),
                                     ("cold: nothing restored", {"restored": 0}, [self.stale()]),
                                     ("a dead database", {"db_answers": False}, [self.stale()]),
                                     ("no answer", {}, [lambda: self.stale()() and "hang"])):
            with self.subTest(label):
                st, c1, c2 = self.restored_pair(**pair)
                self.answers = answers + [self.written()]
                st.write_test(st.sources["fc"], c1, c2)
                self.assertEqual([a["outcome"] for a in self.attempts(st)], [B.FAILED])
                self.assertEqual([c["ok"] for c in self.write_check(st)], [False])

    def test_only_resets_toward_a_restored_connections_application_end_are_evidence(self):
        # criu restores the process's own end (the local of its pairs); fc's microVM is the
        # peer of its namespace's end; cold restores nothing, fc_both its database too
        process = {("127.0.0.1:40001", "127.0.0.1:5432"), ("127.0.0.1:40003", "127.0.0.1:5432")}
        microvm = {("172.16.0.1:5432", "172.16.0.2:40002")}
        self.assertEqual(B.restored_ports("criu", process), {40001, 40003})
        self.assertEqual(B.restored_ports("fc", microvm), {40002})
        self.assertEqual((B.restored_ports("cold", process), B.restored_ports("fc_both", microvm)), (set(), set()))
        # counted since the first read; a port first seen in the second read counts whole
        self.assertEqual(B.reset_deltas({40001: 2, 51000: 1}, {40001: 3, 51000: 1, 51001: 2}, {40001}), (1, 2))
        self.assertEqual(B.reset_deltas({}, {40001: 1}, frozenset()), (0, 1))
        self.assertEqual((B.reset_deltas(None, {}, {1}), B.reset_deltas({}, None, {1})), ((-1, -1), (-1, -1)))

    def assertNotStale(self, st, resets, other):
        """The attempt failed unclassified with these counts, and the write test fails."""
        (attempt,) = self.attempts(st)
        self.assertEqual((attempt["outcome"], attempt["db_resets"], attempt["db_resets_other"]),
                         (B.FAILED, resets, other))
        self.assertEqual([(c["ok"], c["attempts"], c["stale_first"]) for c in self.write_check(st)], [(False, 1, 0)])

    def test_a_reset_during_the_wait_for_the_sign_in_budget_is_recorded_and_is_not_evidence(self):
        # The run's sign-ins make the write test wait for its budget; a restored connection
        # is reset meanwhile (the application's own pool, say), and one made since the
        # restore too, then the login fails with a 500 and no reset of its own. The wait's
        # reset toward the restored port is recorded (db_resets_wait), the other is not.
        st, c1, c2 = self.restored_pair()
        st.sign_ins += [self.clock.t] * B.SIGN_IN_BUDGET[0]
        waits = []

        def sleep(s):
            if not waits:
                self.reset()
                self.reset(self.NEW_PORT)
            waits.append(s)
            self.clock.sleep(s)
        self.answers = [500, 500, 500, self.written()]
        with mock.patch.object(B.time, "sleep", sleep):
            st.write_test(st.sources["fc"], c1, c2)
        self.assertGreater(waits[0], 60)   # it did wait for the budget
        self.assertNotStale(st, 0, 0)
        self.assertEqual(self.attempts(st)[0]["db_resets_wait"], 1)

    def test_a_sign_in_with_no_wait_for_its_budget_records_no_reset_during_one(self):
        st, c1, c2 = self.restored_pair()
        self.answers = [self.stale(), 500, 500, self.written(), 200, 200]
        st.write_test(st.sources["fc"], c1, c2)
        self.assertEqual([(a["db_resets"], a["db_resets_wait"]) for a in self.attempts(st)], [(1, 0), (0, 0)])

    def test_a_reset_toward_a_connection_that_was_not_restored_is_not_evidence(self):
        # the reset goes to a connection made since the restore (the forwarder's, or the
        # application's new one), not to a restored one
        st, c1, c2 = self.restored_pair()
        self.answers = [self.stale(port=self.NEW_PORT), 500, 500, self.written()]
        st.write_test(st.sources["fc"], c1, c2)
        self.assertNotStale(st, 0, 1)

    def test_a_probe_answered_with_an_error_is_not_a_database_that_answers(self):
        # The fresh connection's database answers its startup with E (still starting up,
        # out of connections): the real probe, against a server that does so.
        st, c1, c2 = self.restored_pair()
        port, _ = self.pg_listener(lambda conn: (pg_read_startup(conn), conn.sendall(pg_error("57P03"))))
        self.answers = [self.stale(), 500, 500, self.written()]
        with mock.patch.object(B, "probe_db", lambda host, login: REAL_PROBE_DB("127.0.0.1", login, port, 2)):
            st.write_test(st.sources["fc"], c1, c2)
        self.assertEqual(self.only(st, "failure_state")["probe_db_error"], B.PROBE_DB_REFUSED)
        self.assertEqual(self.attempts(st)[0]["probe_db_answered"], 0)
        self.assertNotStale(st, 1, 0)

    def pg_listener(self, serve):
        """A local port whose server answers the SSL request with N, then runs
        serve(connection) once."""
        srv = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(srv.close)

        def one():
            conn, _ = srv.accept()
            with conn:
                conn.settimeout(5)
                conn.recv(8)
                conn.sendall(b"N")
                serve(conn)
        t = threading.Thread(target=one, daemon=True)
        t.start()
        self.addCleanup(t.join, 5)
        return srv.getsockname()[1], t

    def test_the_probe_signs_in_as_the_copy_of_each_kind_is_reached(self):
        # fc_both's server in its microVM trusts postgres from the namespace's end; a cold
        # copy's database in the source's server goes by the copy's name; every other copy
        # by the source's database's, which a forwarder renames
        st = self.stage()
        for server, method, database in (("fc_both", B.IN_VM, None), ("cold", "dump", "copy1"),
                                         ("cold", "cpreflink", mf.DB), ("criu", "dump", mf.DB),
                                         ("fc", "dump", mf.DB)):
            with self.subTest(server=server, method=method):
                self.logins.clear()
                c = B.Copy(server, method, 1, 1)
                c.server = types.SimpleNamespace(alive=lambda: True)
                st.copy_state(c)
                self.assertEqual(self.logins, [("postgres", "", mf.DB) if database is None
                                               else (mf.ROLE, "pw", database)])

    def test_the_retry_keeps_the_runs_sign_ins_under_the_limit(self):
        st, c1, c2 = self.restored_pair()
        st.sign_ins.append(self.clock.t)   # a sign-in just before the write test
        self.answers = [self.stale(), 500, 500, self.written(), 200, 200]
        st.write_test(st.sources["fc"], c1, c2)
        self.assertEqual(len(st.sign_ins), 3)
        self.assertLess(B.most_in_window(st.sign_ins, B.SIGN_IN_LIMIT[1]), B.SIGN_IN_LIMIT[0])
        self.assertEqual([c["ok"] for c in self.write_check(st)], [True])

    def test_the_copy_db_stopped_fault_stops_the_first_cluster_copys_server_and_its_write_is_rejected(self):
        stopped = []
        for method, expect in (("dump", []), ("cpreflink", ["/d/copy1"]), ("snap", ["/d/copy1"])):
            with self.subTest(method):
                st, c1, c2 = self.restored_pair()
                st.fault, st.fault_db_done = "copy_db_stopped", method == "snap"   # snap: after the fault ran
                c1.method, c1.fork = method, types.SimpleNamespace(datadir="/d/copy1")
                self.answers = [self.stale(), 500, 500, self.written(), 200, 200]
                read, down = B.fingerprint, []

                def fingerprint(pg, only=None):
                    if down and pg.sock == "/run/copy1":
                        raise B.DbUnread("psql failed")
                    return read(pg, only)

                def stop(datadir):
                    # as on the VM: the stopped server answers neither a fresh connection
                    # nor the fingerprint after the sign-in
                    stopped.append(datadir)
                    down.append(datadir)
                    return True
                with mock.patch.object(B, "stop_postmaster", stop), mock.patch.object(B, "fingerprint", fingerprint), \
                        mock.patch.object(B, "probe_db",
                                          lambda host, login: {**PROBED, "probe_db_answered": int(not down)}):
                    st.write_test(st.sources["fc"], c1, c2)
                self.assertEqual(stopped, expect)
                if method == "cpreflink":
                    self.assertTrue(st.fault_db_done)
                    attempt = self.only(st, "write_attempt")
                    self.assertEqual((attempt["attempt"], attempt["outcome"], attempt["probe_db_answered"],
                                      attempt["tables_written"]), (1, B.FAILED, 0, -1))
                    where = {"server": "fc", "method": "cpreflink", "rep": 1}
                    self.assertEqual(self.write_check(st), [{"check": "write_isolated", "ok": False, **where,
                                                             "sign_in_failed": 0, "db_read": 0,
                                                             "unread_where": B.UNREAD_WHERE["write"]}])


    def test_a_source_whose_sign_in_gets_no_answer_fails_its_steps_with_its_state(self):
        st = self.stage()
        self.answers = [200, "hang"]
        vm = types.SimpleNamespace(alive=lambda: False)
        ok = st.source_sign_in({"source": "fc"}, "fc", {}, st.sources["fc"].pg, B.http_client(), ns="mfbs1", srv=vm)
        self.assertFalse(ok)
        self.assertEqual([c for c in st.checks if c["check"] == "session_steps"],
                         [{"check": "session_steps", "ok": False, "source": "fc", "steps": 2, "failing": 1}])
        failure = self.only(st, "session_failure")
        self.assertEqual((failure["during"], failure["step"], failure["answered"]), (B.DURING["source"], "B", 1))
        self.assertEqual(self.only(st, "failure_state")["server_running"], 0)
        self.assertEqual(self.netns[:2], ["mfbs1", "mfbs1"])

    # -- the bound on every request

    def test_every_client_of_stage_b_waits_request_s_at_most(self):
        st = self.stage()
        st.sign_in()
        self.assertEqual(self.timeouts, [B.REQUEST_S])
        self.assertEqual(B.REQUEST_S, 104)   # README.md, Bounds: 4 times the quick run's longest step
        tree = ast.parse(SRC)
        self.assertEqual(unbounded_clients(tree), [])
        self.assertEqual(run_sessions_on_their_own_client(tree), [])
        self.assertGreaterEqual(sum(1 for _ in calls(tree, "Client")), 1)
        self.assertGreaterEqual(sum(1 for _ in calls(tree, "run_session")), 2)
        # the guards catch the forms that waited 300 s
        bad = "def f():\n    c = session_http.Client(mf.BASE_URL)\n    session_http.run_session(p, u, c)\n"
        self.assertEqual((unbounded_clients(ast.parse(bad)), run_sessions_on_their_own_client(ast.parse(bad))),
                         ([2], [3]))

    def test_a_failed_request_is_numbered_by_how_it_failed(self):
        errors = (socket.timeout("t"), TimeoutError(), ConnectionRefusedError(), ConnectionResetError(),
                  http.client.RemoteDisconnected("closed"), BrokenPipeError(), OSError(errno.EHOSTUNREACH, "x"),
                  http.client.BadStatusLine("x"))
        self.assertEqual([B.request_error(e) for e in errors], [1, 1, 2, 3, 3, 3, 4, 5])

    def test_the_summary_counts_failed_sign_ins_and_lists_each_failed_session(self):
        lines = B.summary_b(summary_samples(), [], "full").splitlines()
        # fc cpreflink: one write test isolated, one whose sign-in failed, from before write
        # tests were made in attempts; fc snap: isolated after a stale first attempt's retry
        self.assertIn("| fc | cpreflink | 2 | 1 | 1 | 0 of 1 | 1 |", lines)
        self.assertIn("| fc | snap | 1 | 1 | 0 | 1 of 1 | 1 |", lines)
        self.assertIn("| cold | dump | 1 | 1 | 0 | 0 of 1 | 1 |", lines)
        self.assertIn("| fc_both | none | source | C | 1 | 30000 |", lines)
        self.assertIn("| fc | cpreflink | write | A | 3 | 12 |", lines)

    def test_the_summary_says_how_long_a_microVM_source_that_was_never_ready_was_waited_for(self):
        self.assertIn("- The fc_both source microVM did not answer its ready page; it was waited for 300012 ms, "
                      "with 40 requests, of which 3 answered.",
                      B.summary_b(summary_samples(), [], "full").splitlines())

    def test_the_summary_shows_this_vms_lowest_available_memory_over_every_read_and_each_sources_size(self):
        samples = summary_samples()
        # the sources' 3 reads (5000), every copy's (4000), and one failure state's (3100);
        # a failure state that could not read it (-1) is left out
        reads = 3 + sum(1 for s in samples if s["kind"] == "copy") + 1
        self.assertEqual(B.memory_low(samples), (3100, reads))
        self.assertIsNone(B.memory_low([{"kind": "copy", "vm_memavailable_mib": -1}]))
        text = B.summary_b(samples, [], "quick")
        self.assertIn(f"This VM's available memory at its lowest: 3100 MiB, the least of {reads} reads", text)
        self.assertIn("its database's fingerprint took 2100 ms; its microVM has 4 vCPUs and 2063 MiB, of which "
                      "1166.2 MiB for its data directory.", text)
        self.assertIn("its shared buffers are 128 MiB.", text)

    def test_a_further_copys_memory_counts_a_microVMs_guest_memory_once(self):
        # fc's guest holds 356 MiB of hugetlb pages, fc_both's 544 MiB; PSS (120.5) does not
        # count them, and a copy without a microVM holds none. Each uffd handler's PSS (the
        # page cache of the snapshot's memory, 357.5 and 545.5) is shown apart and is not
        # in the sum, which would count the guest's memory twice.
        samples = summary_samples()
        lines = B.summary_b(samples, [], "full").splitlines()
        head = next(line for line in lines
                    if line.startswith("| server | database | memory (MiB, PSS, the uffd handler left out) |"))
        self.assertIn("| uffd handler (MiB, PSS: the snapshot file's page cache, shared, which the kernel can drop) "
                      "| hugetlb (MiB, a microVM's guest memory) | memory with hugetlb (MiB, PSS + hugetlb) |", head)
        row = {sv: next(line for line in lines if line.startswith(f"| {sv} | {m} | 120.5 "))
               for sv, m in (("fc", "dump"), ("fc_both", B.IN_VM), ("criu", "dump"), ("cold", "snap"))}
        self.assertIn("| 120.5 (120.5 to 120.5, n=2) | 357.5 (357.5 to 357.5, n=2) | 356.0 (356.0 to 356.0, n=2) "
                      "| 476.5 (476.5 to 476.5, n=2) |", row["fc"])
        self.assertIn("| 545.5 (545.5 to 545.5, n=2) | 544.0 (544.0 to 544.0, n=2) | 664.5 (664.5 to 664.5, n=2) |",
                      row["fc_both"])
        for sv in ("criu", "cold"):
            self.assertIn("| 0.0 (0.0 to 0.0, n=2) | 0.0 (0.0 to 0.0, n=2) | 120.5 (120.5 to 120.5, n=2) |", row[sv])
        for s in samples:   # a microVM's hugetlb unread: no sum is made up
            if s["kind"] == "copy" and s["server"] == "fc":
                s["fc_hugetlb_kib"] = -1
        unread = next(line for line in B.summary_b(samples, [], "full").splitlines()
                      if line.startswith("| fc | dump | 120.5 "))
        self.assertIn("| 120.5 (120.5 to 120.5, n=2) | 357.5 (357.5 to 357.5, n=2) | none | none |", unread)

    # -- a database that does not answer

    def test_a_write_test_whose_database_hangs_fails_with_db_read_0_and_the_pair_goes_on(self):
        where = {"server": "fc", "method": "cpreflink", "rep": 1}
        for at in ("before the sign-in", "after it"):
            with self.subTest(at):
                st, waits, answered = self.stage(), [], B.run_group

                def run(cmd, input=None, env=None, timeout=None):
                    # psql of a database that never answers: the call ends at its bound
                    if at == "before the sign-in" and any(str(a).endswith("/psql") for a in cmd):
                        waits.append(timeout)
                        raise subprocess.TimeoutExpired(cmd, timeout)
                    return answered(cmd, input, env, timeout)

                def fingerprint(pg, only=None):
                    if at == "after it" and st.sign_ins:
                        raise B.DbUnread("psql did not end in time")
                    return mf.fingerprint(pg, only) if at == "before the sign-in" else {"a.t": (1, 1, 1)}
                with mock.patch.object(B, "run_group", run), mock.patch.object(B, "fingerprint", fingerprint):
                    st.fork_method("fc", "cpreflink", 1)
                self.assertEqual([c for c in st.checks if c["check"] == "write_isolated"],
                                 [{"check": "write_isolated", "ok": False, **where, "sign_in_failed": 0, "db_read": 0,
                                   "unread_where": B.UNREAD_WHERE["write"]}])
                self.assertEqual(self.only(st, "isolation"),
                                 {"kind": "isolation", **where, "isolated": 0, "sign_in_failed": 0, "db_read": 0,
                                  "unread_where": B.UNREAD_WHERE["write"]})
                self.assertEqual(len(st.sign_ins), int(at == "after it"))
                # one bounded wait, not one per table; then the source's steps and the cleanup
                self.assertEqual(waits, [B.psql_limit(B.QUERY_S)] if at == "before the sign-in" else [])
                self.assertEqual([(c["check"], c["ok"]) for c in st.checks if c["check"] != "write_isolated"],
                                 [("source_still_serves", True), ("copies_cleaned", True)])
                self.assertEqual(st.live, [])
                self.assertCounted(st)

    def test_a_copy_whose_database_does_not_answer_fails_its_own_database_check_and_the_pair_goes_on(self):
        st, made = self.stage(), []

        def make_copy(server, method, rep, k):
            c = B.Copy(server, method, rep, k)
            st.live.append(c)
            made.append(k)
            raise B.DbUnread("psql did not end in time")   # any query of the copy's path
        st.make_copy = make_copy
        st.fork_method("fc", "cpreflink", 1)
        self.assertEqual(made, [1])   # no second copy of the pair
        self.assertEqual(st.checks[0], {"check": "copy_own_database", "ok": False, "server": "fc",
                                        "method": "cpreflink", "rep": 1, "copy": 1, "db_read": 0,
                                        "unread_where": B.UNREAD_WHERE["fork"]})
        self.assertEqual([c["check"] for c in st.checks[1:]], ["source_still_serves", "copies_cleaned"])
        self.assertEqual(st.live, [])


class FirecrackerApi(unittest.TestCase):
    """A call of Firecracker's API reaches a socket whose file exists before it listens."""

    def api_after(self, bind_s, listen_s, running=True):
        """MicroVM.api against a Unix socket bound after bind_s and listening after
        listen_s (None: never), which answers 204, while Firecracker runs or not; returns
        the call's seconds, raising what the call raised."""
        root = tempfile.mkdtemp(prefix="mf-fcapi.")
        self.addCleanup(shutil.rmtree, root, True)
        path = os.path.join(root, "api.sock")
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(srv.close)

        def serve():
            time.sleep(bind_s)
            srv.bind(path)
            if listen_s is None:
                return
            time.sleep(listen_s - bind_s)
            srv.listen(1)
            c, _ = srv.accept()
            with c:
                got = b""
                while not got.endswith(b"\r\n\r\n{}"):   # the headers, then the body {}
                    got += c.recv(65536) or b"\r\n\r\n{}"
                c.sendall(b"HTTP/1.1 204 No Content\r\n\r\n")
        t = threading.Thread(target=serve, daemon=True)
        t.start()
        self.addCleanup(t.join, 5)
        vm = B.MicroVM("ns", root, path, os.devnull)
        vm.proc = types.SimpleNamespace(poll=lambda: None if running else 1, pid=1)
        if bind_s == 0:
            time.sleep(0.05)    # the file exists before the call, as after MicroVM.start
        t0 = time.monotonic()
        try:
            vm.api("PUT", "/snapshot/load", {})
        finally:
            self.elapsed = time.monotonic() - t0
        return self.elapsed

    def test_a_call_waits_for_firecracker_to_listen_on_a_socket_whose_file_exists(self):
        self.assertGreaterEqual(self.api_after(0, 0.3), 0.2)

    def test_a_call_waits_for_the_socket_file_to_appear(self):
        self.assertGreaterEqual(self.api_after(0.2, 0.3), 0.2)

    def test_a_call_to_a_firecracker_that_has_ended_fails_at_once(self):
        with self.assertRaises(ConnectionRefusedError):
            self.api_after(0, None, running=False)
        self.assertLess(self.elapsed, 0.2)

    def test_a_call_to_a_socket_never_listened_on_fails_with_its_error_after_the_bound(self):
        with mock.patch.object(B, "API_CONNECT_S", 0.3), self.assertRaises(ConnectionRefusedError):
            self.api_after(0, None)
        self.assertGreaterEqual(self.elapsed, 0.3)
        self.assertLess(self.elapsed, 2)


class FailureState(unittest.TestCase):
    """What failure_state reads, each part bounded and recorded as counts."""

    def test_the_processes_are_counted_by_state_in_their_users_namespace_only(self):
        procs = ([(1000, "net:[1]", s, pid, 10 * pid) for pid, s in enumerate("RSDZI", start=1)]
                 + [(1000, "net:[2]", "R", 6, 600), (0, "net:[1]", "R", 7, 700)])
        self.assertEqual(procstate.app_counts(procs, 1000, "net:[1]"),
                         {"app_running": 1, "app_sleeping": 1, "app_disk_wait": 1, "app_zombie": 1, "app_other": 1,
                          "app_ticks": 150, "app_advanced": -1, "app_still": -1})
        self.assertEqual(procstate.app_ticks(procs, 1000, "net:[1]"), {1: 10, 2: 20, 3: 30, 4: 40, 5: 50})
        self.assertEqual(procstate.app_counts(procs, None, "net:[1]"),
                         {"app_ticks": 0, "app_advanced": -1, "app_still": -1})   # no such user

    def test_a_second_read_counts_the_processes_that_spent_cpu_since_the_first(self):
        first = [(1000, "net:[1]", "S", 1, 10), (1000, "net:[1]", "S", 2, 20), (1000, "net:[1]", "R", 3, 30)]
        second = [(1000, "net:[1]", "S", 1, 10), (1000, "net:[1]", "R", 2, 25), (1000, "net:[1]", "R", 4, 5)]
        got = procstate.app_counts(second, 1000, "net:[1]", procstate.app_ticks(first, 1000, "net:[1]"))
        # 1 spent none; 2 spent 5 ticks; 4 is new and 3 is gone, so neither is compared
        self.assertEqual((got["app_advanced"], got["app_still"], got["app_ticks"]), (1, 1, 40))

    def fake_proc(self):
        """A /proc with process 41 (its command holding ") S"), its sockets 9001 and
        9002 and a file, and 42, whose stat is cut short."""
        root = tempfile.mkdtemp(prefix="mf-stage-b-proc.")
        self.addCleanup(shutil.rmtree, root)
        for pid, stat in ((41, "41 (a) S b) S 1 2 3 4 5 6 7 8 9 10 70 30 0 0\n"), (42, "42 (c) R 1 2\n")):
            os.makedirs(f"{root}/{pid}/ns")
            os.makedirs(f"{root}/{pid}/fd")
            os.symlink("net:[7]", f"{root}/{pid}/ns/net")
            with open(f"{root}/{pid}/stat", "w") as f:
                f.write(stat)
        for fd, target in (("3", "socket:[9001]"), ("4", "socket:[9002]"), ("5", "/tmp/x")):
            os.symlink(target, f"{root}/41/fd/{fd}")
        os.makedirs(f"{root}/self")   # not a process number
        return root

    def test_a_processs_ticks_are_its_user_and_system_time_and_a_short_stat_is_skipped(self):
        root = self.fake_proc()
        self.assertEqual(procstate.read_procs(root), [(os.getuid(), "net:[7]", "S", 41, 100)])
        self.assertEqual(procstate.socket_inodes([41, 42, 43], root), {"9001", "9002"})

    HEAD = ("  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n")

    @staticmethod
    def tcp_line(i, local, peer, st, timer="00:00000000", retransmits="00000000", inode="0"):
        return f"   {i}: {local} {peer} {st} 00000000:00000000 {timer} {retransmits}  1001        0 {inode} 1\n"

    def test_the_sockets_toward_the_database_port_are_counted_by_side_and_state(self):
        tcp = self.HEAD + "".join(self.tcp_line(i, *x) for i, x in enumerate((
            ("0100007F:1538", "00000000:0000", "0A"),     # the database listens: not counted
            ("0200A8C0:D431", "0100A8C0:1538", "01"),     # the application's connections
            ("0200A8C0:D432", "0100A8C0:1538", "02"),
            ("0200A8C0:D433", "0100A8C0:1538", "08"),
            ("0200A8C0:D434", "0100A8C0:1538", "06"),
            ("0100A8C0:1538", "0200A8C0:D431", "01"),     # the database's end
            ("0200A8C0:0BB8", "0100A8C0:D000", "01")))) + "   7: short\n"   # another port; a broken line
        tcp6 = self.HEAD + self.tcp_line(0, "00000000000000000000000001000000:D440",
                                         "00000000000000000000000001000000:1538", "01")
        self.assertEqual(procstate.tcp_counts([tcp, tcp6], 5432),
                         {"to_db_ESTABLISHED": 2, "to_db_SYN_SENT": 1, "to_db_CLOSE_WAIT": 1, "to_db_other": 1,
                          "at_db_ESTABLISHED": 1})

    def test_only_the_applications_own_sockets_count_toward_the_database_with_their_retransmits_and_timers(self):
        tcp = self.HEAD + "".join(self.tcp_line(i, *x) for i, x in enumerate((
            ("0200A8C0:D431", "0100A8C0:1538", "01", "01:00000040", "00000003", "11"),   # retransmitting
            ("0200A8C0:D432", "0100A8C0:1538", "01", "02:00000F00", "00000000", "12"),   # keepalive timer on
            ("0200A8C0:D433", "0100A8C0:1538", "01", "00:00000000", "00000000", "13"),   # idle
            ("0200A8C0:D434", "0100A8C0:1538", "02", "01:00000040", "00000002", "14"),   # SYN_SENT: not timed
            ("0200A8C0:D435", "0100A8C0:1538", "01", "01:00000040", "00000005", "99"),   # another process's
            ("0100A8C0:1538", "0200A8C0:D431", "01", "01:00000040", "00000001", "98"))))  # the database's end
        got = procstate.tcp_counts([tcp], 5432, own={"11", "12", "13", "14"})
        self.assertEqual({k: got[k] for k in ("to_db_ESTABLISHED", "to_db_SYN_SENT", "to_db_retransmitting",
                                              "to_db_timer_on", "at_db_ESTABLISHED")},
                         {"to_db_ESTABLISHED": 3, "to_db_SYN_SENT": 1, "to_db_retransmitting": 1, "to_db_timer_on": 2,
                          "at_db_ESTABLISHED": 1})
        self.assertEqual(procstate.tcp_counts([tcp], 5432)["to_db_ESTABLISHED"], 4)   # unfiltered

    def test_the_last_whole_state_line_is_read_and_any_other_is_none(self):
        line = STATE_LINE + " seq=4"
        got = procstate.parse_state_line("mfstate app_R=9\n" + STATE_LINE.replace("=0", "=7", 1) + "\nnoise\n" + line)
        self.assertEqual(got, {**{k: i for i, k in enumerate(procstate.STATE_KEYS)}, "seq": 4})
        for text in ("", "noise", "mfstate app_R=1", STATE_LINE.replace("=1", "=x", 1)):
            self.assertIsNone(procstate.parse_state_line(text), text)
        # a last line still being written gives the whole one before it
        for torn in (line[:len(line) // 2], line[:line.rindex("=") + 1], STATE_LINE.rsplit(" ", 1)[0] + " seq=5"):
            with self.subTest(torn=torn[-12:]):
                self.assertEqual(procstate.parse_state_line(f"{line}\n{torn}"), got)

    def test_a_consoles_state_is_its_last_line_and_how_many_it_wrote(self):
        root = tempfile.mkdtemp(prefix="mf-stage-b-console.")
        self.addCleanup(shutil.rmtree, root)
        console = os.path.join(root, "fc.log")
        ticks = procstate.STATE_KEYS.index("app_ticks")   # STATE_LINE's app_ticks
        advancing = STATE_LINE.replace(f" app_ticks={ticks} ", " app_ticks=99 ") + " seq=3"
        slept = []
        for how, lines in (("stalled", []), ("advancing", [advancing])):
            with self.subTest(how):
                with open(console, "w") as f:
                    f.write(f"[ 1.0] a kernel line\n{STATE_LINE} seq=1\n{STATE_LINE} seq=2\n")
                old = time.time() - 4
                os.utime(console, (old, old))

                def sleep(s, lines=lines):
                    slept.append(s)
                    with open(console, "a") as f:
                        f.writelines(line + "\n" for line in lines)
                with mock.patch.object(B.time, "sleep", sleep):
                    got = B.guest_state(console)
                self.assertEqual((got["guest_read"], got["guest_lines"], got["guest_app_sleeping"]),
                                 (1, 2 + len(lines), 1))
                self.assertEqual((got["guest_seq"], got["guest_advanced"], got["guest_ticks_first"],
                                  got["guest_ticks_second"]),
                                 (3, 1, ticks, 99) if lines else (2, 0, ticks, ticks))
                self.assertGreaterEqual(got["guest_age_ms"], 3000)   # its age at the first read
        self.assertEqual(slept, [B.GUEST_AGAIN_S] * 2)
        with mock.patch.object(B.time, "sleep", lambda s: None):
            absent = B.guest_state(os.path.join(root, "absent"))
        self.assertEqual(absent, {**B.GUEST_UNREAD, "guest_read": 0, "guest_lines": 0})
        self.assertEqual(set(absent), set(B.GUEST_UNREAD))

    def test_the_databases_activity_is_counted_or_unread(self):
        class Pg:
            db, asked = "copy3", []

            def __init__(pg, rows):
                pg.result = rows

            def rows(pg, sql, db=None):
                pg.asked.append((sql, db))
                if isinstance(pg.result, Exception):
                    raise pg.result
                return pg.result
        pg = Pg([("3", "1", "1", "1", "0", "42")])
        self.assertEqual(B.db_activity(pg), {"db_read": 1, "db_backends": 3, "db_active": 1, "db_idle": 1,
                                             "db_idle_in_transaction": 1, "db_active_waiting": 0, "db_sessions": 42})
        sql, db = pg.asked[0]
        self.assertEqual((db, sql.count("'copy3'")), ("postgres", 2))   # asked of the copy's database by name
        for rows in (RuntimeError("psql failed"), [("1", "2")], [("x",) * 6]):
            self.assertEqual(B.db_activity(Pg(rows)), {"db_read": 0, **{k: -1 for k in B.DB_ACTIVITY}})
        self.assertEqual(B.db_activity(None)["db_read"], 0)

    def test_a_state_that_cannot_be_read_in_any_part_is_recorded_as_unread_and_nothing_escapes(self):
        root = tempfile.mkdtemp(prefix="mf-stage-b-gone.")
        self.addCleanup(shutil.rmtree, root)
        st, ran, notes = B.StageB.__new__(B.StageB), [], []

        def alive():
            raise RuntimeError("the server's handle is broken")
        # the namespaces' paths are gone, through the real in_netns
        with mock.patch.object(B, "ROOT_NS", os.path.join(root, "gone-root")), \
                mock.patch.object(B, "run", lambda *a, **k: ran.append(a)), \
                mock.patch.object(B, "run_group", lambda *a, **k: ran.append(a)), \
                mock.patch.object(B, "probe_db", lambda *a, **k: ran.append(a)), \
                mock.patch.object(B, "vm_state", functools.partial(B.vm_state, os.path.join(root, "gone-proc"))), \
                mock.patch.object(B.time, "sleep", lambda s: None), mock.patch.object(B, "note", notes.append):
            got = st.failure_state(os.path.join(root, "gone-copy"), "fc", B.PgAt("/s", mf.DB), alive,
                                   types.SimpleNamespace(console=os.path.join(root, "absent.log"),
                                                         proc=types.SimpleNamespace(pid=999999999)))
        self.assertEqual(got, {"server_running": -1, **B.VM_UNREAD, **B.STATE_UNREAD, **B.DB_UNREAD,
                               **B.PROBE_UNREAD, **B.GUEST_UNREAD, "guest_read": 0, "guest_lines": 0})
        self.assertEqual(ran, [])
        self.assertEqual(len(notes), 5)   # the server, this VM, the processes, the database, the probe
        self.assertTrue(all(type(v) is int for v in got.values()))

    def test_a_failure_state_reads_this_vm_and_a_microVMs_firecracker_by_its_process(self):
        st, asked = B.StageB.__new__(B.StageB), []
        st.sec = {}
        vm = types.SimpleNamespace(console="/c.log", proc=types.SimpleNamespace(pid=41))
        with mock.patch.object(B, "vm_state", lambda: {"vm_load1_x100": 157, "vm_memavailable_mib": 2000}), \
                mock.patch.object(B, "guest_state", lambda console, pid: asked.append((console, pid)) or {"fc_ticks": 7}), \
                mock.patch.object(B, "in_netns", lambda name: contextlib.nullcontext()), \
                mock.patch.object(B, "run", lambda *a, **k: types.SimpleNamespace(stdout="")), \
                mock.patch.object(B, "db_activity", lambda pg: {}), mock.patch.object(B, "probe_db", lambda h, l: {}), \
                mock.patch.object(B, "probe_host", lambda s: None), mock.patch.object(B, "note", lambda t: None):
            got = st.failure_state("mfb1", "fc", None, True, vm)
            plain = st.failure_state("mfb1", "process", None, True)
        self.assertEqual(asked, [("/c.log", 41)])
        self.assertEqual((got["vm_load1_x100"], got["vm_memavailable_mib"], got["fc_ticks"]), (157, 2000, 7))
        self.assertEqual(plain["vm_memavailable_mib"], 2000)
        self.assertFalse(set(B.GUEST_UNREAD) & set(plain))   # no microVM: no guest_ or fc_ keys

    def ready_wait(self, answers, alive=lambda: True, wait_s=0.15):
        """wait_ready_at against a client that gives answers in turn (a status, or an
        exception to raise), the last one from then on."""
        st = B.StageB.__new__(B.StageB)
        st.prof = types.SimpleNamespace(p={"ready_path": "/ready"})
        given = iter(answers)
        last = [None]

        def request(method, path, deadline=None):
            last[0] = next(given, last[0])
            if isinstance(last[0], BaseException):
                raise last[0]
            return last[0], {}, b"", 1.0
        vm = types.SimpleNamespace(alive=alive)
        with mock.patch.object(B, "http_client", lambda: types.SimpleNamespace(request=request)):
            return st.wait_ready_at(vm, time.monotonic() + wait_s)

    def test_a_ready_wait_that_runs_out_says_how_many_requests_it_made_and_how_the_last_went(self):
        with self.assertRaises(B.NotReady) as e:
            self.ready_wait([ConnectionRefusedError(), 503])
        w = e.exception.wait
        self.assertEqual(str(e.exception), "the microVM was not ready in time")
        self.assertGreater(w["attempts"], 2)
        self.assertEqual((w["answered"], w["last_status"], w["last_error"], w["vm_running"]),
                         (w["attempts"] - 1, 503, 2, 1))
        self.assertGreaterEqual(w["waited_ms"], 150)
        self.assertEqual(B.ready_facts(**w), w)   # every key is a fact of ready_facts
        with self.assertRaises(B.NotReady) as e:
            self.ready_wait([socket.timeout()])
        self.assertEqual((e.exception.wait["answered"], e.exception.wait["last_error"]), (0, 1))

    def test_a_ready_wait_whose_microVM_ends_says_so_and_a_ready_page_ends_the_wait(self):
        ends = iter([True, True, False])
        with self.assertRaises(B.NotReady) as e:
            self.ready_wait([ConnectionRefusedError()], alive=lambda: next(ends), wait_s=10)
        self.assertEqual(str(e.exception), "the microVM ended before it was ready")
        self.assertEqual((e.exception.wait["attempts"], e.exception.wait["vm_running"]), (2, 0))
        self.assertIsInstance(self.ready_wait([503, 200], wait_s=10), float)

    def test_a_failed_ready_wait_records_how_it_went_and_how_the_source_stands_then_raises(self):
        st, recs, asked = B.StageB.__new__(B.StageB), [], []
        wait = B.ready_facts(attempts=9, answered=0, last_error=2, waited_ms=300000)
        src = types.SimpleNamespace(server="fc_both", ns="mfbs2", neon=False, vm=types.SimpleNamespace(alive=lambda: True))

        def not_ready(vm, deadline):
            raise B.NotReady("the microVM was not ready in time", wait)
        st.wait_ready_at = not_ready
        st.sample = lambda kind, **kw: recs.append({"kind": kind, **kw})
        st.failure_state = lambda ns, server, pg, alive, vm=None: asked.append((ns, server, pg, vm)) or {"fc_ticks": 4}
        with mock.patch.object(B, "in_netns", lambda name: contextlib.nullcontext()), \
                self.assertRaises(B.NotReady):
            st.wait_ready(src, "pg", time.monotonic())
        self.assertEqual(asked, [("mfbs2", "fc_both", "pg", src.vm)])
        self.assertEqual(recs, [{"kind": "ready_failure", "server": "fc_both", **B.source_key(src), **wait},
                                {"kind": "failure_state", "server": "fc_both", **B.source_key(src),
                                 "during": B.DURING["ready"], "fc_ticks": 4}])

    def fake_vm_proc(self):
        """A /proc with this VM's load and memory, and Firecracker as process 50 with
        three threads."""
        root = tempfile.mkdtemp(prefix="mf-stage-b-vmproc.")
        self.addCleanup(shutil.rmtree, root)
        with open(f"{root}/loadavg", "w") as f:
            f.write("1.57 0.90 0.50 2/300 1234\n")
        with open(f"{root}/meminfo", "w") as f:
            f.write("MemTotal:       8000000 kB\nMemAvailable:   2048000 kB\n")
        for t, state in ((50, "S"), (51, "R"), (52, "D")):
            os.makedirs(f"{root}/50/task/{t}")
            with open(f"{root}/50/task/{t}/stat", "w") as f:
                f.write(f"{t} (fc_vcpu 0) {state} 1 2 3 4 5 6 7 8 9 10 11 12 0 0\n")
        self.fc_stat(root, majflt=3, utime=100, stime=20)
        return root

    @staticmethod
    def fc_stat(root, majflt, utime, stime):
        # after the command: state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt utime stime
        with open(f"{root}/50/stat", "w") as f:
            f.write(f"50 (firecracker) S 1 2 3 4 5 6 7 8 {majflt} 0 {utime} {stime} 0 0\n")

    def test_this_vms_load_and_available_memory_are_read_as_integers(self):
        self.assertEqual(B.vm_state(self.fake_vm_proc()), {"vm_load1_x100": 157, "vm_memavailable_mib": 2000})

    def test_firecrackers_ticks_and_major_faults_between_two_reads_and_its_threads_by_state(self):
        root = self.fake_vm_proc()
        first = B.fc_read(50, root)
        self.assertEqual(first, (120, 3, ["S", "R", "D"]))
        self.fc_stat(root, majflt=9, utime=101, stime=20)
        os.makedirs(f"{root}/50/task/53")
        with open(f"{root}/50/task/53/stat", "w") as f:
            f.write("53 (x) Z 1\n")
        self.assertEqual(B.fc_counts(first, B.fc_read(50, root)),
                         {"fc_ticks": 1, "fc_majflt": 6, "fc_threads_running": 1, "fc_threads_sleeping": 1,
                          "fc_threads_disk_wait": 1, "fc_threads_other": 1})
        self.assertEqual(B.fc_counts(None, first), B.FC_UNREAD)
        self.assertEqual(B.fc_counts(first, None), B.FC_UNREAD)

    def test_a_guest_state_reads_firecracker_at_the_same_two_moments_as_the_console(self):
        root = self.fake_vm_proc()
        console = os.path.join(root, "fc.log")
        with open(console, "w") as f:
            f.write(f"{STATE_LINE} seq=1\n")
        # between the reads Firecracker spends 5 ticks and takes 2 major faults
        with mock.patch.object(B.time, "sleep", lambda s: self.fc_stat(root, majflt=5, utime=105, stime=20)):
            got = B.guest_state(console, 50, proc=root)
        self.assertEqual((got["fc_ticks"], got["fc_majflt"], got["fc_threads_disk_wait"]), (5, 2, 1))
        with mock.patch.object(B.time, "sleep", lambda s: None):
            gone = B.guest_state(console, 77, proc=root)   # no such process
            none = B.guest_state(console, proc=root)
        self.assertEqual({k: gone[k] for k in B.FC_UNREAD}, B.FC_UNREAD)
        self.assertEqual({k: none[k] for k in B.FC_UNREAD}, B.FC_UNREAD)
        self.assertEqual(none["guest_read"], 1)

    def test_the_guests_iowait_and_steal_are_the_ticks_between_two_reads_of_proc_stat(self):
        stat = "cpu  10 1 20 900 33 0 2 44 0 0\ncpu0 5 0 10 450 16 0 1 22 0 0\nintr 1\n"
        self.assertEqual(procstate.cpu_ticks(stat), (33, 44))
        for text in ("", "intr 1\n", "cpu  10 1 20\n", "cpu  10 1 20 900 x 0 2 44\n"):
            self.assertIsNone(procstate.cpu_ticks(text), text)
        self.assertEqual(procstate.cpu_counts((40, 50), (33, 44)), {"cpu_iowait": 7, "cpu_steal": 6})
        for now, before in (((40, 50), None), (None, (33, 44))):
            self.assertEqual(procstate.cpu_counts(now, before), {"cpu_iowait": -1, "cpu_steal": -1})
        self.assertIsNone(procstate.read_cpu("/nonexistent/stat"))

    def test_a_state_lines_second_read_counts_the_cpus_against_the_first(self):
        reads = iter([(33, 44), (40, 50)])
        with mock.patch.object(procstate, "read_cpu", lambda: next(reads)), \
                mock.patch.object(procstate, "read_procs", lambda: []), \
                mock.patch.object(procstate, "read_tcp", lambda: []), \
                mock.patch.object(procstate.os, "readlink", lambda p: "net:[1]"):
            line1, before = procstate.state_line("nobody", 5432)
            line2, _ = procstate.state_line("nobody", 5432, before=before)
        self.assertEqual(procstate.parse_state_line(line1)["cpu_iowait"], -1)
        self.assertEqual({k: procstate.parse_state_line(line2)[k] for k in ("cpu_iowait", "cpu_steal")},
                         {"cpu_iowait": 7, "cpu_steal": 6})

    def test_every_query_of_the_state_ends_after_probe_s(self):
        sent = []
        with mock.patch.object(B, "run_group", lambda cmd, **k: sent.append(k) or types.SimpleNamespace(
                stdout="1\n", stderr="", returncode=0)):
            for pg in (B.PgAt("/s", "d", ns="mfb1"), B.NeonPg(55433, "d"), object()):
                b = B.bounded(pg)
                self.assertEqual(b.timeout, B.PROBE_S)
                b.rows("SELECT 1")
        self.assertEqual([k["timeout"] for k in sent], [2 * B.PROBE_S + 2] * 3)
        self.assertEqual({(k["env"]["PGCONNECT_TIMEOUT"], k["env"]["PGOPTIONS"]) for k in sent},
                         {(str(B.PROBE_S), f"-c statement_timeout={B.PROBE_S * 1000}")})
        self.assertEqual((B.bounded(object()).sock, B.bounded(B.PgAt("/s", "d", ns="mfb1")).ns), (mf.SOCK, "mfb1"))
        with mock.patch.dict(os.environ, {}, clear=True):
            self.assertEqual(B.psql_env(None, A="1"), {"A": "1"})   # without a timeout, as before
        self.assertIsNone(B.psql_limit(None))

    def listener(self, serve):
        """A local port whose server runs serve(connection) once; the port. A client that
        gives up and closes ends serve quietly."""
        srv = socket.socket()
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)
        self.addCleanup(srv.close)
        got = []

        def one():
            conn, _ = srv.accept()
            with conn, contextlib.suppress(ConnectionError):
                got.append(conn.recv(8))
                serve(conn)
        t = threading.Thread(target=one, daemon=True)
        t.start()
        self.addCleanup(t.join, 5)
        return srv.getsockname()[1], got

    LOGIN = ("app", "pw", "app")

    def probe(self, port, wait_s=2, login=LOGIN):
        return B.probe_db("127.0.0.1", login, port, wait_s)

    def test_a_fresh_connection_to_the_database_is_answered_hangs_closes_or_is_refused(self):
        sent, served = [], threading.Event()
        port, got = self.listener(lambda conn: (conn.sendall(b"N"), sent.extend(pg_session(conn, auth="scram")),
                                                served.set()))
        answered = self.probe(port)
        self.assertTrue(served.wait(5))
        self.assertEqual({k: answered[k] for k in ("probe_read", "probe_connected", "probe_answered", "probe_error",
                                                   "probe_db_answered", "probe_db_error")},
                         {"probe_read": 1, "probe_connected": 1, "probe_answered": 1, "probe_error": 0,
                          "probe_db_answered": 1, "probe_db_error": 0})
        self.assertGreaterEqual(answered["probe_db_ms"], answered["probe_ms"])
        self.assertGreaterEqual(answered["probe_ms"], 0)
        self.assertEqual(struct.unpack("!ii", got[0]), (8, 80877103))   # PostgreSQL's SSL request
        self.assertEqual(sent, [B.startup_message("app", "app"), b"Q", b"X"])   # the query, then the goodbye
        self.assertEqual(struct.unpack("!ii", sent[0][:8]), (len(sent[0]), 196608))
        read = {**B.PROBE_UNREAD, "probe_read": 1}
        done = threading.Event()
        port, _ = self.listener(lambda conn: done.wait(5))
        self.assertEqual(self.probe(port, 0.3), {**read, "probe_connected": 1, "probe_error": 1})
        done.set()
        port, _ = self.listener(lambda conn: None)
        self.assertEqual(self.probe(port)["probe_error"], 3)
        for answer, error in ((b"", 3), (pg_msg(b"X"), 5), (b"R\0\0\0\x02", 5)):
            # after the N: closed, a message no server sends at sign-in, a broken length
            port, _ = self.listener(lambda conn, answer=answer: (conn.sendall(b"N"), pg_read_startup(conn),
                                                                 conn.sendall(answer)))
            got = self.probe(port)
            self.assertEqual((got["probe_answered"], got["probe_db_answered"], got["probe_db_error"]), (1, 0, error))
        port, _ = self.listener(lambda conn: conn.sendall(b"S"))   # encryption offered: no startup can follow
        self.assertEqual(self.probe(port)["probe_db_answered"], -1)
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        free = s.getsockname()[1]
        s.close()
        self.assertEqual(self.probe(free), {**read, "probe_error": 2})

    def test_the_database_answers_only_when_it_completes_the_query(self):
        # a server that answers but cannot serve the application is not one that answers:
        # starting up, a refused login, an error to the query (out of connections, say), a
        # query without its row, a stuck query, a SCRAM signature that does not check
        done = threading.Event()
        self.addCleanup(done.set)

        def stuck(conn):
            pg_read_startup(conn)
            conn.sendall(pg_msg(b"R", struct.pack("!i", 0)) + PG_READY)
            done.wait(5)
        for label, serve, error in (("starting up", lambda c: pg_session(c, refuse="startup"), B.PROBE_DB_REFUSED),
                                    ("a wrong password", lambda c: pg_session(c, auth="md5", password="other"),
                                     B.PROBE_DB_REFUSED),
                                    ("an error to the query", lambda c: pg_session(c, refuse="query"),
                                     B.PROBE_DB_REFUSED),
                                    ("no row", lambda c: pg_session(c, row=False), 5),
                                    ("no answer to the query", stuck, 1),
                                    ("a forged signature", lambda c: pg_session(c, auth="scram", signature_ok=False), 5)):
            with self.subTest(label):
                port, _ = self.listener(lambda conn, serve=serve: (conn.sendall(b"N"), serve(conn)))
                got = self.probe(port, 0.5 if error == 1 else 2)
                self.assertEqual((got["probe_answered"], got["probe_db_answered"], got["probe_db_error"],
                                  got["probe_db_ms"]), (1, 0, error, -1))

    def test_the_probe_signs_in_by_each_way_the_server_asks(self):
        for auth, login in (("trust", ("postgres", "", "app")), ("password", self.LOGIN), ("md5", self.LOGIN),
                            ("scram", self.LOGIN)):
            with self.subTest(auth):
                port, _ = self.listener(lambda conn, auth=auth, login=login: (
                    conn.sendall(b"N"), pg_session(conn, auth=auth, user=login[0], password=login[1])))
                self.assertEqual(self.probe(port, login=login)["probe_db_answered"], 1)

    def test_the_scram_proof_is_rfc_7677s(self):
        # RFC 7677's example exchange, user "user", password "pencil"
        first_bare = "n=user,r=rOprNGfwEbeRWgbNEkqO"
        server_first = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096"
        final = "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0"
        self.assertEqual(B.scram_client_final("pencil", first_bare, server_first, final),
                         ("dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=",
                          "6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="))


# ---------------------------------------------------------------- the words stage B writes

with open(B.__file__) as _f:
    SRC = _f.read()


def neon_setup_labels():
    """The commands setup-neon.sh records for a failed step (its `step "LABEL"` lines)."""
    with open(os.path.join(SLICE, "guest", "setup-neon.sh")) as f:
        return re.findall(r'^\s*step "([^"]+)"', f.read(), re.M)


def net_check_lines():
    """The lines net.sh check prints for its probes and controls, the Docker ones included
    (which run only once Neon's compute image exists): each label with each outcome, the
    container labels expanded over the networks their loop names."""
    with open(os.path.join(SLICE, "guest", "net.sh")) as f:
        whole = f.read()
    # What check prints: its own branch and the Docker probes it calls.
    src = (re.search(r"^docker_probes\(\) \{\n.*?^\}\n", whole, re.M | re.S).group(0)
           + re.search(r"^  check\)\n.*?^    ;;\n", whole, re.M | re.S).group(0))
    net = re.search(r"\blocal net=(\w+)", src).group(1)
    nets = re.search(r'\bfor n in ([^;]+); do', src).group(1).replace('"$net"', net).split()
    out = []
    # published LABEL PORT is a control by that label; its own body's "$1" is not a label.
    for kind, label in re.findall(r'(?:^|[;{]|then|else)\s*(?:PROBE_T=\d+ )?(probe|control|published) "?([A-Za-z0-9$-]+)"?',
                                  src, re.M):
        if label == "$1":
            continue
        for lab in ([label.replace("$n", n) for n in nets] if "$n" in label else [label]):
            if kind == "probe":
                out += [f"probe {lab} as {u}: {r}" for u in ("root", "app") for r in ("blocked", "reached")]
            else:
                out += [f"control {lab}: {r}" for r in ("answered", "no answer")]
    # The lines it echoes itself, their variables left out.
    out += [re.sub(r"\$\{[^}]*\}|\$\w+", "", s) for s in re.findall(r'\becho "([^"]*)"', src)]
    return out


def stage_b_literals():
    """Every string in summary_b, the text of say()'s arguments, the kinds, ids, keyword
    names and text values of the check() and sample() calls, the reasons and commands a
    method that made no copy is reported with, the keys of the facts the rules return,
    and the method and mode names samples carry, and every string of the lines stage B
    adds to versions.txt."""
    tree = ast.parse(SRC)
    out = [n.value for f in ast.walk(tree)
           if isinstance(f, ast.FunctionDef) and f.name in ("summary_b", "summary_diag", "summary_rdiag", "write_versions")
           for n in ast.walk(f) if isinstance(n, ast.Constant) and isinstance(n.value, str)]
    out += [s for c in calls(tree, "say") for a in c.args for s in text_of(a)]
    for c in calls(tree, "check", "sample", "drop_server", "drop_pairs"):
        out += [s for a in c.args for s in text_of(a)]
        out += [k.arg for k in c.keywords if k.arg] + [s for k in c.keywords for s in text_of(k.value)]
    out += list(B.REASONS.values()) + list(B.COMMANDS.values()) + list(B.METHODS) + list(B.MODES_B)
    out += list(B.SERVERS) + [B.IN_VM] + list(B.SERVER_COMMANDS.values())
    out += [B.server_failure(sv, step)[0] for sv, step in B.SERVER_COMMANDS]
    out += [B.FC_SOURCE_COMMAND, *B.NO_KVM, B.NEON_SETUP, B.neon_setup_command(None)]
    out += [s for step in B.NEON_STEPS.values() for s in step]
    out += [B.neon_setup_command(label) for label in neon_setup_labels()]
    out += net_check_lines()
    out += [k for facts in fact_sets() for k in facts]
    out += [k for _, _, keys in splatted_sources(SRC) if isinstance(keys, list) for k in keys]
    out += [B.public_reason(None), B.public_reason("unknown"), B.public_statement(None), B.public_statement("x y")]
    out += list(B.CHECK_IDS_DIAG) + list(B.CHECK_IDS_RDIAG)
    return out


def fact_sets():
    """The facts each rule and record returns, with any arguments. failure_state's is the
    record of a state nothing of which could be read, which holds every key (it is total);
    source_rows' is the one of a database that was read."""
    root = tempfile.mkdtemp(prefix="mf-stage-b-facts.")

    def broken():
        raise RuntimeError("the server's handle is broken")
    try:
        with mock.patch.object(B, "ROOT_NS", os.path.join(root, "gone-root")), \
                mock.patch.object(B, "run", lambda *a, **k: None), mock.patch.object(B, "run_group", lambda *a, **k: None), \
                mock.patch.object(B, "probe_db", lambda *a, **k: None), mock.patch.object(B.time, "sleep", lambda s: None), \
                mock.patch.object(B, "note", lambda *a: None), mock.patch.object(B, "row_counts", lambda pg: {}), \
                mock.patch.object(B, "fingerprint", lambda pg, only=None: {}):
            state = B.StageB.__new__(B.StageB).failure_state(os.path.join(root, "gone-copy"), "fc", B.PgAt("/s", mf.DB),
                                                             broken, types.SimpleNamespace(
                                                                 console=os.path.join(root, "absent.log"), proc=None))
            rows = B.source_rows(None, {}, {})
            uffd = B.uffd_ready(os.path.join(root, "absent"), root)
            pool, fill = B.pool_state(None, [], proc=root), B.fill_pool(0, tries=0, proc=root)
            no_hugetlb = B.db_hugetlb_facts(-1, True, proc=root)[1]
    finally:
        shutil.rmtree(root)
    return (B.copy_route_facts(GOOD_NET, 0)[1], B.restored_route_facts(GOOD_NET, 0)[1], B.own_database({}, {}, [], 0)[1],
            B.isolation({}, {}, {}, {}, {}, {}, [])[1], B.attempt_leaks({}, {}, {}, {}, {}, {}, [])[1], B.leftovers([], [], 0, [], 0, 0, 0),
            B.fork_facts(set(), set(), set(), [], []), B.reflinked("btrfs", 0, 0)[1], B.own_drives([], "/", [])[1],
            B.io_uring_off(None)[1], B.app_user(None)[1], B.maintenance_facts([])[1], B.buffers_facts(0, 0)[1],
            B.source_key(types.SimpleNamespace(neon=True)), state, rows, B.bounds_record(), B.step_record({}),
            B.Traced(None).failed(OSError()).facts, B.ready_facts(), B.diag_facts(), uffd, B.rdiag_source_facts(),
            B.rdiag_copy_facts(), B.copy_pool_facts(0, 0, None, None, pool)[1], pool, fill, no_hugetlb,
            B.app_log_counts(""), B.copy_timing(None, None, {}, B.db_log_times(None, None), None, None),
            B.db_log_times(None, None))


# A facts source given to check() or sample() that is no call of fact_sets(), and the
# calls of fact_sets() that give its keys: a method's (cleanup_state returns leftovers',
# copy_state and source_state failure_state's), the loop variable over the source's
# rules, and a session failure's facts (Traced.failed makes them).
FACT_SOURCES = {"cleanup_state": ("leftovers",), "rule": ("app_user", "io_uring_off"), "pool_now": ("pool_state",),
                "copy_state": ("failure_state",), "source_state": ("failure_state",), "attribute facts": ("failed",)}


def call_name(v):
    g = v.func
    return g.attr if isinstance(g, ast.Attribute) else getattr(g, "id", None)


def splatted_sources(src):
    """(function, splat, source) for each ** given to a check() or sample() call in src.
    The splat is the name, or the expression's text. The source of a name is the name of
    the call whose result the function assigns to it, or the list of keys of a dict
    literal. A splatted call's source is the call's name, a dict literal's its keys, an
    attribute's "attribute NAME", and each branch of a conditional is its own row. The
    function's own **keywords give the keyword names its callers pass. A parameter is
    followed to what each caller passes for it, in the caller's own terms. None means
    nothing in the function or its callers makes it."""
    tree = ast.parse(src)
    funcs = [f for f in ast.walk(tree) if isinstance(f, ast.FunctionDef)]
    made, params = {}, {}
    for f in funcs:
        m = made.setdefault(f.name, {})
        for a in ast.walk(f):
            if isinstance(a, ast.Assign):
                v = a.value.value if isinstance(a.value, ast.Subscript) else a.value
                for t in a.targets:
                    for n in [t] if isinstance(t, ast.Name) else getattr(t, "elts", []):
                        if not isinstance(n, ast.Name):
                            continue
                        if isinstance(v, ast.Call):
                            m[n.id] = call_name(v)
                        elif isinstance(v, ast.Dict):
                            m[n.id] = [k.value for k in v.keys if isinstance(k, ast.Constant)]
        params[f.name] = [x.arg for x in f.args.args + f.args.kwonlyargs]
        if f.args.kwarg:
            m[f.args.kwarg.arg] = [k.arg for c in calls(tree, f.name) for k in c.keywords
                                   if k.arg and k.arg not in params[f.name]]

    def passed(fname, name):
        """(caller, expression) for each argument a call of fname passes for parameter name."""
        out, names = [], params.get(fname, [])
        for g in funcs:
            for c in calls(g, fname):
                shift = 1 if names[:1] == ["self"] and isinstance(c.func, ast.Attribute) else 0
                for k in c.keywords:
                    if k.arg == name:
                        out.append((g.name, k.value))
                i = names.index(name) - shift if name in names else -1
                if 0 <= i < len(c.args):
                    out.append((g.name, c.args[i]))
        return out

    def sources(fname, v, seen):
        if isinstance(v, ast.Subscript):
            v = v.value
        if isinstance(v, ast.IfExp):
            return sources(fname, v.body, seen) + sources(fname, v.orelse, seen)
        if isinstance(v, ast.Call):
            return [call_name(v)]
        if isinstance(v, ast.Dict):
            return [[k.value for k in v.keys if isinstance(k, ast.Constant)]]
        if isinstance(v, ast.Attribute):
            return [f"attribute {v.attr}"]
        if not isinstance(v, ast.Name):
            return [None]
        if v.id in made.get(fname, {}):
            return [made[fname][v.id]]
        if v.id not in params.get(fname, []) or (fname, v.id) in seen:
            return [None] if v.id not in params.get(fname, []) else []
        got = [s for caller, e in passed(fname, v.id) for s in sources(caller, e, seen | {(fname, v.id)})]
        return got or [None]

    out = []
    for f in funcs:
        for c in calls(f, "check", "sample"):
            for k in c.keywords:
                if k.arg is None:
                    label = k.value.id if isinstance(k.value, ast.Name) else ast.unparse(k.value)
                    out += [(f.name, label, s) for s in sources(f.name, k.value, frozenset())]
    return out


def uncovered_splats(src):
    """The facts given to check() or sample() in src whose keys no vocabulary test reads:
    from a call that is not one fact_sets() makes (directly or by FACT_SOURCES), or from
    nothing the function or its callers make."""
    covered = {c.func.attr for c in ast.walk(ast.parse(inspect.getsource(fact_sets)))
               if isinstance(c, ast.Call) and isinstance(c.func, ast.Attribute)}
    return [(f, n, s) for f, n, s in splatted_sources(src)
            if not isinstance(s, list) and not set(FACT_SOURCES.get(s, (s,))) <= covered]


def summary_samples():
    copy = {"page_ms": 900.0, "db_ms": 40.0, "files_ms": 3.2, "server_ms": 800.0, "session_kept": 1, "pss_mib": 120.5,
            "memavailable_drop_mib": 150.0, "memavailable_mib": 4000, "exclusive_bytes": 4e6, "fs_used_bytes": 5e6,
            "connections": 2, "handler_pss_mib": 0.0}
    fork = {"capture_ms": 300.0, "restore_ms": 200.0, "image_bytes": 9e7,
            **B.fork_facts({1, 2}, {1}, {2, 3}, [10, 11], [11])}
    extra = {"cold": {}, "criu": fork,
             "fc": {**fork, "paused_ms": 350.0, "fc_hugetlb_kib": 364544, "handler_pss_mib": 357.5},
             "fc_both": {**fork, "paused_ms": 400.0, "fc_hugetlb_kib": 557056, "handler_pss_mib": 545.5}}

    def copy_of(sv, m, k):
        row = {"kind": "copy", "server": sv, "method": m, "rep": 1, "copy": k, **copy, **extra[sv]}
        if m == B.IN_VM:
            del row["db_ms"]
        if m == B.NEON:
            row.update(neon_branch_bytes=3e6, container_writable_bytes=1e5)
        if (sv, m, k) == ("cold", "dump", 2):
            # a copy that did not keep the session: it has no page's time
            row["session_kept"] = 0
            del row["page_ms"], row["server_ms"]
        return row
    sizes = {"process": {"shared_buffers_mib": 128}, "fc": {"vcpus": 2, "mem_mib": 768, "data_mib": 0.0},
             "fc_both": {"vcpus": 4, "mem_mib": 2063, "data_mib": 1166.2}}
    return ([{"kind": "source", "server": sv, "tables": 9, "connections_held": 3, "fingerprint_ms": 2100,
              "memavailable_mib": 5000, **sizes[sv]} for sv in ("process", "fc", "fc_both")]
            + [{"kind": "source", "server": sv, "method": B.NEON, "tables": 9, "connections_held": 2}
               for sv in ("process", "fc")]
            + [{"kind": "boot", "server": sv, "ready_ms": 5000.0} for sv in B.FC_SERVERS]
            + [{"kind": "boot", "server": "fc", "method": B.NEON, "ready_ms": 5100.0},
               {"kind": "neon_golden", "load_ms": 4000.0, "restore_errors": 1},
               {"kind": "ready_failure", "server": "fc_both",
                **B.ready_facts(attempts=40, answered=3, last_status=503, waited_ms=300012)}]
            + [{"kind": "fork_group", "group": k, "server": sv, "pairs": n, "start_s": t, "end_s": t + 90.0}
               for k, sv, n, t in ((1, "fc", 18, 800.0), (2, "fc_both", 1, 900.0), (1, "none", 2, 0.0))]
            + [{"kind": "unavailable", "server": sv, "method": B.NEON, "rep": 0, "copy": 0, "sqlstate": "none",
                "reason": reason, "command": command}
               for sv, (reason, command) in (("cold", (B.NEON_SETUP, B.neon_setup_command(None))),
                                             ("criu", B.NEON_STEPS["source"]), ("fc", B.NEON_STEPS["up"]))]
            + [copy_of(sv, m, k) for sv, m in B.PAIRS for k in (1, 2)]
            + [{"kind": "unavailable", "server": "fc", "method": m, "rep": 0, "copy": 0, "sqlstate": "none",
                "reason": B.NO_KVM[0], "command": B.NO_KVM[1]} for m in B.METHODS]
            + [{"kind": "unavailable", "server": sv, "method": m, "rep": 1, "copy": 1, "sqlstate": "none",
                "reason": B.server_failure(sv, step)[0], "command": B.server_failure(sv, step)[1]}
               for sv, m, step in (("fc", "dump", "snapshot"), ("fc_both", B.IN_VM, "restore"))]
            + [{"kind": "unavailable", "server": "cold", "method": "wal_log", "rep": 1, "copy": 1, "sqlstate": "55006",
                "reason": B.public_reason("55006"), "command": B.public_command("wal_log", "55006", None)},
               {"kind": "unavailable", "server": "cold", "method": "file_clone", "rep": 1, "copy": 1, "sqlstate": "none",
                "reason": B.public_reason(None), "command": B.public_command("file_clone", None, None)}]
            + [{"kind": "unavailable", "server": "criu", "method": "snap", "rep": 1, "copy": 1, "sqlstate": "none",
                "reason": B.server_failure("criu", step)[0], "command": B.server_failure("criu", step)[1]}
               for step in ("dump", "restore")]
            + [{"kind": "isolation", "server": sv, "method": m, "rep": 1, "isolated": 1, "tables_written": 1,
                "attempts": 1 + int((sv, m) == ("fc", "snap")), "stale_first": int((sv, m) == ("fc", "snap")),
                "attempts_leaking": 0, "sign_in_failed": 0}
               for sv, m in B.PAIRS]
            + [{"kind": "isolation", "server": "fc", "method": "cpreflink", "rep": 2, "isolated": 0, "sign_in_failed": 1}]
            + [{"kind": "write_attempt", "server": "fc", "method": "snap", "rep": 1, "copy": 1, "attempt": n,
                "outcome": outcome, "step": step, "status": status, "since_restore_ms": 2100 + n, "db_resets": resets,
                "db_resets_other": 0, "restored_connections": 2, "restored_db_open": 0, "probe_read": 1, "probe_db_answered": 1,
                **B.attempt_leaks({}, {"a.t": n} if outcome == B.WRITTEN else {}, {}, {}, {}, {}, ["a.t"])[1]}
               for n, outcome, step, status, resets in ((1, B.STALE, "A", 500, 2), (2, B.WRITTEN, "none", -1, 0))]
            + [{"kind": "session_failure", "server": "fc_both", "during": B.DURING["source"], "step": "C", "error": 1,
                "waited_ms": 30000, "answered": 2, "vm_memavailable_mib": 3100},
               {"kind": "session_failure", "server": "fc", "method": "cpreflink", "rep": 2, "copy": 1,
                "during": B.DURING["write"], "step": "A", "error": 3, "waited_ms": 12, "answered": 0,
                "vm_memavailable_mib": -1}]
            + [{"kind": "sign_ins", "count": 27, "most_in_window": 2, "window_s": 60.0, "limit": 3, "budget": 2,
                "budget_window_s": 65.0}]
            + [{"kind": "bounds", "request_s": 30, "query_s": 300, "longest_step_ms": 812, "longest_query_ms": 4210,
                "longest_fingerprint_ms": 3900, "fingerprints": 14}, {"kind": "fingerprint_time", "ms": 3900}]
            + [{"kind": "copy_end", "server": "cold", "method": "dump", "rep": 1, "copy": 1, "dropped_packets": 0},
               {"kind": "copy_end", "server": "criu", "method": "snap", "rep": 1, "copy": 1, "dropped_packets": -1}])


def stage_b_checks():
    recs = check_records()
    keys = {k: 1 for r in recs for k in r if k not in ("check", "ok")}
    tree = ast.parse(SRC)
    keys.update({k.arg: 1 for c in calls(tree, "check") for k in c.keywords if k.arg})
    for facts in fact_sets():
        keys.update(facts)
    keys.update(method="file_clone", server="criu", step="restore")
    return [{"check": cid, "ok": i % 2 == 0, **keys} for i, cid in enumerate(B.CHECK_IDS_B)]


class StuckDatabase(unittest.TestCase):
    """Every psql call of stage B ends within its bound, so that a database that never
    answers fails the check that reads it instead of holding its phase."""

    def test_a_hung_psql_is_unread_within_its_limit(self):
        root = tempfile.mkdtemp(prefix="mf-stage-b-hung.")
        self.addCleanup(shutil.rmtree, root)
        pids = os.path.join(root, "pids")
        # a database that never answers: psql, and a process of its own, wait; runuser
        # keeps psql as its child, as the real one does
        for name, body in (("psql", f'sleep 60 &\necho $! >> {pids}\necho $$ >> {pids}\nwait\n'),
                           ("runuser", 'while [[ $1 != -- ]]; do shift; done\nshift\n"$@"\n')):
            with open(os.path.join(root, name), "w") as f:
                f.write("#!/bin/bash\n[[ $1 == warm ]] && exit 0\n" + body)
            os.chmod(os.path.join(root, name), 0o755)
            # the host's first run of a new program can take longer than the bound below
            subprocess.run([os.path.join(root, name), "warm"], check=True, timeout=60)

        def running(pid):
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return False
            return True
        with mock.patch.object(mf, "PGBIN", root), mock.patch.object(B, "note", lambda msg: None), \
                mock.patch.object(B, "psql_limit", lambda timeout: 0.5), \
                mock.patch.dict(os.environ, {"PATH": f"{root}:/usr/bin:/bin"}):
            for pg in (B.PgAt("/run/x", mf.DB), B.NeonPg(55433, mf.DB)):
                with self.subTest(type(pg).__name__):
                    with open(pids, "w"):
                        pass
                    t0 = time.monotonic()
                    with self.assertRaises(B.DbUnread):
                        mf.fingerprint(pg)
                    self.assertLess(time.monotonic() - t0, 5)
                    with open(pids) as f:
                        left = [int(x) for x in f.read().split()]
                    self.assertEqual(len(left), 2)
                    end = time.monotonic() + 3
                    while any(running(p) for p in left) and time.monotonic() < end:
                        time.sleep(0.05)
                    self.assertEqual([p for p in left if running(p)], [])   # psql and its process are killed too

    def test_each_place_a_query_goes_unread_has_a_number_of_its_own(self):
        # a record's unread_where tells which reads were lost; two places with one number
        # could not be told apart
        self.assertEqual(sorted(B.UNREAD_WHERE.values()), [1, 2, 3, 4])

    def test_a_forwarder_that_never_says_ready_is_stopped_within_its_bound(self):
        root = tempfile.mkdtemp(prefix="mf-stage-b-fwd.")
        self.addCleanup(shutil.rmtree, root)
        with open(os.path.join(root, "nsfwd.py"), "w") as f:
            f.write("import os, time\n"
                    "print(os.getpid(), file=open(os.path.join(os.path.dirname(__file__), 'pid'), 'w'))\n"
                    "time.sleep(60)\n")
        st = B.StageB.__new__(B.StageB)
        st.private = root
        with mock.patch.object(B, "HERE", root), mock.patch.object(B, "FORWARDER_S", 1.5):
            t0 = time.monotonic()
            with self.assertRaises(RuntimeError):
                st.start_forwarder("mfb1", "5432", "5432")
            self.assertLess(time.monotonic() - t0, 5)
        with open(os.path.join(root, "pid")) as f:
            pid = int(f.read())
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)   # stopped and waited for

    def test_stage_bs_seed_goes_through_its_bounded_handle(self):
        st = B.StageB.__new__(B.StageB)
        st.prof = types.SimpleNamespace(p={})
        asked = []
        with mock.patch.object(mf.StageA, "seed_sql", lambda self: "SEED"), \
                mock.patch.object(B, "fingerprint", lambda pg: asked.append(("fp", pg.timeout)) or {"t": (1, 1, 1)}), \
                mock.patch.object(B.PgAt, "rows", lambda pg, sql, db=None: asked.append((sql, pg.timeout)) or []):
            self.assertTrue(st.seed())
        self.assertEqual(asked, [("fp", B.QUERY_S), ("SEED", B.QUERY_S)])
        self.assertEqual(st.pre_seed_fp, {"t": (1, 1, 1)})

        def unread(pg, sql, db=None):
            raise B.DbUnread("psql did not end in time")
        with mock.patch.object(mf.StageA, "seed_sql", lambda self: "SEED"), \
                mock.patch.object(B, "fingerprint", lambda pg: {}), mock.patch.object(B.PgAt, "rows", unread):
            self.assertFalse(st.seed())

    def test_a_count_of_copies_databases_that_does_not_answer_is_unread_and_not_clean(self):
        root = tempfile.mkdtemp(prefix="mf-stage-b-left.")
        self.addCleanup(shutil.rmtree, root)
        st = B.StageB.__new__(B.StageB)
        st.prof = types.SimpleNamespace(app_root=root, pg_root=root)
        st.sources, st.server, st.neon = {}, None, None

        def hung(pg, sql, db=None):
            raise B.DbUnread("psql did not end in time")
        with mock.patch.object(B.PgAt, "rows", hung), mock.patch.object(B, "netns_list", lambda: []), \
                mock.patch.object(B, "processes", lambda: []), mock.patch.object(B, "ROOT_NS", root), \
                mock.patch.object(B, "app_uid", lambda: 1001), \
                mock.patch.object(B, "CRIU_IMG", os.path.join(root, "none")):
            state = st.cleanup_state()
        self.assertEqual(state["databases"], -1)
        self.assertFalse(B.cleaned(state))
        self.assertTrue(B.cleaned({**state, "databases": 0}))

    def test_every_database_handle_of_stage_b_is_bounded(self):
        st = B.StageB.__new__(B.StageB)
        handles = [st.src_db, B.NeonPg(55433, mf.DB), B.PgAt("/s", mf.DB)]
        for server, method in (("cold", "dump"), ("cold", "snap"), ("fc", "cpreflink"), ("cold", B.NEON)):
            c = B.Copy(server, method, 1, 1)
            c.fork = types.SimpleNamespace(target=types.SimpleNamespace(server=types.SimpleNamespace(port=55501)))
            handles.append(B.copy_pg(c))
        self.assertEqual([h.timeout for h in handles], [B.QUERY_S] * len(handles))
        self.assertEqual((st.src_db.sock, st.src_db.db), (mf.SOCK, mf.DB))   # where mf.Pg's psql goes
        tree = ast.parse(SRC)
        with open(mf.__file__) as f:
            a_queries = stage_a_queries(ast.parse(f.read()))
        overrides = set(methods_of(tree, "StageB"))
        self.assertEqual(unbounded_queries(tree, a_queries, overrides), [])
        self.assertGreaterEqual(sum(1 for _ in calls(tree, "PgAt", "NeonPg")), 5)
        # stage A's queries are found, through the methods that call them too
        self.assertLessEqual({"seed", "phase_golden", "phase_dump", "write_names"}, a_queries)
        self.assertNotIn("seed_sql", a_queries)

    def test_the_bounded_handle_guard_catches_each_unbounded_form(self):
        a_queries, overrides = {"seed", "phase_golden"}, {"seed"}
        bad = ["fingerprint(self.pg)", "PgAt(s, d, timeout=None)", "PgAt(s, d, timeout=0)", "NeonPg(p, d, False)",
               "PgAt(s, d, n, None)", "P(s, d, timeout=None)", "Q(s, d, timeout=0)", "mf.Pg(x)", "Pg()", "R()",
               "super().seed()", "self.phase_golden()"]
        good = ["self.pg.start()", "self.pg = 1", "PgAt(s, d, timeout=QUERY_S)", "NeonPg(p, d)", "PgAt(s, d, n)",
                "self.seed()", "self.seed_sql()", "other.phase_golden()"]
        head = "P = PgAt\nR = mf.Pg\nfrom stage_b import NeonPg as Q\n"
        for line in bad + good:
            with self.subTest(line):
                got = unbounded_queries(ast.parse(head + f"def f(self):\n    {line}\n"), a_queries, overrides)
                self.assertEqual(got, [5] if line in bad else [])


def diag_state_line(steal):
    return " ".join([procstate.PREFIX] + [f"{k}={steal if k == 'cpu_steal' else 0}" for k in procstate.STATE_KEYS])


# A microVM's console as the boot diagnostic reads it: the guest kernel's stamped lines,
# procstate's lines (unstamped), and Firecracker's own log lines.
DIAG_CONSOLE = "\n".join([
    "2026-11-27T10:00:00.000000000 [anonymous-instance:main] Running Firecracker v1.18.0",
    "[    0.000000] Booting Linux on physical CPU 0x0000000000 [0x000f0510]",
    "[    0.000000] Memory: 3012345K/3182592K available (12345K kernel code, 2345K rwdata)",
    "[    0.412345] smp: Brought up 1 node, 2 CPUs",
    "[    1.900000] clocksource: Switched to clocksource arch_sys_counter",
    "[    6.250000] Run /sbin/mf-fc-boot as init process",
    "[    6.400000] EXT4-fs (vda): mounted filesystem with ordered data mode. Quota mode: none.",
    "[    7.000000] EXT4-fs (vdb): mounted filesystem without journal. Quota mode: none.",
    diag_state_line(40),
    "[   12.500000] EXT4-fs (vdc): mounted filesystem with ordered data mode. Quota mode: none.",
    diag_state_line(-1),
    "[   13.250000] EXT4-fs (vdd): mounted filesystem with ordered data mode. Quota mode: none.",
    "[   14.000000] smp: Brought up 1 node, 2 CPUs",
    diag_state_line(90),
    diag_state_line(60)]) + "\n"

DIAG_FIELDS = ("boot", "arm", "rep", "server", "mem_mib", "huge_pages", "vcpus", "booted", "boot_error", "ready",
               "ready_ms", "attempts", "waited_ms", "vm_running", "smp_ms", "clocksource_ms", "init_ms", "last_mount_ms",
               "guest_mounts", "guest_mem_available_kib", "guest_mem_total_kib", "guest_steal_median",
               "guest_steal_lines", "vm_steal_median", "vm_steal_reads", "vm_memavailable_start_mib",
               "vm_memavailable_low_mib", "fc_ticks", "fc_majflt", "huge_needed", "huge_reserved", "huge_size_kib")


class BootDiagnosticRecords(unittest.TestCase):
    """The boot diagnostic's plan and what it reads (README.md, Stage B's boot diagnostic)."""

    def test_each_arm_boots_twice_in_an_order_the_seed_shuffles(self):
        every = sorted((a, r) for a in range(len(B.DIAG_ARMS)) for r in (1, 2))
        orders = set()
        for seed in range(20):
            plan = B.diag_plan(B.random.Random(seed))
            self.assertEqual(sorted(plan), every)
            orders.add(tuple(plan))
        self.assertGreater(len(orders), 10)
        self.assertGreater(len({o[0][0] for o in orders}), 1)   # no arm always boots first
        self.assertIsInstance(B.BootDiag.__new__(B.BootDiag), B.StageB)

    def test_the_arms_are_the_ones_asked_for_each_a_size_huge_pages_allow(self):
        self.assertEqual(B.DIAG_ARMS, (("fc_both", 1024, 0), ("fc_both", 2048, 0), ("fc_both", 3108, 0),
                                       ("fc", 3108, 0), ("fc_both", 3108, 1)))
        self.assertEqual((B.DIAG_REPEATS, B.DIAG_READY_S), (2, 180))
        for _, mib, _ in B.DIAG_ARMS:
            self.assertEqual(mib * 1024 % B.HUGE_PAGE_KIB, 0)   # Firecracker refuses others on huge pages

    def test_only_the_huge_arm_asks_firecracker_for_huge_pages(self):
        plain = B.fc_config("fc_both", 2, 3108)["machine-config"]
        self.assertEqual(plain, {"vcpu_count": 2, "mem_size_mib": 3108})
        self.assertEqual(B.fc_config("fc_both", 2, 3108, huge_pages=1)["machine-config"],
                         {**plain, "huge_pages": "2M"})

    def test_the_milestones_are_the_first_or_last_stamped_line_of_each(self):
        got = B.boot_milestones(DIAG_CONSOLE)
        self.assertEqual(got, {"smp_ms": 412, "clocksource_ms": 1900, "init_ms": 6250, "last_mount_ms": 13250,
                               "guest_mounts": 3, "guest_mem_available_kib": 3012345, "guest_mem_total_kib": 3182592})
        self.assertEqual(set(B.boot_milestones("").values()), {-1, 0})
        self.assertEqual(B.boot_milestones("")["guest_mounts"], 0)
        # An unstamped line saying the same is not the kernel's.
        self.assertEqual(B.boot_milestones("smp: Brought up 1 node, 2 CPUs\n")["smp_ms"], -1)

    def test_the_guest_steal_is_the_median_of_the_lines_that_read_it(self):
        self.assertEqual(B.guest_steal(DIAG_CONSOLE), {"guest_steal_median": 60, "guest_steal_lines": 3})
        self.assertEqual(B.guest_steal(""), {"guest_steal_median": -1, "guest_steal_lines": 0})

    def fake_proc(self, steal, avail_kib, pool=0):
        root = tempfile.mkdtemp(prefix="mf-diag-proc.")
        self.addCleanup(shutil.rmtree, root)
        os.makedirs(os.path.join(root, "sys", "vm"))
        self.write_proc(root, steal, avail_kib, pool)
        return root

    @staticmethod
    def write_proc(root, steal, avail_kib, pool=0):
        with open(os.path.join(root, "stat"), "w") as f:
            f.write(f"cpu  10 0 5 100 7 0 0 {steal} 0 0\ncpu0 1 0 1 1 1 0 0 1 0 0\n")
        with open(os.path.join(root, "meminfo"), "w") as f:
            f.write(f"MemTotal: 12000000 kB\nMemAvailable: {avail_kib} kB\nHugePages_Total: {pool}\n"
                    "Hugepagesize: 2048 kB\n")

    def test_the_vm_sampler_reads_the_steal_between_reads_and_the_available_memory(self):
        root = self.fake_proc(100, 9 * 2**20)
        s = B.VmSampler(proc=root)
        s.before = B.procstate.read_cpu(os.path.join(root, "stat"))
        self.write_proc(root, 130, 8 * 2**20)
        s.read()
        self.write_proc(root, 135, 7 * 2**20)
        s.read()
        self.assertEqual((s.steal, s.mem), ([30, 5], [8192, 7168]))
        s.stop()   # never started: nothing to wait for

    def test_the_huge_pool_is_compacted_for_before_it_is_set_and_read_back(self):
        root = self.fake_proc(0, 0, pool=1554)
        self.assertEqual(B.huge_pool(1554, proc=root), 1554)
        with open(os.path.join(root, "sys", "vm", "nr_hugepages")) as f:
            self.assertEqual(f.read(), "1554")
        with open(os.path.join(root, "sys", "vm", "compact_memory")) as f:
            self.assertEqual(f.read(), "1")
        os.unlink(os.path.join(root, "sys", "vm", "compact_memory"))
        B.huge_pool(0, proc=root)
        self.assertFalse(os.path.exists(os.path.join(root, "sys", "vm", "compact_memory")))   # a release
        self.assertEqual(B.meminfo_value("Hugepagesize", os.path.join(root, "meminfo")), 2048)
        self.assertEqual(B.meminfo_value("Absent", os.path.join(root, "meminfo")), -1)


class BootDiagnosticRun(unittest.TestCase):
    """BootDiag's boots, with this VM, the namespaces and Firecracker stood in for: one
    microVM at a time, each waited for at most DIAG_READY_S, each record whole."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-diag-run.")
        self.addCleanup(shutil.rmtree, self.root)
        self.events, self.configs, self.deadlines, self.pool_calls = [], [], [], []
        self.running = 0          # Firecracker processes this VM has
        self.outcomes = []        # per boot that starts: "ready" or "late"
        self.refuse = 0           # how many of the next boots Firecracker refuses
        self.pool_gives = None    # what huge_pool gives for a reservation (None: what is asked)
        self.page_kib = 2048
        bd = self.bd = B.BootDiag.__new__(B.BootDiag)
        bd.prof = types.SimpleNamespace(app_root=os.path.join(self.root, "app"))
        os.makedirs(bd.prof.app_root)
        bd.private = os.path.join(self.root, "private")
        os.makedirs(bd.private)
        bd.sources, bd.samples, bd.checks, bd.mode = {}, [], [], "quick"
        bd.rng = B.random.Random(7)
        bd.open_source_ns = lambda src: self.events.append(("ns", src.ns))
        bd.build_source_drives = lambda server, d: self.events.append(("built", server)) or 0
        bd.source_vm = self.source_vm
        bd.wait_ready_at = self.wait_ready_at
        bd.stop_source = self.stop_source
        exists = os.path.exists
        for target, name, value in (
                (B, "processes", lambda: [(4242, "firecracker", 0)] * self.running),
                (B, "run", lambda cmd, **k: self.events.append(("run", cmd[0]))),
                (B, "in_netns", lambda ns: contextlib.nullcontext()),
                (B, "meminfo_available", lambda path="/proc/meminfo": 9000 * 2**20),
                (B, "meminfo_value", lambda key, path="/proc/meminfo": self.page_kib),
                (B, "huge_pool", self.huge_pool),
                (B, "VmSampler", FakeSampler),
                (B, "fc_read", lambda pid: (10, 1, ["S", "S", "R"])),
                (B, "note", lambda *a: None),
                (B, "say", lambda *a: None),
                (B.mf, "say", lambda *a: None),
                (B, "FC_RUN", os.path.join(self.root, "run")),
                (B.os.path, "exists", lambda p: p == "/dev/kvm" or exists(p))):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)

    def source_vm(self, src, config, console):
        if self.refuse:
            self.refuse -= 1
            raise RuntimeError("Firecracker refused its configuration")
        self.configs.append(config)
        with open(console, "w") as f:
            f.write(DIAG_CONSOLE)
        src.vm = FakeVM(self)

    def wait_ready_at(self, vm, deadline):
        self.deadlines.append((time.monotonic(), deadline))
        if self.outcomes.pop(0) == "late":
            raise B.NotReady("not ready", B.ready_facts(attempts=9, answered=0, waited_ms=180000))
        return deadline - B.DIAG_READY_S + 4.2

    def stop_source(self, src):
        """As StageB.stop_source: the microVM stopped and the source's folder removed."""
        self.events.append(("stop", src.server))
        if src.vm is not None and src.vm.pid:
            self.running -= 1
        shutil.rmtree(src.dir, ignore_errors=True)

    def huge_pool(self, pages, proc="/proc"):
        self.pool_calls.append(pages)
        return pages if self.pool_gives is None or not pages else self.pool_gives

    def boots(self):
        return [s for s in self.bd.samples if s["kind"] == "diag_boot"]

    def test_the_plan_runs_one_microvm_at_a_time_each_stopped_before_the_next(self):
        self.outcomes = ["ready"] * 10
        self.bd.phase_bootdiag()
        plan = B.diag_plan(B.random.Random(7))
        boots = self.boots()
        self.assertEqual([(s["arm"] - 1, s["rep"]) for s in boots], plan)
        self.assertEqual([s["server"] for s in boots], [B.DIAG_ARMS[a][0] for a, _ in plan])
        self.assertEqual([c["machine-config"]["mem_size_mib"] for c in self.configs],
                         [B.DIAG_ARMS[a][1] for a, _ in plan])
        one = [c for c in self.bd.checks if c["check"] == "diag_one_microvm"]
        self.assertEqual([(c["ok"], c["alive"]) for c in one], [(True, 0)] * 10)
        starts_stops = [e[0] for e in self.events if e[0] in ("start", "stop")]
        self.assertEqual(starts_stops, ["start", "stop"] * 10)
        self.assertEqual([e for e in self.events if e[0] == "built"], [("built", "fc"), ("built", "fc_both")])
        # The masters removed (each boot's folder goes with its stop_source, as the real one's does).
        self.assertEqual(os.listdir(self.bd.prof.app_root), [])
        self.assertEqual(self.bd.sources, {})
        self.assertEqual(self.running, 0)
        plan_rec = [s for s in self.bd.samples if s["kind"] == "diag_plan"]
        self.assertEqual(plan_rec[0]["order"], " ".join(str(a + 1) for a, _ in plan))

    def test_a_boot_while_a_microvm_runs_stops_the_diagnostic(self):
        self.running = 1
        with self.assertRaises(B.Abort):
            self.bd.diag_boot(1, 0, 1, {"fc_both": self.root})
        self.assertEqual(self.bd.checks[-1], {"check": "diag_one_microvm", "ok": False, "boot": 1, "alive": 1})
        self.assertNotIn("start", [e[0] for e in self.events])

    def test_each_boot_waits_at_most_the_cap_and_a_late_one_is_recorded_not_ready(self):
        self.outcomes = ["late"]
        before = time.monotonic()
        self.bd.diag_boot(1, 2, 1, {"fc_both": self.root})
        called, deadline = self.deadlines[0]
        self.assertGreaterEqual(deadline, before + B.DIAG_READY_S)
        self.assertLessEqual(deadline, called + B.DIAG_READY_S)
        rec = self.boots()[0]
        self.assertEqual((rec["booted"], rec["ready"], rec["ready_ms"], rec["waited_ms"], rec["attempts"]),
                         (1, 0, -1, 180000, 9))
        self.assertEqual(self.events[-1], ("stop", "fc_both"))

    def test_every_record_holds_every_field_whatever_became_of_the_boot(self):
        self.outcomes = ["ready", "late"]
        self.bd.diag_boot(1, 0, 1, {"fc_both": self.root})
        self.bd.diag_boot(2, 3, 1, {"fc": self.root})
        self.refuse = 1
        self.bd.diag_boot(3, 1, 1, {"fc_both": self.root})
        self.pool_gives = 900
        self.bd.diag_boot(4, 4, 1, {"fc_both": self.root})
        recs = self.boots()
        self.assertEqual(len(recs), 4)
        for rec in recs:
            self.assertEqual(set(rec), set(recs[0]))
            self.assertLessEqual(set(DIAG_FIELDS) | {"kind"}, set(rec))
            self.assertTrue(all(isinstance(v, (int, float)) or k in ("kind", "server") for k, v in rec.items()), rec)
        ready, late, failed, short = recs
        self.assertEqual({k: ready[k] for k in ("booted", "ready", "ready_ms", "smp_ms", "clocksource_ms", "init_ms",
                                                "last_mount_ms", "guest_steal_median", "vm_steal_median",
                                                "vm_memavailable_start_mib", "vm_memavailable_low_mib", "vcpus")},
                         {"booted": 1, "ready": 1, "ready_ms": 4200.0, "smp_ms": 412, "clocksource_ms": 1900,
                          "init_ms": 6250, "last_mount_ms": 13250, "guest_steal_median": 60, "vm_steal_median": 3,
                          "vm_memavailable_start_mib": 9000, "vm_memavailable_low_mib": 8800,
                          "vcpus": B.fc_machine("fc_both")[0]})
        self.assertEqual((late["server"], late["ready"]), ("fc", 0))
        self.assertEqual((failed["booted"], failed["boot_error"], failed["ready"], failed["smp_ms"]),
                         (0, B.BOOT_ERRORS["start_failed"], 0, -1))
        self.assertEqual((short["booted"], short["boot_error"], short["huge_needed"], short["huge_reserved"]),
                         (0, B.BOOT_ERRORS["huge_pages_short"], 1554, 900))
        self.assertEqual([e for e in self.events if e[0] == "stop"], [("stop", "fc_both"), ("stop", "fc"),
                                                                       ("stop", "fc_both")])

    def test_the_huge_arm_reserves_its_pages_and_releases_them_after(self):
        self.outcomes = ["ready", "ready"]
        self.bd.diag_boot(1, 4, 1, {"fc_both": self.root})
        self.assertEqual(self.pool_calls, [1554, 0])
        self.assertEqual(self.configs[-1]["machine-config"]["huge_pages"], "2M")
        self.assertEqual(self.boots()[-1]["huge_reserved"], 1554)
        self.bd.diag_boot(2, 2, 1, {"fc_both": self.root})
        self.assertEqual(self.pool_calls, [1554, 0])   # no other arm touches the pool
        self.assertNotIn("huge_pages", self.configs[-1]["machine-config"])

    def test_a_huge_arm_without_its_pages_does_not_boot(self):
        for label, gives, page_kib, calls_made in (("a short pool", 900, 2048, [1554, 0]),
                                                   ("another page size", None, 1024, [0])):
            with self.subTest(label):
                self.pool_calls, self.pool_gives, self.page_kib = [], gives, page_kib
                self.bd.diag_boot(1, 4, 1, {"fc_both": self.root})
                rec = self.boots()[-1]
                self.assertEqual((rec["booted"], rec["boot_error"], rec["huge_size_kib"]),
                                 (0, B.BOOT_ERRORS["huge_pages_short"], page_kib))
                self.assertEqual(self.pool_calls, calls_made)
                self.assertNotIn("start", [e[0] for e in self.events])

    def test_stage_b_refuses_the_diagnostic_but_for_a_plain_quick_run(self):
        for label, mode, env in (("a full run", "full", {"MF_BOOT_DIAG": "1"}),
                                 ("with servers", "quick", {"MF_BOOT_DIAG": "1", "MF_SERVERS": "fc"}),
                                 ("with a fault", "quick", {"MF_BOOT_DIAG": "1", "MF_FAULT": "copy_left"}),
                                 ("another value", "quick", {"MF_BOOT_DIAG": "yes"})):
            with self.subTest(label), mock.patch.dict(os.environ, env), \
                    mock.patch.object(B.mf, "no_cores", lambda: None), \
                    mock.patch.object(B.mf, "Profile", lambda d: self.fail("the run started")), \
                    contextlib.redirect_stderr(io.StringIO()) as err:
                self.assertEqual(B.main(["stage_b.py", "stage-b", "/data/profile/x", mode, "r1"]), 2)
                self.assertIn("MF_BOOT_DIAG=1 is for a quick run", err.getvalue())

    def test_the_scrub_removes_the_diagnostics_drive_folders(self):
        removed = []
        tree = {"/data/app": ["x"], "/data/app/x": ["golden", "fcdiag1", "fcdiag2", "fcsrc1", "fcdiagx"],
                "/data/pg": []}
        result = types.SimpleNamespace(returncode=0, stdout="", stderr="")
        with mock.patch.object(B, "run", lambda cmd, **k: result), \
                mock.patch.object(B, "remove_tree", removed.append), \
                mock.patch.object(B.shutil, "rmtree", lambda *a, **k: None), \
                mock.patch.object(B.os.path, "isdir", lambda p: p in tree), \
                mock.patch.object(B.os, "listdir", lambda p: tree[p]), \
                mock.patch.object(B.mf, "scrub", lambda keep=None: 0), \
                mock.patch.object(B.mf.Server, "pids", staticmethod(lambda: [])), \
                mock.patch.object(B, "netns_list", lambda: []), \
                mock.patch.object(B, "processes", lambda: []), \
                mock.patch.object(B.appdata, "running", lambda: collections.Counter(containers=0)):
            self.assertEqual(B.scrub(), 0)
        self.assertEqual(removed, ["/data/app/x/fcdiag1", "/data/app/x/fcdiag2", "/data/app/x/fcsrc1"])


class FakeVM:
    """A started microVM as BootDiagnosticRun counts it: one Firecracker process."""

    def __init__(self, test):
        self.test, self.pid = test, None

    def start(self, *args):
        self.test.events.append(("start", args))
        self.test.running += 1
        self.pid = 4242

    def alive(self):
        return self.pid is not None


class FakeSampler:
    def __init__(self):
        self.steal, self.mem = [3, 5], [8800, 8900]

    def start(self):
        return self

    def stop(self):
        pass


class RestoreDiagnosticRecords(unittest.TestCase):
    """The restore diagnostic's plan, its Firecracker calls and what it reads (README.md,
    Stage B's restore diagnostic)."""

    def test_each_arm_restores_six_copies_in_one_order_the_seed_shuffles(self):
        every = sorted((a, r, k) for a in range(3) for r in (1, 2, 3) for k in (1, 2))
        orders = set()
        for seed in range(20):
            plan = B.rdiag_plan(B.random.Random(seed))
            self.assertEqual(sorted(plan), every)
            orders.add(tuple(plan))
        self.assertGreater(len(orders), 10)
        self.assertGreater(len({o[0][0] for o in orders}), 1)   # no arm always restores first
        self.assertIsInstance(B.RestoreDiag.__new__(B.RestoreDiag), B.StageB)

    def test_the_arms_and_sources_are_the_ones_asked_for(self):
        self.assertEqual(B.RDIAG_ARMS, (("a", 0, "File", None), ("b", 1, "File", "None"), ("c", 1, "Uffd", None)))
        self.assertEqual(B.RDIAG_SOURCES, ((1, 0), (2, 1)))
        self.assertEqual((B.RDIAG_MEM_MIB, B.RDIAG_REPEATS, B.RDIAG_COPIES), (768, 3, 2))

    def test_the_pool_holds_the_huge_source_and_one_copy_in_whole_2_mib_pages(self):
        self.assertEqual([B.mib_2m(m) for m in (1, 2, 767, 768, 769)], [2, 2, 768, 768, 770])
        self.assertEqual(B.rdiag_pool_pages(768), 768)   # 384 pages each, 1.5 GiB
        self.assertEqual(B.rdiag_pool_pages(769), 770)

    def test_each_arm_loads_its_copy_with_its_backend_and_override(self):
        bodies = [B.rdiag_load(a, "/d/copy1", "/run/copy1.uffd") for a in range(3)]
        state = {"snapshot_path": "/d/copy1/vm.state", "resume_vm": True}
        self.assertEqual(bodies, [
            {**state, "mem_backend": {"backend_type": "File", "backend_path": "/d/copy1/vm.mem"}},
            {**state, "mem_backend": {"backend_type": "File", "backend_path": "/d/copy1/vm.mem"}, "huge_pages": "None"},
            {**state, "mem_backend": {"backend_type": "Uffd", "backend_path": "/run/copy1.uffd"}}])

    def test_a_uffd_restore_needs_the_kernels_userfaultfd_and_the_handler_with_its_sha256(self):
        root = tempfile.mkdtemp(prefix="mf-rdiag-uffd.")
        self.addCleanup(shutil.rmtree, root)
        proc, handler = os.path.join(root, "proc"), os.path.join(root, "mf-uffd-handler")
        os.makedirs(os.path.join(proc, "sys", "vm"))
        with open(os.path.join(proc, "sys", "vm", "unprivileged_userfaultfd"), "w") as f:
            f.write("0\n")
        with open(handler, "wb") as f:
            f.write(b"a handler\n")
        good = B.hashlib.sha256(b"a handler\n").hexdigest()

        def ready(sha, mode=0o755, setting=True):
            if sha is None:
                with contextlib.suppress(FileNotFoundError):
                    os.unlink(handler + ".sha256")
            else:
                with open(handler + ".sha256", "w") as f:
                    f.write(f"{sha}  mf-uffd-handler\n")
            os.chmod(handler, mode)
            return B.uffd_ready(handler, proc if setting else root)
        self.assertEqual(ready(good), {"uffd_kernel": 1, "uffd_handler": 1})
        for label, args, want in (("another sha256", ("0" * 64,), 0), ("not executable", (good, 0o644), 0),
                                  ("no sha256 beside it", (None,), 0)):
            with self.subTest(label):
                self.assertEqual(ready(*args), {"uffd_kernel": 1, "uffd_handler": want})
        self.assertEqual(ready(good, setting=False), {"uffd_kernel": 0, "uffd_handler": 1})
        self.assertEqual(B.uffd_ready(os.path.join(root, "absent"), proc)["uffd_handler"], 0)

    def test_a_process_faults_and_memory_are_read_from_stat_status_and_smaps(self):
        root = tempfile.mkdtemp(prefix="mf-rdiag-proc.")
        self.addCleanup(shutil.rmtree, root)
        os.makedirs(os.path.join(root, "77"))
        with open(os.path.join(root, "77", "stat"), "w") as f:
            # A command with a ")" and spaces in it: the fields count from the last ")".
            f.write("77 (fc (x) y) S 1 77 77 0 -1 4194560 555 3 7 0 10 20 0 0\n")
        with open(os.path.join(root, "77", "status"), "w") as f:
            f.write("Name:\tfirecracker\nVmHWM:\t  812345 kB\nVmRSS:\t  700000 kB\nHugetlbPages:\t  786432 kB\n")
        with open(os.path.join(root, "77", "smaps"), "w") as f:
            f.write("Size:  4 kB\nKernelPageSize:        4 kB\nKernelPageSize:     2048 kB\nKernelPageSize: 4 kB\n")
        self.assertEqual(B.proc_memory(77, root), {"minflt": 555, "majflt": 7, "hwm_kib": 812345, "rss_kib": 700000,
                                                   "hugetlb_kib": 786432, "page_kib": 2048})
        self.assertEqual(B.proc_memory(78, root), B.PROC_MEMORY_UNREAD)   # gone
        self.assertEqual(B.proc_memory(None, root), B.PROC_MEMORY_UNREAD)
        with open(os.path.join(root, "77", "smaps"), "w") as f:
            f.write("")
        self.assertEqual(B.proc_memory(77, root)["page_kib"], -1)


class RestoreDiagnosticRun(unittest.TestCase):
    """RestoreDiag's sources and copies, with this VM, the namespaces, the snapshots,
    Firecracker and the handler stood in for: both sources up throughout, one copy at a
    time, the handler for a Uffd copy only, the pool reserved and released, each record
    whole."""

    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="mf-rdiag-run.")
        self.addCleanup(shutil.rmtree, self.root)
        self.events, self.pool_calls, self.loads, self.deadlines = [], [], [], []
        self.running = 0          # Firecracker processes: the sources' and a copy's
        self.copy_vms = 0         # of them, the copies'
        self.handlers = 0         # uffd handlers running
        self.extra = []           # other processes this VM has
        self.pool_gives = None    # what huge_pool gives for a reservation (None: what is asked)
        self.page_kib = 2048
        self.not_ready = set()    # the namespaces of the sources whose start fails
        self.warm, self.kept = True, 1
        self.failing = set()      # "snapshot" and "load": what fails for the next copies
        self.uffd = {"uffd_kernel": 1, "uffd_handler": 1}
        test = self

        class CopyVM:
            def __init__(self, ns, cdir, sock, console):
                self.ns, self.pid = ns, None

            def start(self, *args):
                test.events.append(("copy_start", self.ns))
                test.running += 1
                test.copy_vms += 1
                self.pid = 5151

            def api(self, method, path, body):
                test.loads.append((method, path, body))
                if "load" in test.failing:
                    raise RuntimeError("the load failed")

        rd = self.rd = B.RestoreDiag.__new__(B.RestoreDiag)
        rd.prof = types.SimpleNamespace(app_root=os.path.join(self.root, "app"))
        os.makedirs(rd.prof.app_root)
        rd.private = os.path.join(self.root, "private")
        os.makedirs(rd.private)
        rd.sources, rd.samples, rd.checks, rd.mode, rd.live, rd.rdiag_sources = {}, [], [], "quick", [], []
        rd.rng = B.random.Random(3)
        rd.start_microvm_source = self.start_microvm_source
        rd.stop_source = self.stop_source
        rd.warm_source = lambda src: self.warm
        rd.start_forwarder = self.start_forwarder
        rd.snapshot_source = self.snapshot_source
        rd.start_handler = self.start_handler
        rd.wait_page = self.wait_page
        rd.remove_copy = self.remove_copy
        rd.cleanup_state = self.cleanup_state
        route = GOOD_NET.replace("links 1", "links 2")   # loopback and the copy's tap
        exists = os.path.exists
        mem = {5151: {**B.PROC_MEMORY_UNREAD, "minflt": 900, "majflt": 2, "hwm_kib": 300000},
               6161: {**B.PROC_MEMORY_UNREAD, "minflt": 50, "majflt": 0, "hwm_kib": 2000}}
        for target, name, value in (
                (B, "processes", lambda: ([(4242, "firecracker", 0)] * self.running
                                          + [(6161, B.UFFD_COMM, 0)] * self.handlers + self.extra)),
                (B, "netns", lambda op, ns, kind, check=True: (self.events.append((op, ns)) or types.SimpleNamespace(
                    stdout=route, stderr="", returncode=0))),
                (B, "in_netns", lambda ns: contextlib.nullcontext()),
                (B, "meminfo_value", self.meminfo_value),
                (B, "huge_pool", self.huge_pool),
                (B, "uffd_ready", lambda: self.uffd),
                (B, "proc_memory", lambda pid: mem.get(pid, {**B.PROC_MEMORY_UNREAD, "minflt": 1})),
                (B, "MicroVM", CopyVM),
                (B, "VmSampler", FakeSampler),
                (B, "RDIAG_HOLD_S", 0),
                (B, "note", lambda *a: None),
                (B, "say", lambda *a: None),
                (B.mf, "say", lambda *a: None),
                (B.mf, "settle", lambda: self.events.append(("settle",))),
                (B, "FC_RUN", os.path.join(self.root, "run")),
                (B.os.path, "exists", lambda p: p == "/dev/kvm" or exists(p))):
            p = mock.patch.object(target, name, value)
            p.start()
            self.addCleanup(p.stop)

    # -- the stand-ins

    def start_microvm_source(self, src, huge_pages=False):
        self.events.append(("source", src.ns, huge_pages, self.pool_calls[-1:]))
        src.vm = FakeVM(self)
        src.vm.start()
        self.rd.sample("boot", server=src.server, ready_ms=5000.0)
        return src.ns not in self.not_ready

    def stop_source(self, src):
        self.events.append(("stop", src.ns))
        if src.vm is not None and src.vm.pid:
            self.running -= 1

    def start_forwarder(self, ns, listen, connect, rename=None, inside=False):
        self.events.append(("fwd", ns, listen, connect, rename, inside))
        return object()

    def snapshot_source(self, src, cdir):
        self.events.append(("snapshot", src.ns))
        if "snapshot" in self.failing:
            raise RuntimeError("the snapshot failed")
        for name, size in (("vm.state", 10), ("vm.mem", 1000)):
            with open(os.path.join(cdir, name), "wb") as f:
                f.write(b"x" * size)
        t = time.monotonic()
        return t + 0.01, t + 0.02, t + 0.03

    def start_handler(self, ns, sock, mem, log):
        self.events.append(("handler", ns, os.path.basename(mem)))
        self.handlers += 1
        test = self

        class Handler:
            pid = 6161

            def kill(self):
                test.handlers -= 1

            def wait(self):
                return -9
        return Handler()

    def wait_page(self, c, deadline, src):
        self.deadlines.append((time.monotonic(), deadline))
        t = time.monotonic()
        return {"answered": True, "kept": self.kept, "not_ok": 0, "first": t, "t": t}

    def remove_copy(self, c):
        self.events.append(("remove", c.ns))
        if c.server is not None and c.server.pid:
            self.running -= 1
            self.copy_vms -= 1
        shutil.rmtree(os.path.join(self.rd.prof.app_root, c.name), ignore_errors=True)
        self.rd.live.remove(c)

    def cleanup_state(self):
        procs = [("firecracker", 0, 1, 0, "firecracker")] * self.copy_vms + [(B.UFFD_COMM, 0, 1, 0, "h")] * self.handlers
        return B.leftovers([], os.listdir(self.rd.prof.app_root), 0, procs, 0, 99, 0)

    def meminfo_value(self, key, path="/proc/meminfo"):
        total = self.pool_calls[-1] if self.pool_calls else 0
        return {"Hugepagesize": self.page_kib, "HugePages_Total": total, "HugePages_Free": total - 384}[key]

    def huge_pool(self, pages, proc="/proc"):
        self.pool_calls.append(pages)
        return pages if self.pool_gives is None or not pages else self.pool_gives

    # -- helpers

    def recs(self, kind):
        return [s for s in self.rd.samples if s["kind"] == kind]

    def sources_up(self):
        self.rd.rdiag_source(0)
        self.rd.rdiag_source(1)
        self.events.clear()

    # -- the tests

    def test_the_sources_run_throughout_and_the_copies_restore_one_at_a_time_in_the_shuffled_order(self):
        self.rd.phase_restorediag()
        plan = B.rdiag_plan(B.random.Random(3))
        copies = self.recs("rdiag_copy")
        self.assertEqual([(s["arm"] - 1, s["rep"], s["k"]) for s in copies], plan)
        self.assertEqual(len(copies), 18)
        self.assertEqual([s["restore_error"] for s in copies], [0] * 18)
        self.assertEqual(self.recs("rdiag_plan")[0]["order"], " ".join(B.RDIAG_ARMS[a][0] for a, _, _ in plan))
        # Both sources were started first, the huge one on the pool reserved for it and a copy.
        self.assertEqual([e for e in self.events if e[0] == "source"], [("source", "mfbs1", False, []),
                                                                         ("source", "mfbs2", True, [768])])
        self.assertEqual([(s["running"], s["huge_reserved"], s["pool_used"]) for s in self.recs("rdiag_source")],
                         [(1, 0, -1), (1, 768, 384)])
        # Every copy started with only the sources' Firecrackers and no handler, and was gone after.
        one = [c for c in self.rd.checks if c["check"] == "diag_one_copy"]
        self.assertEqual([(c["ok"], c["alive"], c["handlers"]) for c in one], [(True, 2, 0)] * 18)
        self.assertEqual([c["ok"] for c in self.rd.checks if c["check"] == "copies_cleaned"], [True] * 18)
        kinds = [e[0] for e in self.events if e[0] in ("copy_start", "remove", "stop")]
        self.assertEqual(kinds, ["copy_start", "remove"] * 18 + ["stop", "stop"])
        # Each copy was made from its arm's source and loaded as its arm says, a handler for a Uffd one only.
        self.assertEqual([e[1] for e in self.events if e[0] == "snapshot"],
                         [f"mfbs{B.RDIAG_SOURCES[B.RDIAG_ARMS[a][1]][0]}" for a, _, _ in plan])
        self.assertEqual([body for _, _, body in self.loads],
                         [B.rdiag_load(a, f"{self.rd.prof.app_root}/copy{n}", f"{B.FC_RUN}/copy{n}.uffd")
                          for n, (a, _, _) in enumerate(plan, start=1)])
        self.assertEqual([e[1] for e in self.events if e[0] == "handler"],
                         [f"mfb{n}" for n, (a, _, _) in enumerate(plan, start=1) if a == 2])
        # The database's forwarder reaches the process source's own database: no fork, no rename.
        db = [e for e in self.events if e[0] == "fwd" and not e[5]]
        self.assertEqual({(e[3], e[4]) for e in db}, {(str(B.mf.PGPORT), None)})
        self.assertEqual(len(db), 18)
        self.assertEqual(self.pool_calls, [768, 0])   # released at the end
        self.assertEqual((self.running, self.handlers, self.rd.sources, self.rd.rdiag_sources, self.rd.live),
                         (0, 0, {}, [], []))
        self.assertEqual(os.listdir(self.rd.prof.app_root), [])

    def test_a_copy_while_another_microvm_or_a_handler_runs_stops_the_diagnostic(self):
        self.sources_up()
        for label, extra in (("a microVM", (5, "firecracker", 0)), ("a handler", (6, B.UFFD_COMM, 0))):
            with self.subTest(label):
                self.extra = [extra]
                with self.assertRaises(B.Abort):
                    self.rd.rdiag_copy(1, 0, 1, 1, self.uffd)
                self.assertEqual(self.rd.checks[-1]["check"], "diag_one_copy")
                self.assertFalse(self.rd.checks[-1]["ok"])
                self.assertEqual(self.events, [])   # nothing settled, snapshotted or started

    def test_a_huge_source_without_its_pages_does_not_start(self):
        for label, gives, page_kib, calls_made in (("a short pool", 500, 2048, [768, 0]),
                                                   ("another page size", None, 1024, [0])):
            with self.subTest(label):
                self.pool_calls, self.pool_gives, self.page_kib, self.rd.rdiag_sources = [], gives, page_kib, []
                self.rd.rdiag_source(1)
                rec = self.recs("rdiag_source")[-1]
                self.assertEqual((rec["running"], rec["source_error"], rec["huge_needed"], rec["huge_size_kib"]),
                                 (0, B.SOURCE_ERRORS["huge_pages_short"], 768, page_kib))
                self.assertEqual(rec["huge_reserved"], gives or 0)
                self.assertEqual(self.pool_calls, calls_made)
                self.assertEqual(self.rd.rdiag_sources, [None])
                self.assertNotIn("source", [e[0] for e in self.events])

    def test_the_copies_of_a_source_that_does_not_run_are_recorded_unrestored(self):
        self.not_ready = {"mfbs1"}
        self.rd.phase_restorediag()
        first, second = self.recs("rdiag_source")
        self.assertEqual((first["running"], first["source_error"], first["ready_ms"]),
                         (0, B.SOURCE_ERRORS["not_ready"], 5000.0))
        self.assertEqual(second["running"], 1)
        self.assertLess(self.events.index(("stop", "mfbs1")), self.events.index(("source", "mfbs2", True, [768])))
        for s in self.recs("rdiag_copy"):
            want = B.RESTORE_ERRORS["source_unavailable"] if s["arm"] == 1 else 0
            self.assertEqual((s["restore_error"], s["restored"]), (want, int(not want)), s)
        one = [c for c in self.rd.checks if c["check"] == "diag_one_copy"]
        self.assertEqual({(c["ok"], c["alive"], c["sources"]) for c in one}, {(True, 1, 1)})

    def test_a_uffd_copy_runs_its_handler_in_its_namespace_and_stops_it_with_the_copy(self):
        self.sources_up()
        before = time.monotonic()
        self.rd.rdiag_copy(1, 2, 1, 1, self.uffd)
        self.assertIn(("handler", "mfb1", "vm.mem"), self.events)
        self.assertLess(self.events.index(("handler", "mfb1", "vm.mem")), self.events.index(("copy_start", "mfb1")))
        self.assertEqual(self.handlers, 0)
        called, deadline = self.deadlines[0]
        self.assertGreaterEqual(deadline, before + B.DEADLINE_S)
        self.assertLessEqual(deadline, called + B.DEADLINE_S)
        self.rd.rdiag_copy(2, 0, 1, 1, self.uffd)
        uffd, file = self.recs("rdiag_copy")
        self.assertEqual((uffd["handler_minflt"], uffd["fc_minflt"], uffd["image_bytes"]), (50, 900, 1010))
        self.assertEqual((file["handler_minflt"], file["handler_hwm_kib"]), (-1, -1))
        self.assertEqual(len([e for e in self.events if e[0] == "handler"]), 1)

    def test_every_record_holds_every_field_whatever_became_of_the_copy(self):
        self.sources_up()
        self.rd.rdiag_copy(1, 0, 1, 1, self.uffd)                     # restored and kept
        self.kept = 0
        self.rd.rdiag_copy(2, 1, 1, 1, self.uffd)                     # restored, the session not kept
        self.kept, self.warm = 1, False
        self.rd.rdiag_copy(3, 0, 1, 2, self.uffd)                     # the source lost its session
        self.warm, self.failing = True, {"snapshot"}
        self.rd.rdiag_copy(4, 1, 1, 2, self.uffd)
        self.failing = {"load"}
        self.rd.rdiag_copy(5, 2, 1, 1, self.uffd)
        self.failing = set()
        self.rd.rdiag_copy(6, 2, 1, 2, {"uffd_kernel": 1, "uffd_handler": 0})
        self.rd.rdiag_sources[1] = None
        self.running -= 1
        self.rd.rdiag_copy(7, 1, 2, 1, self.uffd)
        recs = self.recs("rdiag_copy")
        self.assertEqual(len(recs), 7)
        for rec in recs:
            self.assertEqual(set(rec), set(recs[0]))
            self.assertTrue(all(isinstance(v, (int, float)) or k == "kind" for k, v in rec.items()), rec)
        self.assertEqual([r["restore_error"] for r in recs],
                         [0, 0] + [B.RESTORE_ERRORS[e] for e in ("session_lost", "snapshot_failed", "restore_failed",
                                                                 "uffd_unavailable", "source_unavailable")])
        kept, lost = recs[:2]
        self.assertEqual((kept["session_kept"], kept["answered"], kept["vm_steal_median"], kept["vm_steal_reads"]),
                         (1, 1, B.median_or_unread([3, 5]), 2))
        self.assertGreaterEqual(min(kept[k] for k in B.RDIAG_TIMES), 0)
        self.assertEqual((lost["session_kept"], lost["page_ms"], lost["server_ms"]), (0, -1, -1))
        self.assertGreaterEqual(lost["restore_ms"], 0)
        self.assertEqual((recs[3]["image_bytes"], recs[3]["restore_ms"]), (-1, -1))
        # A copy that was begun was removed whatever failed; one that was not left nothing to remove.
        self.assertEqual([e[1] for e in self.events if e[0] == "remove"], ["mfb1", "mfb2", "mfb4", "mfb5"])
        self.assertEqual([c["ok"] for c in self.rd.checks if c["check"] == "copies_cleaned"], [True] * 4)
        self.assertEqual((self.copy_vms, self.handlers, self.rd.live), (0, 0, []))

    def test_stage_b_refuses_the_restore_diagnostic_but_for_a_plain_quick_run(self):
        for label, mode, env in (("a full run", "full", {"MF_RESTORE_DIAG": "1"}),
                                 ("with servers", "quick", {"MF_RESTORE_DIAG": "1", "MF_SERVERS": "fc"}),
                                 ("with a fault", "quick", {"MF_RESTORE_DIAG": "1", "MF_FAULT": "copy_left"}),
                                 ("with the boot diagnostic", "quick", {"MF_RESTORE_DIAG": "1", "MF_BOOT_DIAG": "1"}),
                                 ("another value", "quick", {"MF_RESTORE_DIAG": "yes"})):
            with self.subTest(label), mock.patch.dict(os.environ, env), \
                    mock.patch.object(B.mf, "no_cores", lambda: None), \
                    mock.patch.object(B.mf, "Profile", lambda d: self.fail("the run started")), \
                    contextlib.redirect_stderr(io.StringIO()) as err:
                self.assertEqual(B.main(["stage_b.py", "stage-b", "/data/profile/x", mode, "r1"]), 2)
                self.assertIn("MF_RESTORE_DIAG=1 is for a quick run", err.getvalue())

    def test_the_scrub_fails_while_a_uffd_handler_is_left(self):
        result = types.SimpleNamespace(returncode=0, stdout="", stderr="")
        for procs, want in (([], 0), ([(9, B.UFFD_COMM, 0)], 1)):
            with self.subTest(procs=procs), mock.patch.object(B, "run", lambda cmd, **k: result), \
                    mock.patch.object(B.shutil, "rmtree", lambda *a, **k: None), \
                    mock.patch.object(B.os.path, "isdir", lambda p: False), \
                    mock.patch.object(B.mf, "scrub", lambda keep=None: 0), \
                    mock.patch.object(B.mf.Server, "pids", staticmethod(lambda: [])), \
                    mock.patch.object(B, "netns_list", lambda: []), \
                    mock.patch.object(B, "processes", lambda: procs), \
                    mock.patch.object(B.appdata, "running", lambda: collections.Counter(containers=0)), \
                    contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(B.scrub(), want)


class CopyBounds(test_stage.Machine):
    """Which bound a run gives each microVM server's copies (README.md, The pool)."""

    def test_a_quick_run_bounds_its_copies_as_a_full_run_does(self):
        # so the bounds a full run holds its copies to are the ones its quick runs ran under
        prof = test_stage.make_profile(self.root, session={"steps": [{"workspace": True}]})
        for mode in ("quick", "full"):
            with self.subTest(mode):
                st = B.StageB(prof, mode, f"r-{mode}")
                self.assertEqual(st.copy_max_kib, {"fc": 403456, "fc_both": 1449984})


class DatabaseConditions(test_stage.Machine):
    """Stage B's clusters are made as database-fork makes its own (README.md, Database
    conditions); stage A's are proved unchanged in test_stage.py."""

    def test_stage_b_runs_every_cluster_with_autovacuum_and_huge_pages_off_and_freezes_the_golden_copy(self):
        # Every server stage B starts is golden's data directory or a copy of it, so each
        # has these settings; huge_pages off keeps the pool for the microVMs.
        prof = test_stage.make_profile(self.root, session={"steps": [{"workspace": True}]})
        st = B.StageB(prof, "quick", "r1")
        conf, settle = test_stage.made_cluster(self.root, st.pg)
        self.assertEqual(conf, test_stage.REPLAY_CONF + "autovacuum = off\nhuge_pages = off\n")
        self.assertEqual(settle, ["VACUUM (FREEZE, ANALYZE)", "CHECKPOINT"])


def diag_summary_samples():
    """The boot diagnostic's samples as BootDiag writes them: its plan, a boot that was
    ready, one that was not and one whose huge pages could not be reserved."""
    where = {"rep": 1, "server": "fc_both", "mem_mib": 3108, "vcpus": 2}
    return [{"kind": "diag_plan", "boots": 10, "arms": 5, "repeats": 2, "cap_s": 180, "order": "3 1 5 2 4 4 1 2 3 5"},
            {"kind": "diag_boot", "boot": 1, "arm": 3, "huge_pages": 0, **where,
             **B.diag_facts(DIAG_CONSOLE, 4200.5, None, [3, 5], [9000, 8800], 9100, (10, 0, []), (90, 2, ["S", "R"]))},
            {"kind": "diag_boot", "boot": 2, "arm": 3, "huge_pages": 0, **where,
             **B.diag_facts(DIAG_CONSOLE, -1, B.ready_facts(attempts=9, waited_ms=180000))},
            {"kind": "diag_boot", "boot": 3, "arm": 5, "huge_pages": 1, **where,
             **B.diag_facts(wait={"vm_running": 0}, huge_needed=1554, huge_reserved=900, huge_size_kib=2048,
                            boot_error=B.BOOT_ERRORS["huge_pages_short"])}]


def diag_checks():
    return [{"check": cid, "ok": i % 2 == 0, "boot": 1, "alive": 0} for i, cid in enumerate(B.CHECK_IDS_DIAG)]


def rdiag_summary_samples():
    """The restore diagnostic's samples as RestoreDiag writes them: its plan, a source on
    4 KiB pages and one whose huge pages could not be reserved, a File copy that kept the
    session, a Uffd copy that did not, and one that was not restored."""
    fc = {**B.PROC_MEMORY_UNREAD, "minflt": 900, "majflt": 2, "hwm_kib": 300000, "rss_kib": 290000, "page_kib": 4}
    res = {"answered": True, "kept": 1, "not_ok": 0}
    times = {k: 100.0 + i for i, k in enumerate(B.RDIAG_TIMES)}
    return [{"kind": "rdiag_plan", "copies": 18, "arms": 3, "repeats": 3, "per_repeat": 2, "mem_mib": 768,
             "cap_s": 300, "hold_s": 4.0, "order": "c a b a c b", "uffd_kernel": 1, "uffd_handler": 1},
            {"kind": "rdiag_source", "source": 1, "huge_pages": 0, **B.rdiag_source_facts(5000.5, fc)},
            {"kind": "rdiag_source", "source": 2, "huge_pages": 1,
             **B.rdiag_source_facts(huge_needed=768, huge_reserved=500, huge_size_kib=2048,
                                    source_error=B.SOURCE_ERRORS["huge_pages_short"])},
            {"kind": "rdiag_copy", "copy": 1, "arm": 1, "rep": 1, "k": 1, "source": 1,
             **B.rdiag_copy_facts(times, res, fc, None, DIAG_CONSOLE, [3, 5], [8800, 8900], 805306378)},
            {"kind": "rdiag_copy", "copy": 2, "arm": 3, "rep": 1, "k": 1, "source": 2,
             **B.rdiag_copy_facts({"restore_ms": 12.5}, {**res, "kept": 0}, fc, fc, "", [4], [8700], 805306378)},
            {"kind": "rdiag_copy", "copy": 3, "arm": 2, "rep": 1, "k": 2, "source": 2,
             **B.rdiag_copy_facts(restore_error=B.RESTORE_ERRORS["source_unavailable"])}]


def rdiag_checks():
    return [{"check": cid, "ok": i % 2 == 0, "copy": 1, "alive": 2, "sources": 2, "handlers": 0}
            for i, cid in enumerate(B.CHECK_IDS_RDIAG)]


class Vocabulary(unittest.TestCase):
    # (what the variant holds, the summary writer, its samples, its checks, its arguments)
    VARIANTS = (("every kind of sample", B.summary_b, summary_samples, stage_b_checks, ("full",)),
                ("no samples and no checks", B.summary_b, list, list, ("quick",)),
                ("every boot of the diagnostic", B.summary_diag, diag_summary_samples, diag_checks, ()),
                ("a diagnostic with no samples and no checks", B.summary_diag, list, list, ()),
                ("every source and kind of copy of the restore diagnostic", B.summary_rdiag, rdiag_summary_samples,
                 rdiag_checks, ()),
                ("a restore diagnostic with no samples and no checks", B.summary_rdiag, list, list, ()))

    def test_every_sentence_of_the_summary_is_in_the_vocabulary(self):
        root = tempfile.mkdtemp(prefix="mf-stage-b-summary.")
        self.addCleanup(shutil.rmtree, root)
        for i, (_, write, samples, checks, args) in enumerate(self.VARIANTS):
            with open(os.path.join(root, f"summary-{i}.md"), "w") as f:
                f.write(write(samples(), checks(), *args))
        rc, out = vocab_files(root)
        self.assertEqual(rc, 0, out)

    def test_the_variants_run_every_line_of_the_summary_writers(self):
        for writer in (B.summary_b, B.summary_diag, B.summary_rdiag):
            code = writer.__code__
            codes = set(code_objects(code))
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
                for _, write, samples, checks, args in self.VARIANTS:
                    write(samples(), checks(), *args)
            finally:
                sys.settrace(old)
            self.assertEqual(sorted(code_lines(code) - hit), [], f"lines of {writer.__name__} no variant runs")

    def test_every_fixed_string_stage_b_writes_is_in_the_vocabulary(self):
        lits = stage_b_literals()
        self.assertGreater(len(lits), 100)
        root = tempfile.mkdtemp(prefix="mf-stage-b-literals.")
        self.addCleanup(shutil.rmtree, root)
        path = os.path.join(root, "strings.txt")
        with open(path, "w") as f:
            f.write("\n".join(lits) + "\n")
        rc, out = vocab_files(path)
        self.assertEqual(rc, 0, out)

    def test_every_facts_given_to_a_check_or_sample_is_read_by_the_vocabulary_test(self):
        # A rule whose facts no test read put words outside the vocabulary into
        # checks.txt (no_maintenance's counts), and only a run on the VM found them.
        self.assertGreaterEqual(len(splatted_sources(SRC)), 20)
        self.assertEqual(uncovered_splats(SRC), [])
        keys = {k for _, _, s in splatted_sources(SRC) if isinstance(s, list) for k in s}
        self.assertIn("files_ms", keys)   # record_copy's callers' keywords
        self.assertEqual(keys - set(stage_b_literals()), set())
        # A failure state's keys reached samples.jsonl through a splatted call and a
        # parameter, which the guard did not follow; only a run on the VM found them.
        bad = ("def f(self, where, state, **more):\n    ok, facts = new_rule()\n    extra = {'x': 1}\n"
               "    self.check('c', ok, **where, **facts, **extra, **more, **unknown)\n"
               "    self.sample('s', **new_record(), **(a() if ok else {'z': 1}), **err.other, **state)\n"
               "def g(self):\n    self.f({}, self.read_state(), y_ms=1)\n"
               "def h(self, st):\n    self.f({'w': 1}, state=st)\n")
        self.assertEqual(uncovered_splats(bad), [
            ("f", "facts", "new_rule"), ("f", "unknown", None), ("f", "new_record()", "new_record"),
            ("f", "a() if ok else {'z': 1}", "a"), ("f", "err.other", "attribute other"),
            ("f", "state", "read_state"), ("f", "state", None)])
        got = splatted_sources(bad)
        for row in (("f", "extra", ["x"]), ("f", "more", ["y_ms"]), ("f", "a() if ok else {'z': 1}", ["z"]),
                    ("f", "where", []), ("f", "where", ["w"])):
            self.assertIn(row, got)

    def test_the_network_check_lines_include_the_docker_probes(self):
        # They run only where Neon's compute image exists, so no run without Neon puts
        # them through the vocabulary check; a parse that missed them would hide that.
        lines = set(net_check_lines())
        for want in ("probe container-bridge-tcp as root: blocked",
                     "probe container-mfprobe-lookup as root: blocked",
                     "probe namespace-tcp as root: blocked",
                     "control published-port: answered",
                     "control bridge-published-port: answered",
                     "docker probes: not run, though the Neon setup is done",
                     "control namespace-forward: no answer",
                     "control container-network: no answer",
                     "probe public-v4-https as app: blocked",
                     "rule set: as written by close"):
            self.assertIn(want, lines)


if __name__ == "__main__":
    unittest.main(verbosity=1)
