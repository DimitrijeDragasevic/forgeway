#!/usr/bin/env python3
"""Stage B of the real-app measurement: copies of the whole running application, its
server and its database, made while the source runs and holds database connections.
Runs as root inside mf-real-app-b.

  stage_b.py stage-b PROFILE_DIR MODE RUN_NAME   measure stage B (MODE quick or full);
                                                 refuses to start unless the route is closed
  stage_b.py scrub                               remove what stage B started, then what
                                                 mf.py scrub removes

With MF_BOOT_DIAG=1, a quick stage-b runs the boot diagnostic (BootDiag) in place of the
measurement: microVM sources booted one at a time, with no forks. With MF_RESTORE_DIAG=1,
it runs the restore diagnostic (RestoreDiag) instead: copies restored one at a time from
two fc sources, one on 2 MiB huge pages, by File and Uffd restores.

The source is stage A's prepared database (a writable snapshot of its golden copy) and
the application built from it, signed in once before any copy is made. Each copy runs
in a network namespace of its own that has loopback only, so that it answers on the
same address and port as the source and has no route out. Its database is made by one
of slice 1's methods (measurements/database-fork, copied in by run.sh from a pinned
commit): a database in the source's server (dump, wal_log, file_copy, file_clone),
reached from the namespace through nsfwd.py, or a second server on a copy of the
source's data directory (snap, cpreflink), started in the namespace. Its server is
either a cold start of the application from a snapshot of the source's files, or the
source's running server itself: CRIU dumps it while it keeps running and restores it in
the copy's namespace, with the snapshot of the files in the place of the source's.

Two more sources run the same application in Firecracker microVMs, each in a namespace
of its own whose one other link leads to the microVM: one (fc) reaches the source's
database server through a forwarder, the other (fc_both) holds its own database server
on a copy of the golden data. A copy of either is a Full snapshot of the paused microVM
with reflinks of its drives, restored in the copy's namespace; fc's copies take their
database by each of slice 1's methods, fc_both's copies hold theirs in the snapshot.

Last, the database by Neon (slice 1's Neon stack, set up for PostgreSQL 16 by
setup-neon.sh): the source's database is loaded into Neon's main compute once; a
process source (in a namespace of its own) and an fc source each run on a branch of it
with a compute of their own; a copy's database is a branch of its source's timeline at
the source's flush LSN with a compute of its own, reached through a forwarder, and its
server is made by cold, criu or fc as above.

Only fixed messages and numbers go to standard output; error text goes to the private
notes.
"""
from __future__ import annotations

import base64
import calendar
import collections
import contextlib
import hashlib
import hmac
import http.client
import json
import os
import pwd
import random
import re
import select
import shutil
import signal
import socket
import statistics
import struct
import subprocess
import sys
import threading
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import appdata  # noqa: E402
import mf  # noqa: E402
import nouring  # noqa: E402
import nsfwd  # noqa: E402
import procstate  # noqa: E402
import session_http  # noqa: E402
from mf import Abort, fmt, note, run, say, stats, table_in  # noqa: E402

S1 = "/opt/mf/s1"            # slice 1's guest code, as run.sh copies it from the pinned commit
PGB16 = "/opt/mf/pgb16"      # slice 1's PostgreSQL programs, as stage B runs them (guest/pgb16)
COPY_SOCK = "/run/mfb-pg"    # one socket directory per copy of the source's server
CRIU_IMG = "/dev/shm/mfb-criu"   # one CRIU image folder per copy, in memory
CRIU_LOCK = "iptables"       # how CRIU holds the dumped connections still while it works
DEADLINE_S = 120             # from the fork command to the signed-in page
# An application may limit sign-ins, for example to 3 in 60 s. Stage B signs in at most
# SIGN_IN_BUDGET[0] times in any SIGN_IN_BUDGET[1] seconds, counted over the whole run, so
# that it stays under SIGN_IN_LIMIT, which the run's check reads.
SIGN_IN_LIMIT = (3, 60.0)
SIGN_IN_BUDGET = (2, 65.0)
# The bounds of stage B's requests and queries; their basis is README.md, Bounds, and each
# run records the longest of what they bound (LONGEST, the bounds record).
REQUEST_S = 104              # each socket operation of an HTTP request (connect, send, each read)
PROBE_S = 5                  # at a failed session, the fresh connection to the database and each query
QUERY_S = 300                # every other psql call of stage B: its connection and each statement
LONGEST = {"step_ms": 0, "query_ms": 0, "fingerprint_ms": []}   # StageB() empties it
FORWARDER_S = 10             # a forwarder's "ready"
DIAGNOSTICS = {"quick": 1, "full": 0}   # a microVM's procstate loop on its console (fc-init.sh)
APP_USER = "mfapp"           # the application's user, as mf.as_app_user runs it
MODES_B = {"quick": {"builds": 1, "restores": 2, "reps": 1, "copies": 2},
           "full": {"builds": 1, "restores": 2, "reps": 5, "copies": 3}}
PHASES_B = ("start", "build", "dump", "restore", "golden", "source", "microvms", "forks", "neon", "end")
CHECK_IDS_B = (
    "route_closed_start", "build_measured_in_run", "build_exit", "dump_present", "restore_exit", "restore_objects",
    "schema_as_restored", "prepare_exit", "schema_after_prepare", "prepare_applied_all", "hook_keys_known",
    "end_states_identical", "visitor_seeded", "session_steps",
    "source_route_closed", "uffd_ready", "huge_pool_reserved", "microvm_source_ready", "neon_buffers_match", "neon_source_ready", "source_app_user", "source_io_uring_off",
    "source_holds_connections", "no_maintenance", "copy_route_closed", "method_outcome", "server_made", "copy_answered",
    "restored_route_closed", "microvm_own_drives", "drives_reflinked", "copy_own_database",
    "write_isolated", "source_still_serves", "copy_in_pool", "db_no_hugetlb", "copies_cleaned", "source_session_kept", "sign_ins_under_limit",
    "outbound_as_expected", "forwarded_none", "route_closed_end", "run_completed",
)
# Slice 1's methods, in its order; checked against its bench.py when it is loaded.
DB_METHODS = ("dump", "wal_log", "file_copy", "file_clone")
CLUSTER_METHODS = ("snap", "cpreflink")
METHODS = DB_METHODS + CLUSTER_METHODS
IN_VM = "in_vm"              # fc_both's database: in the microVM's snapshot with its server
NEON = "neon"                # a branch of the source's Neon timeline with a compute of its own
NEON_SERVERS = ("cold", "criu", "fc")
# How a copy's server is made: a cold start, CRIU's dump of the source and restore, or a
# snapshot of a microVM source and restore: fc, whose database is forked by each of slice
# 1's methods, and fc_both, whose database is inside the microVM.
SERVERS = ("cold", "criu", "fc", "fc_both")
FC_SERVERS = ("fc", "fc_both")
PAIRS = (tuple((server, method) for server in ("cold", "criu", "fc") for method in METHODS) + (("fc_both", IN_VM),)
         + tuple((server, NEON) for server in NEON_SERVERS))
# Firecracker and its guest kernel as setup-b.sh installs them (slice 2's pinned versions).
FC_BIN = "/opt/mf-fc/firecracker"
FC_KERNEL = "/opt/mf-fc/vmlinux"
FC_KERNEL_VERSION = "6.1.155"
FC_ROOTFS = "/data/fc/rootfs.ext4"
FC_CFG = "/mnt/mf-cfg"       # the configuration drive, as a microVM mounts it (setup-b.sh)
FC_RUN = "/run/mfb-fc"       # the microVMs' API sockets
FC_HOST = "172.16.0.1"       # the namespace's end of a microVM's link (netns-b.sh)
FC_GUEST = "172.16.0.2"      # the microVM's end
FC_RELAY_PORT = 3080         # where the microVM's relay to its application listens
# The application's microVM (fc). fc_both holds the application and its database in one
# microVM: fc's memory plus what the database gets in the process arm, its shared buffers
# and its data directory in the page cache. Each gets FC_VCPUS, and never more than this
# VM's CPUs less FC_FREE_CPUS, which lowered the guests' steal (fc_machine; README.md,
# Stage B's sizes).
FC_MEM_MIB = 768
FC_VCPUS = 2
FC_FREE_CPUS = 2
FC_BOOT_ARGS = "console=ttyS0 reboot=k panic=1 init=/sbin/mf-fc-boot"
FC_DRIVES = {"fc": ("rootfs.ext4", "cfg.ext4", "app.ext4"), "fc_both": ("rootfs.ext4", "cfg.ext4", "app.ext4", "pg.ext4")}
FC_READY_S = 300             # from a microVM source's start to its ready page
API_CONNECT_S = 2.0          # how long a call of a running Firecracker's API tries to connect
# The boot diagnostic (BootDiag; README.md, Stage B's boot diagnostic): microVM sources
# booted one at a time with no forks, each arm (server, memory MiB, on 2 MiB huge pages)
# DIAG_REPEATS times in a shuffled order, each waiting DIAG_READY_S at most for its
# ready page while this VM is read every DIAG_SAMPLE_S.
DIAG_ARMS = (("fc_both", 1024, 0), ("fc_both", 2048, 0), ("fc_both", 3108, 0), ("fc", 3108, 0),
             ("fc_both", 3108, 1))
DIAG_REPEATS = 2
DIAG_READY_S = 180
DIAG_SAMPLE_S = 2.0
HUGE_PAGE_KIB = 2048         # Firecracker's huge_pages "2M"
PHASES_DIAG = ("start", "build", "dump", "restore", "golden", "source", "bootdiag", "end")
CHECK_IDS_DIAG = CHECK_IDS_B + ("diag_kvm", "diag_one_microvm")
# The restore diagnostic (RestoreDiag; README.md, Stage B's restore diagnostic): two fc
# sources of RDIAG_MEM_MIB, one on 4 KiB pages and one on 2 MiB huge pages, alive
# throughout, and copies restored from them one at a time in a shuffled order. An arm is
# (its letter, the source's index in RDIAG_SOURCES, the memory backend of the restore,
# the restore's huge_pages override or None): a File restore of the 4 KiB source; a File
# restore of the huge source on the host's default pages ("None"); a Uffd restore of the
# huge source on its 2 MiB pages, its faults served by UFFD_HANDLER.
RDIAG_MEM_MIB = FC_MEM_MIB
RDIAG_SOURCES = ((1, 0), (2, 1))    # (the namespace's and folder's number, on huge pages)
RDIAG_ARMS = (("a", 0, "File", None), ("b", 1, "File", "None"), ("c", 1, "Uffd", None))
RDIAG_REPEATS = 3
RDIAG_COPIES = 2                    # copies per arm and repeat
UFFD_HANDLER = "/opt/mf-uffd/mf-uffd-handler"   # run.sh copies it in (uffd/build.sh builds it)
UFFD_COMM = "mf-uffd-handler"       # its command name in /proc (15 characters, so whole)
UFFD_SOCKET_S = 5.0                 # how long the handler may take to bind its socket
RDIAG_HOLD_S = 4.0                  # a copy kept after its page, for its console's and this VM's steal
RDIAG_KEYS = ("fc", "fc_2m")        # the sources' keys in StageB.sources, by RDIAG_SOURCES' order
RDIAG_METHOD = "shared"             # a copy's database: the process source's, never forked
PHASES_RDIAG = ("start", "build", "dump", "restore", "golden", "source", "restorediag", "end")
CHECK_IDS_RDIAG = CHECK_IDS_B + ("diag_kvm", "diag_one_copy")
# The measured fc and fc_both (README.md, The microVM sources): a source boots on 2 MiB
# huge pages, its memory rounded up to whole pages, and each copy is restored by Uffd, its
# faults served by a UFFD_HANDLER of its own. Before a source boots, the pool (huge_pool)
# is reserved for the source's pages and its live copies, each bounded by
# its server's COPY_BOUND_MARGIN times the most hugetlb memory a copy of its server was
# seen to take (COPY_HUGETLB_MAX_KIB: the largest copy_in_pool hugetlb_kib of every copy
# of four quick runs, a retried write's copy too, README.md, Firecracker, The pool), and
# never by more than the source's memory; quick and full runs alike. fc's margin is the
# wider, for copy 1's longer life in a full run; fc_both's copy is held by its guest's
# memory. The pool is reserved with the caches dropped first, up to POOL_TRIES times.
COPY_BOUND_MARGIN = {"fc": 1.5, "fc_both": 1.25}
COPY_HUGETLB_MAX_KIB = {"fc": 403456, "fc_both": 1449984}
POOL_TRIES = 3
POOL_SHORT = ("the huge page pool could not be reserved", "echo <pages> > /proc/sys/vm/nr_hugepages")
UFFD_UNREADY = ("the uffd handler is not ready", "mf-uffd-handler <socket> <memory file>")
# Slice 1's Neon stack as setup-neon.sh sets it up for PostgreSQL 16, with its storage on
# the data disk; the images are the ones setup-neon.sh pulls.
NEON_DIR = "/opt/mf-neon"
NEON_ROOT = "/data/neon"


def neon_mark(key):
    """setup-neon.sh's marker for the key run.sh gives (MF_NEON_KEY, lib.sh's neon_key);
    without a key of 16 hex digits, a path that never exists: Neon is then not set up."""
    return f"/var/lib/mf/setup-b-neon-{key}" if re.fullmatch(r"[0-9a-f]{16}", key or "") else "/nonexistent/setup-b-neon"


NEON_MARK = neon_mark(os.environ.get("MF_NEON_KEY"))
NEON_FAILED = "/var/lib/mf/setup-neon-failed"   # the public command of the setup step that failed
NEON_IMAGES = (("storage", "ghcr.io/neondatabase/neon@sha256:"
                "7a4f124917bb929964b2d696d710f19584f80bb9bd51b2af4a6e2425434c761f"),
               ("PostgreSQL 16 compute", "ghcr.io/neondatabase/compute-node-v16@sha256:"
                "b3e151661bd2ee11eb2843c8926001966cb23969227e9673c5f42fc3fbe14249"))
NEON_USER = "cloud_admin"    # the computes' administrator and password, as slice 1's stack sets them
NEON_SOURCES = {"cold": "neon-process", "criu": "neon-process", "fc": "neon-fc"}
NEON_NS = {"neon-process": "mfbs3", "neon-fc": "mfbs4"}
NEON_SETUP = "the Neon setup failed"
# Each step of the Neon phase that can fail before a copy is made: its reason and command.
NEON_STEPS = {"up": ("the Neon stack did not start", "docker compose -p mfneon up -d"),
              "load": ("the source's database was not loaded into Neon",
                       "pg_dump -Fc <source> | pg_restore -d <neon>"),
              "source": ("the Neon source did not answer signed in",
                         "POST /v1/tenant/<tenant>/timeline/, docker run built-compute")}
# PostgreSQL's refusals that are a result, not a failure, by SQLSTATE: a template copy
# while the source database has sessions (55006), and the clone setting, which a server
# before version 18 does not know (42704).
EXPECTED_REFUSALS = {"wal_log": ("55006",), "file_copy": ("55006",), "file_clone": ("42704", "55006")}
REASONS = {"55006": "the source database is in use by other sessions",
           "42704": "the server has no such setting"}
# What each method runs, for a failure that is not a database error.
COMMANDS = {"dump": "pg_dump -Fc <source> | pg_restore -d <copy> --no-owner --no-privileges",
            "wal_log": "CREATE DATABASE <copy> TEMPLATE <source> STRATEGY WAL_LOG",
            "file_copy": "CREATE DATABASE <copy> TEMPLATE <source> STRATEGY FILE_COPY",
            "file_clone": "CREATE DATABASE <copy> TEMPLATE <source> STRATEGY FILE_COPY",
            "snap": "btrfs subvolume snapshot <source> <copy>",
            "cpreflink": "cp -a --reflink=always <source> <copy>",
            NEON: "POST /v1/tenant/<tenant>/timeline/ at the source's flush LSN, docker run built-compute"}
# What each server method runs, by step, for a step that failed.
SERVER_COMMANDS = {("criu", "dump"): "criu dump --leave-running --tcp-established",
                   ("criu", "restore"): "criu restore --restore-detached --tcp-established",
                   ("fc", "snapshot"): "PATCH /vm Paused, PUT /snapshot/create Full, cp --reflink=always <drives>",
                   ("fc", "restore"): "firecracker --api-sock <socket>, PUT /snapshot/load"}
SERVER_TOOLS = {"criu": "CRIU", "fc": "Firecracker"}
FC_SOURCE_COMMAND = "firecracker --api-sock <socket> --config-file <config>"
NO_KVM = ("the machine has no /dev/kvm", "test -c /dev/kvm")
# A source's database server that did not answer the no_maintenance read: its pairs end.
SOURCE_UNREAD = ("the source's database server did not answer", "psql: the no_maintenance read")
# Where a query was not read (DbUnread's at, unread_where in the records).
UNREAD_WHERE = {"maintenance": 1, "copy": 2, "write": 3, "fork": 4}
FAULTS_B = ("copy_left", "copy_route_open", "microvm_left", "copy_db_stopped")
_TOKEN = r"(?:[A-Z_]+|<copy>|<source>|=|file_copy_method|clone|copy)"
PUBLIC_STATEMENT = re.compile(rf"{_TOKEN}(?: {_TOKEN})*")


# ---------------------------------------------------------------- the rules, as pure functions

def outcome_ok(method, ran, sqlstate):
    """A method passes when it made a copy, or when PostgreSQL refused it with a refusal
    that is a result for this method."""
    return bool(ran) or sqlstate in EXPECTED_REFUSALS.get(method, ())


def public_reason(sqlstate):
    if sqlstate is None:
        return "the method failed without a database error"
    if sqlstate in REASONS:
        return REASONS[sqlstate]
    return f"SQLSTATE {sqlstate}" if re.fullmatch(r"[0-9A-Z]{5}", sqlstate) else "an unknown SQLSTATE"


def public_statement(stmt):
    """The statement that showed a refusal, with the copy's and the source's names
    replaced and the owner left out; any other word withholds it."""
    if not stmt:
        return "none"
    s = re.sub(r"\s+OWNER\s+\S+", "", stmt.strip())
    s = re.sub(r'^CREATE DATABASE "[^"]*"', "CREATE DATABASE <copy>", s)
    s = re.sub(r'TEMPLATE "[^"]*"', "TEMPLATE <source>", s)
    s = " ".join(s.split())
    return s if PUBLIC_STATEMENT.fullmatch(s) else "statement withheld"


def public_command(method, sqlstate, stmt):
    return public_statement(stmt) if sqlstate else COMMANDS[method]


def page_ok(status, items, expect_status, expect_items):
    return status == expect_status and (expect_items is None or items == expect_items)


def most_in_window(times, window):
    """The most of times (seconds) that fall in any span of window seconds."""
    times = sorted(times)
    return max((sum(1 for u in times[i:] if u - t < window) for i, t in enumerate(times)), default=0)


def copy_route_facts(out, rc, taps=0):
    """netns-b.sh check's output: the namespace has loopback as its only link (and, with
    taps, a microVM's link), no route but that link's own, its rule set as written, and
    every probe blocked."""
    def num(key):
        m = re.search(rf"^{key} (\d+)$", out, re.M)
        return int(m.group(1)) if m else -1
    facts = {"links": num("links"), "routes": num("routes"),
             "guard": int(bool(re.search(r"^guard as written$", out, re.M))),
             "probes_blocked": out.count(": blocked"), "probes_reached": out.count(": reached")}
    ok = (rc == 0 and facts["links"] == 1 + taps and facts["routes"] == 0 and facts["guard"] == 1
          and facts["probes_reached"] == 0 and facts["probes_blocked"] >= 2)
    return ok, facts


def restored_route_facts(out, rc):
    """netns-b.sh restored's output: copy_route_facts' facts, still met after CRIU's restore
    ran iptables in the copy's namespace, and the control on loopback answered."""
    ok, facts = copy_route_facts(out, rc)
    facts["control"] = int(bool(re.search(r"^control loopback: answered$", out, re.M)))
    return ok and facts["control"] == 1, facts


def own_database(copy_fp, source_fp, login_tables, own_connections):
    """The copy holds the source's data as it was at the fork (the tables written by
    logging in left out) and its server is connected to the copy's own database."""
    keys = set(copy_fp) | set(source_fp)
    differ = [t for t in keys if not table_in(t, login_tables) and copy_fp.get(t) != source_fp.get(t)]
    ok = bool(source_fp) and not differ and own_connections >= 1
    return ok, {"tables": len(keys), "tables_differing": len(differ), "own_connections": own_connections}


def isolation(c1_before, c1_after, src_before, src_after, c2_before, c2_after, login_tables):
    """A login through the first copy changed at least one table there, only tables the
    profile lists as written by logging in, and none of those in the source or in the
    second copy."""
    changed = sorted(t for t in set(c1_before) | set(c1_after) if c1_before.get(t) != c1_after.get(t))
    outside = [t for t in changed if not table_in(t, login_tables)]
    in_source = [t for t in changed if src_before.get(t) != src_after.get(t)]
    in_other = [t for t in changed if c2_before.get(t) != c2_after.get(t)]
    ok = bool(changed) and not outside and not in_source and not in_other
    return ok, {"tables_written": len(changed), "tables_outside_login": len(outside),
                "tables_changed_in_source": len(in_source), "tables_changed_in_other_copy": len(in_other)}


def attempt_leaks(c1_before, c1_after, src_before, src_after, c2_before, c2_after, login_tables):
    """One write attempt's own changes, its databases read just before and just after it:
    the tables it changed in the first copy, those of them outside the tables logging in
    writes, and every table that changed in the source and in the second copy. The
    attempt leaked when any of the last three is not 0, whether it signed in or not."""
    def changed(before, after):
        return sorted(t for t in set(before) | set(after) if before.get(t) != after.get(t))
    written = changed(c1_before, c1_after)
    facts = {"tables_written": len(written),
             "tables_outside_login": sum(1 for t in written if not table_in(t, login_tables)),
             "tables_changed_in_source": len(changed(src_before, src_after)),
             "tables_changed_in_other_copy": len(changed(c2_before, c2_after))}
    return facts["tables_outside_login"] == 0 and facts["tables_changed_in_source"] == 0 \
        and facts["tables_changed_in_other_copy"] == 0, facts


# A write attempt's outcome (write_attempt's `outcome`).
WRITTEN, STALE, FAILED = "written", "stale_connection", "failed"


def stale_connection(restored_connections, restored_db_open, status, tables_written, probe_db_answered, db_resets):
    """Whether a failed first write attempt failed on a connection the copy's restore
    brought back dead, by evidence only, each fact read or the answer is no: the copy
    restored at least one of the source's connections and holds none of their database
    ends (its database was not restored with it); the failing step was answered with a
    5xx (a request that failed has status -1); the attempt wrote no table in the copy; a
    fresh connection from the copy completed a query in its database (probe_db_answered
    1); and, during the attempt, the copy's namespace sent at least one reset from the
    database's port toward a port of a restored connection (db_resets, -1 unread)."""
    return (restored_connections >= 1 and restored_db_open == 0 and 500 <= status <= 599
            and tables_written == 0 and probe_db_answered == 1 and db_resets >= 1)


def leftovers(namespaces, entries, databases, procs, root_ns, app_uid, source_sid, images=(), source_ns=(),
              containers=(), timelines=0):
    """What of the copies is left, as counts: the copies' namespaces among namespaces,
    their trees among the entries of the application's and the database's folders, their
    CRIU images among images, the copies' databases, and among procs, each (command name,
    uid, network namespace inode, session id, command line): database or application
    processes outside the root namespace, application processes outside the source
    server's session, microVMs, the restore diagnostic's uffd handlers and forwarders;
    the copies' Neon computes among the
    container names, and their Neon timelines. The other sources' processes (in a
    namespace of source_ns, or a forwarder to one of their namespaces) are not counted."""
    procs = [p for p in procs if p[2] not in source_ns and "nsfwd.py mfbs" not in p[4]]
    return {"namespaces": sum(1 for n in namespaces if re.fullmatch(r"mfb\d+", n)),
            "trees": sum(1 for e in entries if re.fullmatch(r"copy\d+", e)),
            "images": sum(1 for e in images if re.fullmatch(r"copy\d+", e)),
            "databases": databases,
            "outside_root_namespace": sum(1 for comm, uid, ns, _, _ in procs
                                          if (comm == "postgres" or uid == app_uid) and ns != root_ns),
            "app_processes_not_source": sum(1 for _, uid, _, sid, _ in procs if uid == app_uid and sid != source_sid),
            "microvms": sum(1 for comm, *_ in procs if comm == "firecracker"),
            "uffd_handlers": sum(1 for comm, *_ in procs if comm == UFFD_COMM),
            "forwarders": sum(1 for *_, cmd in procs if "nsfwd.py" in cmd),
            "neon_computes": sum(1 for n in containers if re.fullmatch(r"mfneon_c_copy\d+", n)),
            "neon_timelines": timelines}


def in_docker(cgroup):
    """A process in a Docker container, by the text of its /proc/PID/cgroup: Neon's
    processes, which leftovers leaves to the containers' own count."""
    return bool(re.search(r"docker-[0-9a-f]{64}\.scope|/docker/[0-9a-f]{64}", cgroup))


def cleaned(state):
    """Nothing of a copy is left: every count is zero."""
    return all(v == 0 for v in state.values())


def parse_fi_du(text, column=1):
    """The bytes btrfs filesystem du -s --raw prints, summed over its paths: exclusive
    (column 1) or total (column 0)."""
    total = 0
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 4 and parts[0].isdigit() and parts[1].isdigit():
            total += int(parts[column])
    return total


def reflinked(fs, total, exclusive):
    """A microVM copy's drives are reflinks of the source's: they lie on btrfs, hold
    data, and less than a tenth of it is theirs alone (a full copy holds all of it)."""
    ok = fs == "btrfs" and exclusive * 10 < total
    return ok, {"btrfs": int(fs == "btrfs"), "drive_bytes": total, "drive_exclusive_bytes": exclusive}


def own_drives(links, copy_dir, expected):
    """Of the files a microVM holds open (their paths), its drives (.ext4) are the
    expected ones, each in the copy's own folder."""
    drives = sorted({p[:-len(" (deleted)")] if p.endswith(" (deleted)") else p for p in links})
    drives = [p for p in drives if p.endswith(".ext4")]
    inside = [p for p in drives if os.path.dirname(p) == copy_dir]
    ok = sorted(os.path.basename(p) for p in inside) == sorted(expected) and len(inside) == len(drives)
    return ok, {"drives_open": len(drives), "drives_outside_copy": len(drives) - len(inside)}


def fc_db_pairs(text):
    """(local, peer) of each connection in `ss -Htn state established` output inside a
    microVM's namespace that a microVM opened to the database's address there."""
    out = set()
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 4 and parts[0].isdigit() and parts[2] == f"{FC_HOST}:{mf.PGPORT}":
            out.add((parts[2], parts[3]))
    return out


def backends_of(rows, pairs):
    """Of rows (backend pid, client port) of a database server, the backends whose client
    is the local end of one of the (local, peer) pairs."""
    ports = {local.rpartition(":")[2] for local, _ in pairs}
    return sorted(int(pid) for pid, port in rows if str(port) in ports)


def server_failure(server, step):
    """The reason and the command a failed step of a server method is reported with."""
    kind = "fc" if server in FC_SERVERS else server
    return f"{SERVER_TOOLS[kind]}'s {step} failed", SERVER_COMMANDS[(kind, step)]


def fc_machine(server, buffers_bytes=0, data_bytes=0, cpus=None):
    """(vCPUs, memory MiB) of a microVM source of server. Either server gets FC_VCPUS,
    capped so that FC_FREE_CPUS of cpus (this VM's) stay free, and at least 1. fc gets
    FC_MEM_MIB; fc_both gets FC_MEM_MIB plus the process arm's database: its shared
    buffers (buffers_bytes) and its data directory (data_bytes), each rounded up to a MiB."""
    vcpus = max(1, min(FC_VCPUS, (cpus or os.cpu_count() or 1) - FC_FREE_CPUS))
    if server == "fc":
        return vcpus, FC_MEM_MIB
    mib = (lambda n: -(-n // 2**20))
    return vcpus, FC_MEM_MIB + mib(buffers_bytes) + mib(data_bytes)


def fc_config(server, vcpus, mem_mib, huge_pages=False):
    """A microVM source's Firecracker configuration: drives by paths relative to its
    folder (Firecracker's working directory), so that a copy restored in its own folder
    opens its own; the link tap0 of its namespace; vcpus and mem_mib (fc_machine). With
    huge_pages (every measured source, the boot diagnostic's huge arm and the restore
    diagnostic's huge source), the guest's memory is on 2 MiB huge pages, which must be
    reserved in this VM first (huge_pool)."""
    drives = [{"drive_id": name.split(".")[0], "path_on_host": name, "is_root_device": name == "rootfs.ext4",
               "is_read_only": name == "cfg.ext4"} for name in FC_DRIVES[server]]
    machine = {"vcpu_count": vcpus, "mem_size_mib": mem_mib, **({"huge_pages": "2M"} if huge_pages else {})}
    return {"boot-source": {"kernel_image_path": FC_KERNEL, "boot_args": FC_BOOT_ARGS},
            "drives": drives,
            "machine-config": machine,
            "network-interfaces": [{"iface_id": "eth0", "guest_mac": "06:00:ac:10:00:02", "host_dev_name": "tap0"}]}


def fork_groups(pairs):
    """pairs in the groups the forks phase runs them in, as (microVM server, pairs): one
    group per microVM server among them, in FC_SERVERS order, so that one microVM source
    runs at a time; the other servers' pairs go first in the first group, or make the one
    group (None, pairs) when no microVM server is among them. Each group's rounds run
    before the next group's start (README.md, Stage B's sizes)."""
    pairs = list(pairs)
    rest = [p for p in pairs if p[0] not in FC_SERVERS]
    vms = [s for s in FC_SERVERS if any(sv == s for sv, _ in pairs)]
    if not vms:
        return [(None, rest)] if rest else []
    return [(s, (rest if k == 0 else []) + [p for p in pairs if p[0] == s]) for k, s in enumerate(vms)]


def rotated(methods, rep):
    """The methods in the order of repetition rep (from 1): each starts one later."""
    k = (rep - 1) % len(methods)
    return tuple(methods[k:]) + tuple(methods[:k])


def step_record(rec):
    """One sign-in step as numbers and its letter only (never a body, header, name or
    value): the letter, the status and the expected one, its time in whole milliseconds
    (-1 for a step that was not requested), whether the step counts items, whether the
    count matched (1 when it counts none), and whether a capture failed."""
    def number(v):
        return v if isinstance(v, int) and not isinstance(v, bool) else -1
    step = rec.get("step")
    ms = rec.get("ms")
    counted = rec.get("expect_items") is not None
    return {"step": step if isinstance(step, str) and re.fullmatch("[A-Z]", step) else None,
            "status": number(rec.get("status")), "expect_status": number(rec.get("expect_status")),
            "ms": round(ms) if isinstance(ms, (int, float)) and not isinstance(ms, bool) else -1,
            "count_expected": int(counted), "count_matched": int(not counted or rec.get("items") == rec["expect_items"]),
            "capture_failed": int(bool(rec.get("capture_failed")))}


# ---------------------------------------------------------------- a microVM copy's timing and console

def since_ms(t, t_ref):
    """Milliseconds from t_ref to t (time.monotonic()), None when either is unknown."""
    return None if t is None or t_ref is None else round((t - t_ref) * 1000, 1)


PG_LOG_TIME = re.compile(r"(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)(\.\d+)? ([A-Za-z]+) ")


def pg_log_epoch(line):
    """The time a PostgreSQL log line begins with (log_line_prefix's %m), as seconds since
    the epoch; None for a line without one, or in a zone that is neither UTC nor this
    VM's own (time.tzname), which a time here cannot be compared with."""
    m = PG_LOG_TIME.match(line)
    if not m:
        return None
    stamp, frac, zone = m.groups()
    tm = time.strptime(stamp, "%Y-%m-%d %H:%M:%S")
    if zone in ("UTC", "GMT"):
        sec = calendar.timegm(tm)
    elif zone in time.tzname:
        sec = time.mktime(tm)
    else:
        return None
    return sec + (float(frac) if frac else 0.0)


DB_LOG_EVENTS = {"db_ready": "database system is ready to accept connections", "db_redo_done": "redo done at"}
DB_LOG_UNREAD = {"db_log_read": 0, "db_ready_ms": None, "db_redo_done_ms": None, "db_starting_up_lines": -1}


def db_log_times(path, t_ref, wall_minus_mono=None):
    """A copy's own PostgreSQL server's log at path, as times from t_ref (time.monotonic()):
    when it was first ready to accept connections (db_ready_ms) and when its recovery's
    redo was done (db_redo_done_ms; None for a server that did none), and how many of its
    lines refused a connection while it started (db_starting_up_lines). A log that cannot
    be read, or whose times cannot be compared with this VM's, is DB_LOG_UNREAD."""
    try:
        with open(path, errors="replace") as f:
            lines = f.read().splitlines()
    except (OSError, TypeError):
        return dict(DB_LOG_UNREAD)
    offset = (time.time() - time.monotonic()) if wall_minus_mono is None else wall_minus_mono
    out = {**DB_LOG_UNREAD, "db_starting_up_lines": sum(1 for x in lines if "the database system is starting up" in x)}
    for key, text in DB_LOG_EVENTS.items():
        line = next((x for x in lines if text in x), None)
        epoch = pg_log_epoch(line) if line else None
        if line and epoch is None:
            return dict(DB_LOG_UNREAD)
        out[f"{key}_ms"] = since_ms(epoch - offset, t_ref) if epoch is not None else None
    out["db_log_read"] = 1
    return out


def copy_timing(t_restore, t_loaded, answer, db_log, first, t_page):
    """A microVM copy's timing, in milliseconds from its restore (the snapshot's load
    asked for, t_restore; time.monotonic() throughout), never as times of day: the load's
    end; its database's readiness check (slice 1's first answer, LAST_ANSWER: a fresh
    TCP connection as the application's role, SELECT 1, every 2 ms) from its start to its
    end, its failed tries and whether it was answered; what the database's own log says
    (db_log_times); the copy's first answer and its page on the kept session. None for
    a time that is not known (a copy without a server of its own has no log to read)."""
    answer = answer or {}
    return {"load_end_ms": since_ms(t_loaded, t_restore), "db_check_start_ms": since_ms(answer.get("start"), t_restore),
            "db_check_end_ms": since_ms(answer.get("end"), t_restore),
            "db_check_failed_tries": answer.get("failed_tries", -1), "db_check_answered": answer.get("answered", -1),
            **db_log, "first_response_ms": since_ms(first, t_restore), "page_ms": since_ms(t_page, t_restore)}


# Errors an application's log may name, from the public JavaScript, Node.js, Python and
# database client libraries (Prisma's, node-postgres', psycopg's), and the key each is
# counted under (error_<key>); any other ...Error or ...Exception is error_other.
PUBLIC_ERRORS = {"Error": "base", "TypeError": "type", "RangeError": "range", "ReferenceError": "reference",
                 "SyntaxError": "syntax", "AbortError": "abort", "AggregateError": "aggregate", "SystemError": "system",
                 "DatabaseError": "database", "ConnectionError": "connection", "TimeoutError": "timeout",
                 "OperationalError": "operational", "InterfaceError": "interface", "ConnectionRefusedError": "refused",
                 "ConnectionResetError": "reset", "BrokenPipeError": "pipe", "OSError": "os", "RuntimeError": "runtime",
                 "ValueError": "value", "KeyError": "key", "PrismaClientKnownRequestError": "orm_known",
                 "PrismaClientUnknownRequestError": "orm_unknown", "PrismaClientInitializationError": "orm_init",
                 "PrismaClientRustPanicError": "orm_panic", "PrismaClientValidationError": "orm_validation"}
# Node.js's public error codes of a connection, and their keys (code_<key>).
PUBLIC_CODES = {"ECONNREFUSED": "refused", "ECONNRESET": "reset", "EPIPE": "pipe", "ETIMEDOUT": "timed_out",
                "ENOTFOUND": "not_found", "EHOSTUNREACH": "unreachable"}
# PostgreSQL's and its clients' public messages of a connection lost or not yet served.
PUBLIC_MESSAGES = {"starting_up": "the database system is starting up",
                   "connection_ended": r"Connection terminated|terminating connection|server closed the connection"}
ERROR_NAME = re.compile(r"\b((?:[A-Z][A-Za-z0-9]*)?(?:Error|Exception))\b")
HTTP_LINE = re.compile(r"\b(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b.*?\b([1-5][0-9]{2})\b")
STATUS_CLASSES = {2: "ok", 3: "redirect", 4: "client_error", 5: "server_error"}
KERNEL_LINE = re.compile(r"\[\s*\d+\.\d+\]")
FC_LOG_LINE = re.compile(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+ \[")


def app_log_counts(text):
    """A microVM's console text as counts only: its lines (but blank ones), those of its kernel, of its
    Firecracker and of the harness (procstate, nouring), and the rest, the application's
    (app_lines). Of the application's: those with a request and its status, by the
    status's class (status_ok, _redirect, _client_error, _server_error, and status_500 of
    them); those naming each public error (error_<key>, PUBLIC_ERRORS) or another
    (error_other), each public error code (code_<key>) and public message (message_...);
    and app_plain, those with none of these. A line counts once in each of its counts.
    Every key is there, 0 when nothing counts in it."""
    out = {"lines": 0, "kernel_lines": 0, "firecracker_lines": 0, "harness_lines": 0, "app_lines": 0,
           **{f"status_{v}": 0 for v in STATUS_CLASSES.values()}, "status_500": 0,
           **{f"error_{k}": 0 for k in PUBLIC_ERRORS.values()}, "error_other": 0,
           **{f"code_{k}": 0 for k in PUBLIC_CODES.values()}, **{f"message_{k}": 0 for k in PUBLIC_MESSAGES},
           "app_plain": 0}
    harness = (procstate.PREFIX, nouring.REPORT_PREFIX)
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        out["lines"] += 1
        if KERNEL_LINE.match(line):
            out["kernel_lines"] += 1
            continue
        if FC_LOG_LINE.match(line):
            out["firecracker_lines"] += 1
            continue
        if line.split(" ", 1)[0] in harness:
            out["harness_lines"] += 1
            continue
        out["app_lines"] += 1
        named = False
        m = HTTP_LINE.search(line)
        if m:
            named = True
            code = int(m.group(1))
            if code // 100 in STATUS_CLASSES:
                out[f"status_{STATUS_CLASSES[code // 100]}"] += 1
            out["status_500"] += int(code == 500)
        errors = set(ERROR_NAME.findall(line))
        for e in errors & set(PUBLIC_ERRORS):
            out[f"error_{PUBLIC_ERRORS[e]}"] += 1
        out["error_other"] += int(bool(errors - set(PUBLIC_ERRORS)))
        codes = {c for c in PUBLIC_CODES if re.search(rf"\b{c}\b", line)}
        for c in codes:
            out[f"code_{PUBLIC_CODES[c]}"] += 1
        msgs = {k for k, p in PUBLIC_MESSAGES.items() if re.search(p, line)}
        for k in msgs:
            out[f"message_{k}"] += 1
        named = named or bool(errors or codes or msgs)
        out["app_plain"] += int(not named)
    return out


def console_from(path, offset):
    """The console at path from byte offset on (all of it for offset 0), and its size."""
    try:
        with open(path, "rb") as f:
            f.seek(offset)
            data = f.read()
    except (OSError, TypeError):
        return "", offset
    return data.decode(errors="replace"), offset + len(data)


def console_size(path):
    try:
        return os.path.getsize(path)
    except (OSError, TypeError):
        return 0


REQUEST_ERRORS = (OSError, http.client.HTTPException)
# What a session was doing when it failed (`during` in its records).
DURING = {"source": 1, "page": 2, "write": 3, "steps": 4, "maintenance": 5, "ready": 6}
# A microVM copy's console windows (app_log's window): from its restore to its page
# (and its own checks), and its write test's sign-in.
APP_LOG_WINDOWS = {"page": 1, "write": 2}


def request_error(exc):
    """How a request failed, as a number: 1 no answer in time, 2 refused, 3 reset or
    closed by the peer, 4 any other OS error, 5 an answer that is not HTTP."""
    if isinstance(exc, (socket.timeout, TimeoutError)):
        return 1
    if isinstance(exc, ConnectionRefusedError):
        return 2
    if isinstance(exc, (ConnectionResetError, ConnectionAbortedError, BrokenPipeError)):
        return 3     # http.client.RemoteDisconnected among them
    return 4 if isinstance(exc, OSError) else 5


def ready_facts(attempts=0, answered=0, last_status=-1, last_error=0, waited_ms=0, vm_running=1):
    """How a microVM source's wait for its ready page went: the requests it made, how
    many of them were answered (with a status other than 200), the last answer's status
    (-1: none), the last failed request's error (request_error; 0: none), the ms it
    waited and whether the microVM still ran at its end."""
    return {"attempts": attempts, "answered": answered, "last_status": last_status, "last_error": last_error,
            "waited_ms": waited_ms, "vm_running": vm_running}


class NotReady(RuntimeError):
    """A microVM that ended, or did not answer its ready page, before its deadline;
    wait: how the wait went (ready_facts' keys)."""

    def __init__(self, msg, wait):
        super().__init__(msg)
        self.wait = wait


def http_client():
    """The client of every request stage B makes to an application, the longest answered
    request kept (LONGEST)."""
    client = session_http.Client(mf.BASE_URL, timeout=REQUEST_S)
    request = client.request

    def timed(*args, **kwargs):
        r = request(*args, **kwargs)
        longest("step_ms", r[3])
        return r
    client.request = timed
    return client


class SessionFailed(Exception):
    """A request of a session got no answer, or a broken one: facts (the step's letter,
    request_error's number, the milliseconds the step waited, the steps answered before
    it) and answers, (letter, status, milliseconds) of each of those steps."""

    def __init__(self, facts, answers):
        super().__init__("a session's request failed")
        self.facts, self.answers = facts, answers


class Traced:
    """A client as run_session uses it, which keeps each answered step's letter, status
    and time, the step under way and when each step began (starts: letter to
    time.monotonic()): between is run_session's. The cookies are the client's."""

    def __init__(self, client):
        self.client, self.letter, self.t0, self.answers, self.starts = client, None, None, [], {}

    @property
    def origin(self):
        return self.client.origin

    @property
    def cookies(self):
        return self.client.cookies

    @cookies.setter
    def cookies(self, value):
        self.client.cookies = value

    def between(self, letter, phase):
        if phase == "before":
            self.letter, self.t0 = letter, time.monotonic()
            self.starts[letter] = self.t0

    def request(self, method, path, body=None, headers=None):
        r = self.client.request(method, path, body, headers)
        self.answers.append((self.letter, r[0], round(r[3])))
        return r

    def failed(self, exc):
        """The SessionFailed of exc, raised by the step under way."""
        waited = round((time.monotonic() - self.t0) * 1000) if self.t0 is not None else -1
        return SessionFailed({"step": self.letter or "A", "error": request_error(exc), "waited_ms": waited,
                              "answered": len(self.answers)}, list(self.answers))


def running(server):
    """Whether a server runs: one of stage B's by its alive(), a source's mf.Server by its
    process."""
    if server is None:
        return False
    if hasattr(server, "alive"):
        return bool(server.alive())
    proc = getattr(server, "proc", None)
    return proc is not None and proc.poll() is None


def probe_host(server):
    """Where a server kind's database answers from its namespace: in fc_both's microVM,
    at the namespace's end of fc's link, or on loopback."""
    return FC_GUEST if server == "fc_both" else FC_HOST if server == "fc" else "127.0.0.1"


SSL_REQUEST = struct.pack("!ii", 8, 80877103)
# probe_db's record when it could not run (probe_read 0).
PROBE_UNREAD = {"probe_read": 0, "probe_connected": 0, "probe_answered": 0, "probe_ms": -1, "probe_error": 0,
                "probe_db_answered": 0, "probe_db_ms": -1, "probe_db_error": 0}
# probe_db_error's number for a database that answered with an error (E: starting up,
# too many clients, a login refused...), beside request_error's.
PROBE_DB_REFUSED = 6
PROBE_QUERY = b"SELECT 1\0"


def startup_message(user, database):
    """A startup message (protocol 3.0) for user and database; a renaming forwarder
    renames the database."""
    body = b"user\0" + user.encode() + b"\0database\0" + database.encode() + b"\0\0"
    return struct.pack("!ii", 8 + len(body), 196608) + body


def scram_client_final(password, client_first_bare, server_first, client_final_without_proof):
    """SCRAM-SHA-256's client proof and the server signature it expects (RFC 5802 and
    7677), both base64, for an ASCII password."""
    attrs = dict(a.split("=", 1) for a in server_first.split(","))
    salted = hashlib.pbkdf2_hmac("sha256", password.encode(), base64.b64decode(attrs["s"]), int(attrs["i"]))
    client_key = hmac.new(salted, b"Client Key", "sha256").digest()
    auth = ",".join((client_first_bare, server_first, client_final_without_proof)).encode()
    signature = hmac.new(hashlib.sha256(client_key).digest(), auth, "sha256").digest()
    proof = bytes(a ^ b for a, b in zip(client_key, signature))
    server_sig = hmac.new(hmac.new(salted, b"Server Key", "sha256").digest(), auth, "sha256").digest()
    return base64.b64encode(proof).decode(), base64.b64encode(server_sig).decode()


class ProbeRefused(Exception):
    """The database's server answered probe_db with an error (E)."""


class ProbeUnexpected(Exception):
    """What probe_db read is not what a database's server answers at that point."""


def _probe_recv(s, n, deadline):
    """n bytes from s, by deadline (time.monotonic())."""
    data = b""
    while len(data) < n:
        left = deadline - time.monotonic()
        if left <= 0:
            raise socket.timeout("timed out")
        s.settimeout(left)
        chunk = s.recv(n - len(data))
        if not chunk:
            raise ConnectionResetError("the database's side closed the connection")
        data += chunk
    return data


def _probe_message(s, deadline):
    """The next message from the database's server as (type, body); an error raises
    ProbeRefused."""
    head = _probe_recv(s, 5, deadline)
    n = struct.unpack("!i", head[1:])[0]
    if not 4 <= n <= 1 << 20:
        raise ProbeUnexpected(f"a message of {n} bytes")
    body = _probe_recv(s, n - 4, deadline)
    if head[:1] == b"E":
        raise ProbeRefused()
    return head[:1], body


def _probe_send(s, kind, body):
    s.sendall(kind + struct.pack("!i", 4 + len(body)) + body)


def _probe_sign_in(s, user, password, deadline):
    """Authentication as the server asks for it (none, a cleartext or md5 password, or
    SCRAM-SHA-256, whose server signature is checked), to its ready for a query."""
    while True:
        kind, body = _probe_message(s, deadline)
        if kind == b"Z":
            return
        if kind in (b"S", b"K", b"N"):   # parameters, the key to cancel with, a notice
            continue
        if kind != b"R" or len(body) < 4:
            raise ProbeUnexpected(f"a {kind!r} while signing in")
        code = struct.unpack("!i", body[:4])[0]
        if code == 0:
            continue
        if code == 3:
            _probe_send(s, b"p", password.encode() + b"\0")
        elif code == 5:
            inner = hashlib.md5((password + user).encode()).hexdigest().encode()
            _probe_send(s, b"p", b"md5" + hashlib.md5(inner + body[4:8]).hexdigest().encode() + b"\0")
        elif code == 10 and b"SCRAM-SHA-256" in body[4:].split(b"\0"):
            nonce = base64.b64encode(os.urandom(18)).decode()
            first_bare = f"n=,r={nonce}"
            first = ("n,," + first_bare).encode()
            _probe_send(s, b"p", b"SCRAM-SHA-256\0" + struct.pack("!i", len(first)) + first)
            kind, body = _probe_message(s, deadline)
            if kind != b"R" or struct.unpack("!i", body[:4])[0] != 11:
                raise ProbeUnexpected("no SCRAM challenge")
            server_first = body[4:].decode()
            combined = dict(a.split("=", 1) for a in server_first.split(","))["r"]
            if not combined.startswith(nonce):
                raise ProbeUnexpected("a SCRAM nonce that is not the client's")
            final = f"c=biws,r={combined}"
            proof, server_sig = scram_client_final(password, first_bare, server_first, final)
            _probe_send(s, b"p", f"{final},p={proof}".encode())
            kind, body = _probe_message(s, deadline)
            if kind != b"R" or struct.unpack("!i", body[:4])[0] != 12 or body[4:].decode() != f"v={server_sig}":
                raise ProbeUnexpected("a SCRAM server signature that does not check")
        else:
            raise ProbeUnexpected(f"authentication {code}")


def _probe_query(s, deadline):
    """PROBE_QUERY sent and answered in full: a row, its completion and the server
    ready again."""
    _probe_send(s, b"Q", PROBE_QUERY)
    seen = set()
    while True:
        kind, _ = _probe_message(s, deadline)
        if kind == b"Z":
            break
        seen.add(kind)
    if not {b"D", b"C"} <= seen:
        raise ProbeUnexpected("a query answered without its row")
    _probe_send(s, b"X", b"")


def probe_db(host, login, port=mf.PGPORT, wait_s=PROBE_S):
    """A fresh connection to a database's address from the calling thread's namespace,
    within wait_s (probe_read 1). probe_: whether it connected, whether what listens
    answered PostgreSQL's SSL request (one byte, N or S; a renaming forwarder answers it
    itself), the milliseconds to that answer (-1 without one) and request_error's number
    for a failure (0 for none). probe_db_: after an N, whether the database's server
    completed a query: signed in as login (user, password, database), answered
    PROBE_QUERY with its row and was ready again (1; -1 after an S, which a startup
    message cannot follow unencrypted); its milliseconds to that, and its failure the
    same way, PROBE_DB_REFUSED for an error answer (a server starting up, out of
    connections, or refusing the login answered, but not a query), 5 for anything else
    a server does not answer."""
    out = {**PROBE_UNREAD, "probe_read": 1}
    user, password, database = login
    t0 = time.monotonic()
    step = "probe"
    try:
        with socket.create_connection((host, port), timeout=wait_s) as s:
            out["probe_connected"] = 1
            s.settimeout(max(0.1, wait_s - (time.monotonic() - t0)))
            s.sendall(SSL_REQUEST)
            answer = s.recv(1)
            if answer not in (b"N", b"S"):
                out["probe_error"] = 3 if not answer else 5
                return out
            out.update(probe_answered=1, probe_ms=round((time.monotonic() - t0) * 1000))
            if answer == b"S":
                out["probe_db_answered"] = -1
                return out
            step = "probe_db"
            s.settimeout(max(0.1, wait_s - (time.monotonic() - t0)))
            s.sendall(startup_message(user, database))
            _probe_sign_in(s, user, password, t0 + wait_s)
            _probe_query(s, t0 + wait_s)
    except ProbeRefused:
        out["probe_db_error"] = PROBE_DB_REFUSED
        return out
    except REQUEST_ERRORS as e:
        out[f"{step}_error"] = request_error(e)
        return out
    except (ProbeUnexpected, ValueError, KeyError, IndexError, struct.error):
        out["probe_db_error"] = 5
        return out
    out.update(probe_db_answered=1, probe_db_ms=round((time.monotonic() - t0) * 1000))
    return out


DB_ACTIVITY = ("db_backends", "db_active", "db_idle", "db_idle_in_transaction", "db_active_waiting", "db_sessions")
DB_UNREAD = {"db_read": 0, **{k: -1 for k in DB_ACTIVITY}}


def db_activity(pg):
    """The client backends on pg's database as counts (all, active, idle, idle in a
    transaction, active and waiting) and the sessions its server accepted for it since its
    statistics began (pg_stat_database); db_read is 0 when it could not be read."""
    out = dict(DB_UNREAD)
    db = getattr(pg, "db", mf.DB)
    try:
        rows = pg.rows("SELECT count(*), count(*) FILTER (WHERE state = 'active'), count(*) FILTER (WHERE state = 'idle'), "
                       "count(*) FILTER (WHERE state LIKE 'idle in transaction%'), "
                       "count(*) FILTER (WHERE state = 'active' AND wait_event IS NOT NULL), "
                       f"(SELECT coalesce(sum(sessions), -1) FROM pg_stat_database WHERE datname = '{db}') "
                       f"FROM pg_stat_activity WHERE datname = '{db}' AND backend_type = 'client backend'",
                       db="postgres")
        values = [int(v) for v in rows[0]]
    except Exception:  # noqa: BLE001 - a record of what could be read, never the run's verdict
        return out
    if len(values) != len(DB_ACTIVITY):
        return out
    return {"db_read": 1, **dict(zip(DB_ACTIVITY, values))}


def bounded(pg):
    """pg's database as failure_state reads it, each query ended after PROBE_S: the
    source's server (mf.Pg) through its socket."""
    if isinstance(pg, PgAt):
        return PgAt(pg.sock, pg.db, pg.ns, timeout=PROBE_S)
    if isinstance(pg, NeonPg):
        return NeonPg(pg.port, pg.db, timeout=PROBE_S)
    return PgAt(mf.SOCK, mf.DB, timeout=PROBE_S)


def state_counts(text, prefix):
    """procstate's last line in text as {prefix + key: count}, with prefix + "read" 1, or
    every count -1 and read 0 when text holds none."""
    got = procstate.parse_state_line(text or "")
    return {f"{prefix}read": int(got is not None),
            **{f"{prefix}{k}": (got[k] if got else -1) for k in procstate.STATE_KEYS}}


STATE_UNREAD = state_counts("", "namespace_")
GUEST_AGAIN_S = 2.0          # the second read of a microVM's console, after the first
PROCSTATE_AGAIN_S = 2        # procstate --once's second read, after its first
FC_THREAD_STATES = {"R": "running", "S": "sleeping", "D": "disk_wait"}
FC_UNREAD = {"fc_ticks": -1, "fc_majflt": -1,
             **{f"fc_threads_{s}": -1 for s in (*FC_THREAD_STATES.values(), "other")}}
GUEST_UNREAD = {**state_counts("", "guest_"), "guest_lines": -1, "guest_seq": -1, "guest_age_ms": -1,
                "guest_advanced": -1, "guest_ticks_first": -1, "guest_ticks_second": -1, **FC_UNREAD}
VM_UNREAD = {"vm_load1_x100": -1, "vm_memavailable_mib": -1}


def vm_state(proc="/proc"):
    """This VM as the host of the sources, copies and microVMs: its load over the last
    minute, times 100 (vm_load1_x100), and its available memory (vm_memavailable_mib)."""
    with open(f"{proc}/loadavg") as f:
        load = round(float(f.read().split()[0]) * 100)
    return {"vm_load1_x100": load, "vm_memavailable_mib": meminfo_available(f"{proc}/meminfo") // 2**20}


def fc_read(pid, proc="/proc"):
    """Firecracker process pid as this VM sees it: (its user and system ticks, its major
    faults, its threads' state letters)."""
    with open(f"{proc}/{pid}/stat") as f:
        rest = f.read().rsplit(")", 1)[1].split()
    # After the command: state (field 3), ..., majflt (12), ..., utime (14), stime (15).
    ticks, majflt = int(rest[11]) + int(rest[12]), int(rest[9])
    states = []
    for t in sorted(os.listdir(f"{proc}/{pid}/task")):
        with contextlib.suppress(OSError, IndexError), open(f"{proc}/{pid}/task/{t}/stat") as f:
            states.append(f.read().rsplit(")", 1)[1].split()[0])
    return ticks, majflt, states


def fc_counts(first, second):
    """FC_UNREAD's keys from two fc_read reads (None: unread): the ticks and major faults
    between them, and the threads by state at the second."""
    if first is None or second is None:
        return dict(FC_UNREAD)
    out = {"fc_ticks": second[0] - first[0], "fc_majflt": second[1] - first[1],
           **{f"fc_threads_{s}": 0 for s in (*FC_THREAD_STATES.values(), "other")}}
    for letter in second[2]:
        out[f"fc_threads_{FC_THREAD_STATES.get(letter, 'other')}"] += 1
    return out


PROC_MEMORY_UNREAD = {"minflt": -1, "majflt": -1, "hwm_kib": -1, "rss_kib": -1, "hugetlb_kib": -1,
                      "page_kib": -1}


def proc_memory(pid, proc="/proc"):
    """Process pid's faults and memory (PROC_MEMORY_UNREAD's keys, -1 for what could not
    be read): its minor and major faults so far, all its threads' (stat); its peak and
    present resident memory and its huge pages of hugetlbfs, which the resident counts
    leave out (status); and the largest page size the kernel maps any of its memory with
    (smaps), 2048 for memory on 2 MiB huge pages."""
    out = dict(PROC_MEMORY_UNREAD)
    if not pid:
        return out
    with contextlib.suppress(OSError, IndexError, ValueError):
        with open(f"{proc}/{pid}/stat") as f:
            rest = f.read().rsplit(")", 1)[1].split()
        # After the command: minflt (field 10) and majflt (12).
        out["minflt"], out["majflt"] = int(rest[7]), int(rest[9])
    with contextlib.suppress(OSError, IndexError, ValueError):
        with open(f"{proc}/{pid}/status") as f:
            for line in f:
                name, _, value = line.partition(":")
                key = {"VmHWM": "hwm_kib", "VmRSS": "rss_kib", "HugetlbPages": "hugetlb_kib"}.get(name)
                if key:
                    out[key] = int(value.split()[0])
    with contextlib.suppress(OSError, IndexError, ValueError):
        with open(f"{proc}/{pid}/smaps") as f:
            sizes = [int(line.split()[1]) for line in f if line.startswith("KernelPageSize:")]
        out["page_kib"] = max(sizes) if sizes else -1
    return out


def read_console(console):
    """The console's text and the milliseconds since it was last written (-1: unread)."""
    try:
        with open(console, errors="replace") as f:
            text = f.read()
        return text, round((time.time() - os.stat(console).st_mtime) * 1000)
    except OSError:
        return "", -1


# ---------------------------------------------------------------- the boot diagnostic's records

def diag_plan(rng, arms=DIAG_ARMS, repeats=DIAG_REPEATS):
    """The boot diagnostic's boots as (arm index, repeat from 1): each arm repeats times,
    in an order rng shuffles, so that no arm always boots first, or after the same one."""
    plan = [(a, r) for a in range(len(arms)) for r in range(1, repeats + 1)]
    rng.shuffle(plan)
    return plan


# ---------------------------------------------------------------- the restore diagnostic's records

def rdiag_plan(rng, arms=RDIAG_ARMS, repeats=RDIAG_REPEATS, copies=RDIAG_COPIES):
    """The restore diagnostic's copies as (arm index, repeat from 1, copy of the repeat
    from 1): every arm repeats times copies copies, all in one order rng shuffles, so
    that no arm always restores first, or after the same one."""
    plan = [(a, r, k) for a in range(len(arms)) for r in range(1, repeats + 1) for k in range(1, copies + 1)]
    rng.shuffle(plan)
    return plan


def mib_2m(mib):
    """mib rounded up to whole 2 MiB pages, which Firecracker needs on huge pages."""
    return -(-mib // 2) * 2


def rdiag_pool_pages(mem_mib, page_kib=HUGE_PAGE_KIB):
    """The huge pages the restore diagnostic reserves for a guest memory of mem_mib: the
    huge source's and one copy's, as one copy is alive at a time."""
    return 2 * (mib_2m(mem_mib) * 1024 // page_kib)


def copy_bound_mib(mem_mib, max_kib, margin):
    """A measured copy's bound in the pool, in MiB, for a source of mem_mib: margin times
    max_kib (the most hugetlb memory a copy of its server was seen to take), rounded up to
    whole 2 MiB pages and never more than the source's memory, rounded so; that memory
    when max_kib is None (nothing measured yet), which no copy can exceed."""
    whole = mib_2m(mem_mib)
    if max_kib is None:
        return whole
    return min(whole, mib_2m(-(-round(max_kib * margin) // 1024)))


def pool_pages(mem_mib, copies, bound_mib, page_kib=HUGE_PAGE_KIB):
    """The huge pages a measured source of mem_mib reserves: its own, rounded up to whole
    pages, and copies live copies of bound_mib each (copy_bound_mib)."""
    return (mib_2m(mem_mib) + copies * bound_mib) * 1024 // page_kib


def copy_pool_facts(hugetlb_kib, bound_kib, fc_rc, handler_rc, pool):
    """Whether a measured copy stayed within the pool, read as it is removed: ok when its
    Firecracker and its handler still run (their returncodes None) and Firecracker's
    hugetlb memory was read and is within bound_kib. A copy the pool could not serve
    ends with its handler: the handler's UFFDIO_COPY fails (ENOMEM), it panics
    (handler_exit 101) and its panic hook kills its Firecracker (fc_signal 9). A page
    Firecracker faults in itself, on memory mapped without reserve, is SIGBUS
    (fc_signal 7), and a KVM fault that fails is an exit of its own (fc_exit). pool is
    the pool's state then (pool_state); a killed copy's pages are back in it by that
    time, so its pool_free is not 0 after such an end."""
    def ended(rc):
        return {"running": int(rc is None), "signal": -rc if rc is not None and rc < 0 else 0,
                "exit": rc if rc is not None and rc >= 0 else -1}
    ok = fc_rc is None and handler_rc is None and 0 <= hugetlb_kib <= bound_kib
    return ok, {"hugetlb_kib": hugetlb_kib, "bound_kib": bound_kib, **prefixed("fc_", ended(fc_rc)),
                **prefixed("handler_", ended(handler_rc)), **pool}


def rdiag_load(arm, cdir, sock):
    """Firecracker's snapshot/load call for a copy of arm (an index of RDIAG_ARMS) in
    folder cdir: its memory from the copy's file (File) or from the handler listening on
    sock (Uffd), resumed at once, with the arm's huge_pages override if it has one."""
    _, _, backend, override = RDIAG_ARMS[arm]
    body = {"snapshot_path": f"{cdir}/vm.state", "resume_vm": True,
            "mem_backend": {"backend_type": backend, "backend_path": sock if backend == "Uffd" else f"{cdir}/vm.mem"}}
    if override:
        body["huge_pages"] = override
    return body


def uffd_ready(handler=UFFD_HANDLER, proc="/proc"):
    """Whether this VM can serve a Uffd restore: its kernel has userfaultfd (uffd_kernel,
    by the setting only such a kernel has) and the handler is there with the sha256
    run.sh copied beside it (uffd_handler)."""
    kernel = os.path.exists(f"{proc}/sys/vm/unprivileged_userfaultfd")
    ok = False
    with contextlib.suppress(OSError):
        with open(f"{handler}.sha256") as f:
            want = f.read().split()[0]
        with open(handler, "rb") as f:
            ok = os.access(handler, os.X_OK) and hashlib.sha256(f.read()).hexdigest() == want
    return {"uffd_kernel": int(kernel), "uffd_handler": int(ok)}


# Why a source of the restore diagnostic did not run: 1 its huge pages could not be
# reserved, 2 it was not ready and signed in (the private notes have why).
SOURCE_ERRORS = {"huge_pages_short": 1, "not_ready": 2}
# Why a copy of the restore diagnostic was not restored: 1 its source does not run, 2 this
# VM cannot serve a Uffd restore (uffd_ready), 3 its source no longer kept the session, 4
# the snapshot failed, 5 the handler, Firecracker or the load failed.
RESTORE_ERRORS = {"source_unavailable": 1, "uffd_unavailable": 2, "session_lost": 3, "snapshot_failed": 4,
                  "restore_failed": 5}
RDIAG_TIMES = ("capture_ms", "paused_ms", "files_ms", "restore_ms", "server_ms", "page_ms", "first_response_ms")


def prefixed(prefix, facts):
    return {f"{prefix}{k}": v for k, v in facts.items()}


def rdiag_source_facts(ready_ms=-1, fc=None, huge_needed=0, huge_reserved=0, huge_size_kib=-1, pool_used=-1,
                       source_error=0):
    """One source of the restore diagnostic as numbers only, every key always there (-1
    for what was not read): whether it runs (source_error 0) or why not (SOURCE_ERRORS);
    the ms from its Firecracker's start to its ready page; its Firecracker's faults and
    memory once signed in (proc_memory, fc_...), fc_hugetlb_kib and fc_page_kib 2048
    showing a guest on huge pages; for the huge source, the pages it needs with a copy, those
    the pool held, their size in KiB, and how many of them were in use once it signed in."""
    return {"running": int(source_error == 0), "source_error": source_error, "ready_ms": ready_ms,
            **prefixed("fc_", fc or PROC_MEMORY_UNREAD), "huge_needed": huge_needed,
            "huge_reserved": huge_reserved, "huge_size_kib": huge_size_kib, "pool_used": pool_used}


def rdiag_copy_facts(timings=None, res=None, fc=None, handler=None, text="", steal=(), mem=(), image_bytes=-1,
                     restore_error=0):
    """One copy of the restore diagnostic as numbers only, every key always there (-1 for
    what was not read): whether it was restored (restore_error 0) or why not
    (RESTORE_ERRORS); whether it answered the signed-in page and kept the session from
    before its snapshot (wait_page's res); its times (RDIAG_TIMES, from the pause of the
    source but restore_ms and server_ms, from the restore's start); its snapshot's bytes;
    its Firecracker's and, for a Uffd copy, the handler's faults and memory when the page
    came (proc_memory); the guest's steal on the copy's console (guest_steal); and this
    VM's steal median and reads, and its lowest available memory, over the copy (VmSampler)."""
    res = res or {}
    return {"restored": int(restore_error == 0), "restore_error": restore_error,
            "answered": int(bool(res.get("answered"))), "session_kept": res.get("kept", 0),
            "not_ok_responses": res.get("not_ok", -1), **{k: -1 for k in RDIAG_TIMES}, **(timings or {}),
            "image_bytes": image_bytes, **prefixed("fc_", fc or PROC_MEMORY_UNREAD),
            **prefixed("handler_", handler or PROC_MEMORY_UNREAD), **guest_steal(text),
            "vm_steal_median": median_or_unread(list(steal)), "vm_steal_reads": len(steal),
            "vm_memavailable_low_mib": min(mem) if mem else -1}


STAMPED = re.compile(r"^\[ *(\d+\.\d+)\] (.*)$")
# (key, what the guest kernel's line says, whether the first or the last such line counts)
MILESTONES = (("smp_ms", re.compile(r"smp: Brought up "), "first"),
              ("clocksource_ms", re.compile(r"clocksource: Switched to clocksource "), "first"),
              ("init_ms", re.compile(r"Run \S+ as init process"), "first"),
              ("last_mount_ms", re.compile(r"EXT4-fs \(vd[b-z]\): mounted "), "last"))
KERNEL_MEMORY = re.compile(r"Memory: (\d+)K/(\d+)K available")


def boot_milestones(text):
    """A microVM's boot as its guest kernel stamps it on the console: the guest's ms to its
    first "smp: Brought up" line (its CPUs started), its first clocksource switch, its
    first "as init process" line and its last ext4 mount of a drive other than the root
    (the configuration's, the application's or the database's), each -1 when absent; how
    many such mounts it reported (guest_mounts); and the memory its kernel reports
    available and in all (KiB, -1 when absent)."""
    out = {key: -1 for key, _, _ in MILESTONES}
    out.update(guest_mounts=0, guest_mem_available_kib=-1, guest_mem_total_kib=-1)
    for line in (text or "").splitlines():
        m = STAMPED.match(line.strip("\r"))
        if not m:
            continue
        ms, rest = round(float(m.group(1)) * 1000), m.group(2)
        for key, pattern, which in MILESTONES:
            if pattern.search(rest) and (which == "last" or out[key] < 0):
                out[key] = ms
                if key == "last_mount_ms":
                    out["guest_mounts"] += 1
        mem = KERNEL_MEMORY.search(rest)
        if mem and out["guest_mem_total_kib"] < 0:
            out["guest_mem_available_kib"], out["guest_mem_total_kib"] = int(mem.group(1)), int(mem.group(2))
    return out


def median_or_unread(values):
    """The lower median of values, or -1 with none."""
    return statistics.median_low(values) if values else -1


def guest_steal(text):
    """The guest's steal ticks on a microVM's console, one count per procstate line
    (fc-init.sh's loop, every 2 s, in a quick run): their median (-1 with none) and how
    many lines had one."""
    steal = []
    for line in (text or "").splitlines():
        got = procstate.parse_state_line(line)
        if got is not None and got["cpu_steal"] >= 0:
            steal.append(got["cpu_steal"])
    return {"guest_steal_median": median_or_unread(steal), "guest_steal_lines": len(steal)}


class VmSampler:
    """This VM while a boot of the diagnostic waits, read every DIAG_SAMPLE_S by a thread
    of its own: the steal ticks the machine under it took from all its CPUs since the
    read before (steal), and its available memory in MiB (mem)."""

    def __init__(self, every=DIAG_SAMPLE_S, proc="/proc"):
        self.every, self.proc = every, proc
        self.steal, self.mem = [], []
        self.before = None
        self.done = threading.Event()
        self.thread = threading.Thread(target=self.loop, daemon=True)

    def read(self):
        now = procstate.read_cpu(f"{self.proc}/stat")
        got = procstate.cpu_counts(now, self.before)["cpu_steal"]
        if got >= 0:
            self.steal.append(got)
        self.before = now
        with contextlib.suppress(OSError, RuntimeError, ValueError):
            self.mem.append(meminfo_available(f"{self.proc}/meminfo") // 2**20)

    def loop(self):
        while not self.done.wait(self.every):
            self.read()

    def start(self):
        self.before = procstate.read_cpu(f"{self.proc}/stat")
        self.thread.start()
        return self

    def stop(self):
        self.done.set()
        if self.thread.is_alive():
            self.thread.join()


def meminfo_value(key, path="/proc/meminfo"):
    """key's number in path (/proc/meminfo's form), or -1 when it has none."""
    with contextlib.suppress(OSError, ValueError, IndexError):
        with open(path) as f:
            for line in f:
                name, _, rest = line.partition(":")
                if name == key:
                    return int(rest.split()[0])
    return -1


def huge_pool(pages, proc="/proc"):
    """Sets this VM's pool of huge pages of the default size to pages, compacting its
    memory first when pages is more than none, and returns how many the pool then holds
    (-1 unread). The kernel gives fewer than asked when it cannot find them."""
    if pages:
        with contextlib.suppress(OSError), open(f"{proc}/sys/vm/compact_memory", "w") as f:
            f.write("1")
    with contextlib.suppress(OSError), open(f"{proc}/sys/vm/nr_hugepages", "w") as f:
        f.write(str(pages))
    return meminfo_value("HugePages_Total", f"{proc}/meminfo")


def drop_caches(proc="/proc"):
    """Writes this VM's dirty pages out and drops its clean page cache, dentries and inodes
    (drop_caches 3), so that the memory they held can be compacted into huge pages.
    Returns whether the drop was written."""
    os.sync()
    try:
        with open(f"{proc}/sys/vm/drop_caches", "w") as f:
            f.write("3")
    except OSError:
        return False
    return True


def fill_pool(pages, tries=POOL_TRIES, proc="/proc"):
    """A measured source's pool of `pages` huge pages: before each try, the caches dropped
    (drop_caches), then the memory compacted and the pool set (huge_pool), tried again up
    to tries times while the pool holds fewer. Returns what huge_pool_reserved records:
    the pages held (reserved), the tries made, whether every drop was written
    (cache_dropped) and this VM's available memory before the first (memavailable_mib,
    -1 unread)."""
    facts = {"reserved": -1, "tries": 0, "cache_dropped": 1, "memavailable_mib": -1}
    with contextlib.suppress(OSError, RuntimeError, ValueError, IndexError):
        facts["memavailable_mib"] = meminfo_available(f"{proc}/meminfo") // 2**20
    while facts["tries"] < tries and facts["reserved"] < pages:
        facts["tries"] += 1
        facts["cache_dropped"] &= int(drop_caches(proc))
        facts["reserved"] = huge_pool(pages, proc)
    return facts


POOL_STATE_UNREAD = {"pool_total": -1, "pool_free": -1, "pool_rsvd": -1, "pool_surp": -1,
                     "source_hugetlb_kib": -1, "copies_hugetlb_kib": -1, "handler_hugetlb_kib": -1,
                     "others_hugetlb_kib": -1, "others_postgres_kib": -1, "shared_counted_twice_kib": -1,
                     "unexplained_kib": -1, "unexplained_distinct_kib": -1}
SMAPS_HEADER = re.compile(r"[0-9a-f]+-[0-9a-f]+$")


def hugetlb_maps(pid, proc="/proc"):
    """Process pid's hugetlb memory as its smaps has it: (its Private_Hugetlb KiB, {mapping:
    its Shared_Hugetlb KiB}, {its hugetlb mappings}), a mapping named by its device and
    inode, which every process that maps it shares (by pid and address when it has no
    inode); the last set has every mapping smaps flags as hugetlb (VmFlags ht), whether
    or not a page of it is in yet. None when smaps cannot be read."""
    try:
        with open(f"{proc}/{pid}/smaps") as f:
            text = f.read()
    except OSError:
        return None
    private, shared, areas, key = 0, {}, set(), None
    for line in text.splitlines():
        parts = line.split()
        if not parts:
            continue
        if SMAPS_HEADER.match(parts[0]):
            dev, inode = (parts[3], parts[4]) if len(parts) >= 5 else ("", "0")
            key = (dev, inode) if inode != "0" else (pid, parts[0])
        elif parts[0] == "Private_Hugetlb:" and len(parts) >= 2 and parts[1].isdigit():
            private += int(parts[1])
        elif parts[0] == "Shared_Hugetlb:" and len(parts) >= 2 and parts[1].isdigit() and int(parts[1]):
            shared[key] = shared.get(key, 0) + int(parts[1])
        elif parts[0] == "VmFlags:" and "ht" in parts[1:]:
            areas.add(key)
    return private, shared, areas


def distinct_kib(maps):
    """The hugetlb KiB processes' maps (hugetlb_maps) hold, each mapping counted once."""
    private, once = 0, {}
    for m in maps:
        private += m[0]
        for key, kib in m[1].items():
            once[key] = max(once.get(key, 0), kib)
    return private + sum(once.values())


def db_hugetlb_facts(setting, server_expected, proc="/proc"):
    """Whether no database server in this VM holds hugetlb memory (db_no_hugetlb): every
    PostgreSQL process's (postgres_processes, a Neon compute's among them), the KiB they
    hold, each mapping counted once (postgres_hugetlb_kib), and their hugetlb mappings,
    each counted once and with or without a page in (postgres_hugetlb_areas). Every server
    stage B starts has huge_pages off (README.md, Database conditions), so it passes only
    with both 0 and with setting, the huge_pages_setting of the server just read, 0 (off):
    the setting is what covers fc_both's server, whose processes are in its microVM, not
    this VM. With server_expected (every server but fc_both's) it fails on no PostgreSQL
    process, as a listing that found none says nothing of a server that runs.
    postgres_unread counts those whose smaps could not be read (a backend that ended
    meanwhile), which the check records and does not fail on unless they are more than
    half of them: then too little was read to say none holds any."""
    maps, unread = [], 0
    with contextlib.suppress(OSError):
        for d in os.listdir(proc):
            if d.isdigit() and proc_comm(int(d), proc) == "postgres":
                m = hugetlb_maps(int(d), proc)
                if m is None:
                    unread += 1
                else:
                    maps.append(m)
    facts = {"postgres_processes": len(maps) + unread, "postgres_unread": unread,
             "postgres_hugetlb_kib": distinct_kib(maps), "postgres_hugetlb_areas": len(set().union(*(m[2] for m in maps))),
             "huge_pages_setting": setting, "server_expected": int(server_expected)}
    ok = facts["postgres_hugetlb_kib"] == 0 and facts["postgres_hugetlb_areas"] == 0 \
        and 2 * unread <= facts["postgres_processes"] and setting == 0 \
        and (facts["postgres_processes"] > 0 or not server_expected)
    return ok, facts


def proc_comm(pid, proc="/proc"):
    with contextlib.suppress(OSError), open(f"{proc}/{pid}/comm") as f:
        return f.read().strip()
    return ""


def pool_state(source_pid, copy_pids, handler_pids=(), proc="/proc"):
    """This VM's pool of huge pages and who holds it: its HugePages_Total, _Free, _Rsvd and
    _Surp (pool_total, pool_free, pool_rsvd, pool_surp); the hugetlb KiB each process
    maps (its smaps' Private_ and Shared_Hugetlb, hugetlb_maps) of the source's Firecracker
    (source_pid, 0 with none), of the live copies' (copy_pids), of their uffd handlers
    (handler_pids) and of every other process (others_, of which others_postgres_ by
    PostgreSQL's processes); shared_counted_twice_kib, what those sums count more than
    once because more than one process maps it; unexplained_kib, the pages in use (total
    less free) that the source, the copies and the others do not hold, a handler's
    counted as shared with its copy; and unexplained_distinct_kib, the pages in use that
    no process maps, each mapping counted once. -1 for what could not be read, and for
    either unexplained when any of it is."""
    out = dict(POOL_STATE_UNREAD)
    out.update({f"pool_{k.lower()}": meminfo_value(f"HugePages_{k}", f"{proc}/meminfo")
                for k in ("Total", "Free", "Rsvd", "Surp")})
    size = meminfo_value("Hugepagesize", f"{proc}/meminfo")
    maps = {}
    with contextlib.suppress(OSError):
        for d in os.listdir(proc):
            if d.isdigit():
                m = hugetlb_maps(int(d), proc)
                if m is not None:
                    maps[int(d)] = m
    held = {p: m[0] + sum(m[1].values()) for p, m in maps.items()}
    copies, handlers = [p for p in copy_pids if p], [p for p in handler_pids if p]

    def total(pids):
        return -1 if any(p not in held for p in pids) else sum(held[p] for p in pids)
    out["source_hugetlb_kib"] = held.get(source_pid, -1) if source_pid else 0
    out["copies_hugetlb_kib"], out["handler_hugetlb_kib"] = total(copies), total(handlers)
    named = {source_pid, *copies, *handlers}
    others = {p: v for p, v in held.items() if p not in named}
    out["others_hugetlb_kib"] = sum(others.values())
    out["others_postgres_kib"] = sum(v for p, v in others.items() if v and proc_comm(p, proc) == "postgres")
    distinct = distinct_kib(maps.values())
    out["shared_counted_twice_kib"] = sum(held.values()) - distinct
    parts = (out["pool_total"], out["pool_free"], size, out["source_hugetlb_kib"], out["copies_hugetlb_kib"],
             out["handler_hugetlb_kib"])
    if min(parts) >= 0:
        used = (out["pool_total"] - out["pool_free"]) * size
        out["unexplained_kib"] = used - out["source_hugetlb_kib"] - out["copies_hugetlb_kib"] - out["others_hugetlb_kib"]
        out["unexplained_distinct_kib"] = used - distinct
    return out


# Why a boot of the diagnostic did not start: 1 its huge pages could not be reserved,
# 2 a step up to Firecracker's start failed (the private notes have its traceback).
BOOT_ERRORS = {"huge_pages_short": 1, "start_failed": 2}


def diag_facts(text="", ready_ms=-1, wait=None, steal=(), mem=(), mem_start=-1, fc_first=None, fc_last=None,
               huge_needed=0, huge_reserved=0, huge_size_kib=-1, boot_error=0):
    """One boot of the diagnostic as numbers only, every key always there (-1 for what
    was not read): whether it booted (boot_error 0) or why not (BOOT_ERRORS); whether the
    ready page answered within DIAG_READY_S and how many ms after the start; how the wait
    went (ready_facts); the console's milestones (boot_milestones) and guest steal
    (guest_steal); this VM's steal median and reads over the boot and its available
    memory at the start and at its lowest (VmSampler); Firecracker's ticks and major
    faults over the boot and its threads by state at its end (fc_counts); and for a boot
    on huge pages, the pages it needs, those the pool held and their size in KiB."""
    return {"booted": int(boot_error == 0), "boot_error": boot_error,
            "ready": int(ready_ms >= 0), "ready_ms": ready_ms, **ready_facts(**(wait or {})),
            **boot_milestones(text), **guest_steal(text),
            "vm_steal_median": median_or_unread(list(steal)), "vm_steal_reads": len(steal),
            "vm_memavailable_start_mib": mem_start, "vm_memavailable_low_mib": min(mem) if mem else -1,
            **fc_counts(fc_first, fc_last),
            "huge_needed": huge_needed, "huge_reserved": huge_reserved, "huge_size_kib": huge_size_kib}


def guest_state(console, pid=None, again_s=GUEST_AGAIN_S, proc="/proc"):
    """What a microVM's console says of its guest since its Firecracker began it, read
    twice again_s apart: its last procstate line at the second read (guest_..., the
    guest's iowait and steal among them), how many it wrote, the milliseconds since the
    console was last written at the first read (guest_age_ms), whether a line came between
    the reads (guest_advanced), and the application's CPU ticks at each
    (guest_ticks_first, guest_ticks_second). A guest that no longer runs stops writing;
    one whose application is starved or blocked writes lines whose ticks stay. With
    Firecracker's process pid, read from this VM at the same two moments: its ticks and
    major faults between them and its threads by state (fc_..., fc_counts); a guest
    starved of the CPU or stalled on paging shows there even when its console is quiet."""
    def fc():
        try:
            return fc_read(pid, proc) if pid else None
        except (OSError, IndexError, ValueError):
            return None
    fc1 = fc()
    text, age = read_console(console)
    first = procstate.parse_state_line(text)
    time.sleep(again_s)
    fc2 = fc()
    text2, _ = read_console(console)
    second = procstate.parse_state_line(text2)
    seq = (lambda got: got.get("seq", -1) if got else -1)
    return {**state_counts(text2, "guest_"),
            "guest_lines": sum(1 for line in text2.splitlines() if line.startswith(procstate.PREFIX + " ")),
            "guest_seq": seq(second), "guest_age_ms": age,
            "guest_advanced": int(seq(second) > seq(first)) if second else -1,
            "guest_ticks_first": first["app_ticks"] if first else -1,
            "guest_ticks_second": second["app_ticks"] if second else -1, **fc_counts(fc1, fc2)}


def row_counts(pg):
    """Rows per table (schema.name) the application defines."""
    return {plain: int(pg.rows(f"SELECT count(*) FROM ONLY {quoted}")[0][0]) for plain, quoted in mf.user_tables(pg)}


def source_rows(pg, golden_fp, pre_seed_fp):
    """How a source's database compares with golden before its sign-in, as counts: its
    tables and rows against golden's, and the tables the visitor's seed wrote (those whose
    fingerprint differs between before the seed and golden), which hold the rows the
    sign-in reads: present, with golden's row count, and identical (over every column, and
    without the date and time columns). read is 0 when the database could not be read."""
    seeded = ({t for t in set(pre_seed_fp) | set(golden_fp) if pre_seed_fp.get(t) != golden_fp.get(t)}
              if pre_seed_fp is not None else set())
    out = {"read": 0, "golden_tables": len(golden_fp), "seeded_known": int(pre_seed_fp is not None),
           "seeded_tables": len(seeded), "seeded_rows_golden": sum(golden_fp[t][0] for t in seeded if t in golden_fp)}
    try:
        counts = row_counts(pg)
        fp = fingerprint(pg, only=seeded)
    except Exception:  # noqa: BLE001 - a record of what could be read, never the run's verdict
        return out
    fewer = {t: n - counts[t] for t, (n, _, _) in golden_fp.items() if t in counts and counts[t] < n}
    out.update(read=1, tables=len(counts), tables_missing=sum(1 for t in golden_fp if t not in counts),
               tables_fewer_rows=len(fewer), rows_fewer=sum(fewer.values()),
               tables_more_rows=sum(1 for t, (n, _, _) in golden_fp.items() if counts.get(t, -1) > n),
               seeded_missing=sum(1 for t in seeded if t not in fp),
               seeded_fewer_rows=sum(1 for t in seeded if t in fewer),
               seeded_rows=sum(fp[t][0] for t in seeded if t in fp),
               seeded_same=sum(1 for t in seeded if t in fp and fp[t] == golden_fp.get(t)),
               seeded_same_without_time=sum(1 for t in seeded if t in fp and t in golden_fp
                                            and (fp[t][0], fp[t][2]) == (golden_fp[t][0], golden_fp[t][2])))
    return out


def source_key(src):
    """The method a Neon source's checks and samples carry, beside its server."""
    return {"method": NEON} if src.neon else {}


def copy_pg(c):
    """How a copy's database is reached: in the source's server under the copy's name,
    in a server of the copy's own by its socket, in Neon at the copy's compute, or in the
    copy's microVM."""
    if c.method in DB_METHODS:
        return PgAt(mf.SOCK, c.name)
    if c.method in CLUSTER_METHODS:
        return PgAt(f"{COPY_SOCK}/{c.name}", mf.DB)
    if c.method == NEON:
        return NeonPg(c.fork.target.server.port, mf.DB)
    return PgAt(FC_GUEST, mf.DB, ns=c.ns)


def cluster_of(pg):
    """Which database server pg reaches: a Neon compute by its port, any other by its
    socket directory or address and its namespace (any other handle: itself)."""
    if isinstance(pg, NeonPg):
        return "neon", pg.port
    return (pg.sock, pg.ns) if isinstance(pg, PgAt) else ("handle", id(pg))


def shared_buffers_bytes(pg):
    """The shared buffers of the server pg reaches, in bytes."""
    return int(pg.rows("SELECT pg_size_bytes(current_setting('shared_buffers'))", db="postgres")[0][0])


# A server's huge_pages setting as its samples record it (huge_pages_setting).
HUGE_PAGES_SETTING = {"off": 0, "try": 1, "on": 2}


def huge_pages_setting(pg):
    """The huge_pages setting of the server pg reaches, as HUGE_PAGES_SETTING numbers it:
    0 (off) for every server stage B starts (README.md, Database conditions); -1 when it
    could not be read or is none of those."""
    try:
        return HUGE_PAGES_SETTING.get(pg.rows("SELECT current_setting('huge_pages')", db="postgres")[0][0], -1)
    except (RuntimeError, OSError, IndexError):   # DbUnread is a RuntimeError, as is mf.Pg's failed psql
        return -1


def buffers_facts(neon_bytes, local_bytes):
    """The Neon compute's shared buffers against the process arm's database's, in MiB:
    the same, so that a Neon figure measures the fork method, not a smaller cache
    (README.md, Stage B's sizes)."""
    return neon_bytes == local_bytes, {"neon_mib": neon_bytes // 2**20, "local_mib": local_bytes // 2**20}


MAINTENANCE_COUNTS = ("autovacuum_on", "autovacuum_workers", "vacuums_running", "analyzes_running")


def maintenance_state(pg):
    """What could write to a live cluster's files in a copy's measured window, as counts:
    whether autovacuum is on, its workers, and the VACUUM and ANALYZE commands running
    (the views cover every database of the cluster)."""
    r = pg.rows("SELECT current_setting('autovacuum'), "
                "(SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'autovacuum worker'), "
                "(SELECT count(*) FROM pg_stat_progress_vacuum), (SELECT count(*) FROM pg_stat_progress_analyze)",
                db="postgres")[0]
    return dict(zip(MAINTENANCE_COUNTS, (int(r[0] == "on"), int(r[1]), int(r[2]), int(r[3]))))


def maintenance_facts(states):
    """states: one maintenance_state per live cluster. Returns (ok, counts): ok when there
    is a cluster and none has autovacuum on (it would start workers at any time) or
    maintenance running (README.md, Database conditions)."""
    facts = {"clusters": len(states), **{k: sum(s[k] for s in states) for k in MAINTENANCE_COUNTS}}
    return len(states) >= 1 and not any(facts[k] for k in MAINTENANCE_COUNTS), facts


def criu_dump_cmd(pid, img):
    """CRIU's dump of the tree whose first process is pid, which keeps running, with its
    established connections."""
    return ["criu", "dump", "-t", str(pid), "-D", img, "-o", "dump.log", "-v4", "--leave-running",
            "--tcp-established", "--network-lock", CRIU_LOCK]


def criu_dump_env(base=None):
    """The dump's environment: base (this process's by default) with CRIU's pagemap cache
    off. CRIU 4.2 lists a process's MADV_GUARD_INSTALL guard areas after its last real
    area, out of address order; with the cache on, its window over that last area (the
    stack) walks on into them and stops at BUG_ON(start < low) (pagemap-cache.c:143)
    whenever the stack starts in the first quarter of its 2 MiB window, which address
    space randomization makes about one dump in four. Off, each area is read alone."""
    return dict(os.environ if base is None else base, CRIU_PMC_OFF="1")


def criu_restore_cmd(ns, copy_dir, live_dir, img, log_path, fd):
    """CRIU's restore of a dump in network namespace ns, in a mount namespace of its own in
    which the copy's files are where the source's are, with the copy's own log (open as
    fd) in the place of the source's; returns once the tree runs."""
    script = ('mount --bind "$1" "$2" && exec criu restore -D "$3" -o restore.log -v4 --restore-detached '
              '--tcp-established --network-lock "$4" --inherit-fd "fd[$5]:$6"')
    return ["ip", "netns", "exec", ns, "sh", "-c", script, "sh", copy_dir, live_dir, img, CRIU_LOCK, str(fd),
            log_path.lstrip("/")]


def ss_pairs(text, port, pids=None):
    """(local, peer) of each connection in `ss -Htnp state established` output whose peer
    port is port, of a process in pids when pids is given."""
    out = set()
    for line in text.splitlines():
        parts = line.split()
        if len(parts) < 4 or not parts[0].isdigit() or parts[3].rpartition(":")[2] != str(port):
            continue
        if pids is not None and not {int(x) for x in re.findall(r"pid=(\d+)", line)} & set(pids):
            continue
        out.add((parts[2], parts[3]))
    return out


def db_end_pairs(text, port):
    """The database ends of the connections in `ss -Htn state established` output whose
    local port is port, each as its application end's (local, peer), so that they compare
    with ss_pairs'."""
    out = set()
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 4 and parts[0].isdigit() and parts[2].rpartition(":")[2] == str(port):
            out.add((parts[3], parts[2]))
    return out


def fork_facts(source_before, source_after, copy_after, backends_before, backends_after, db_side=None):
    """What the connections do across a fork of the running server (CRIU or a microVM
    snapshot): the source's connections to its database at the capture (each restored in
    the copy with the same addresses), how many of them are still open in the copy once it
    answered and how many it opened anew, how many have their database end open in the
    copy (restored_db_open: db_side, the database ends' pairs as (local, peer) of the
    application's side, when copy_after holds the application's ends; else copy_after,
    which then holds the database's), and how many connections and database backends the
    source still has from before the capture."""
    return {"restored_connections": len(source_before),
            "restored_still_open": len(source_before & copy_after),
            "restored_db_open": len(source_before & (copy_after if db_side is None else db_side)),
            "new_connections": len(copy_after - source_before),
            "source_connections_kept": len(source_before & source_after),
            "source_backends_before": len(backends_before),
            "source_backends_kept": len(set(backends_before) & set(backends_after))}


def ns_init(statuses):
    """Of (pid, /proc/pid/status text), the pid that is the first process of its own
    process ID namespace; None when there is none."""
    for pid, text in statuses:
        m = re.search(r"^NSpid:\s+(.*)$", text, re.M)
        if m and len(m.group(1).split()) > 1 and m.group(1).split()[-1] == "1":
            return pid
    return None


def restored_init(pids, proc="/proc"):
    """Of the processes pids (a copy's network namespace), the first process of a process ID
    namespace of its own: the restored server's SERVER_INIT shell, which runs as root, so
    no process is left out by its user."""
    statuses = []
    for pid in pids:
        with contextlib.suppress(OSError), open(f"{proc}/{pid}/status") as f:
            statuses.append((pid, f.read()))
    return ns_init(statuses)


# ---------------------------------------------------------------- the machine

@contextlib.contextmanager
def in_netns(name):
    """The calling thread in network namespace name (or the one a path names, such as
    ROOT_NS); the processes it starts are there too."""
    own = os.open("/proc/thread-self/ns/net", os.O_RDONLY)
    try:
        target = os.open(name if name.startswith("/") else f"/run/netns/{name}", os.O_RDONLY)
        try:
            nsfwd.setns(target)
            try:
                yield
            finally:
                nsfwd.setns(own)
        finally:
            os.close(target)
    finally:
        os.close(own)


ROOT_NS = "/proc/1/ns/net"


def netns(*args, check=True):
    return run(["bash", f"{HERE}/netns-b.sh", *args], capture=True, check=check)


def stop_postmaster(datadir, wait_s=30.0):
    """The fault test's stop of the database server of datadir: a fast shutdown of the
    process its postmaster.pid names, waited for up to wait_s. Returns whether it ended."""
    try:
        with open(f"{datadir}/postmaster.pid") as f:
            pid = int(f.readline())
        os.kill(pid, signal.SIGINT)
    except (OSError, ValueError):
        note(traceback.format_exc())
        return False
    end = time.monotonic() + wait_s
    while time.monotonic() < end:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        time.sleep(0.2)
    return False


def resets_count(out):
    """netns-b.sh resets's output as {port of the application's end: resets toward it},
    None when it was not read or any port's count is missing (-1)."""
    lines = out.splitlines()
    if not lines or lines[0].strip() != "resets read":
        return None
    got = {}
    for line in lines[1:]:
        m = re.fullmatch(r"port (\d+) (-?\d+)\s*", line)
        if not m or int(m.group(2)) < 0:
            return None
        got[int(m.group(1))] = int(m.group(2))
    return got


def reset_deltas(before, after, ports):
    """The resets counted between two reads of resets_count (before, after), as (toward
    ports, toward any other port); (-1, -1) when either read is None."""
    if before is None or after is None:
        return -1, -1
    delta = {p: n - before.get(p, 0) for p, n in after.items()}
    return sum(n for p, n in delta.items() if p in ports), sum(n for p, n in delta.items() if p not in ports)


def restored_ports(server, pairs):
    """The application's ports of the source's connections (pairs, as (local, peer)) that
    a copy of server's restore brought back: toward these, and no others, a reset is
    evidence of a dead connection. CRIU restores the application's end, the local of the
    process source's pairs; fc's microVM is the peer of its namespace's end; fc_both's
    database is restored with it, so it has none."""
    if server == "criu":
        ends = [local for local, _ in pairs]
    elif server == "fc":
        ends = [peer for _, peer in pairs]
    else:
        return frozenset()
    return frozenset(int(e.rpartition(":")[2]) for e in ends if e.rpartition(":")[2].isdigit())


def netns_list():
    r = run(["ip", "netns", "list"], capture=True, check=False)
    return [line.split()[0] for line in r.stdout.splitlines() if line.strip()]


def netns_pids(name):
    r = run(["ip", "netns", "pids", name], capture=True, check=False)
    return [int(x) for x in r.stdout.split() if x.isdigit()]


def meminfo_available(path="/proc/meminfo"):
    with open(path) as f:
        for line in f:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) * 1024
    raise RuntimeError("no MemAvailable")


def fs_used(path="/data"):
    st = os.statvfs(path)
    return (st.f_blocks - st.f_bfree) * st.f_frsize


def pss_bytes(pids):
    total = 0
    for pid in set(pids):
        try:
            with open(f"/proc/{pid}/smaps_rollup") as f:
                for line in f:
                    if line.startswith("Pss:"):
                        total += int(line.split()[1]) * 1024
        except OSError:
            pass
    return total


def exclusive_bytes(paths):
    paths = [p for p in paths if os.path.exists(p)]
    if not paths:
        return 0
    return parse_fi_du(run(["btrfs", "filesystem", "du", "-s", "--raw", *paths], capture=True).stdout)


def is_subvolume(path):
    """A btrfs subvolume's top directory has inode 256."""
    return os.path.isdir(path) and not os.path.islink(path) and os.lstat(path).st_ino == 256


def remove_tree(path):
    if is_subvolume(path):
        mf.btrfs_delete(path)
    elif os.path.isdir(path):
        shutil.rmtree(path)


def processes():
    """(pid, command name, uid) of every process."""
    out = []
    for d in os.listdir("/proc"):
        if d.isdigit():
            try:
                with open(f"/proc/{d}/comm") as f:
                    comm = f.read().strip()
                out.append((int(d), comm, os.stat(f"/proc/{d}").st_uid))
            except OSError:
                pass
    return out


def cmdline(pid):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            return f.read().replace(b"\0", b" ").decode(errors="replace")
    except OSError:
        return ""


def open_files(pid):
    """The paths of the files process pid holds open."""
    out = []
    with contextlib.suppress(OSError):
        for fd in os.listdir(f"/proc/{pid}/fd"):
            with contextlib.suppress(OSError):
                out.append(os.readlink(f"/proc/{pid}/fd/{fd}"))
    return out


def fs_type(path):
    return run(["stat", "-f", "-c", "%T", path], capture=True).stdout.strip()


def tree_size(src_dir):
    """(bytes, entries) of the tree src_dir: its files' bytes, each rounded up to a block."""
    size = entries = 0
    for root, dirs, files in os.walk(src_dir):
        for name in dirs + files:
            entries += 1
            with contextlib.suppress(OSError):
                st = os.lstat(os.path.join(root, name))
                size += max(st.st_blocks * 512, (st.st_size + 4095) // 4096 * 4096)
    return size, entries


def make_ext4(src_dir, img, spare_mib):
    """An ext4 image of the tree src_dir, with room for its files (tree_size) and
    spare_mib more, and inodes for every entry. Returns the tree's bytes."""
    size, entries = tree_size(src_dir)
    mib = size * 5 // 4 // 2**20 + spare_mib
    run(["mkfs.ext4", "-q", "-F", "-N", str(entries * 5 // 4 + 4096), "-d", src_dir, img, f"{mib}M"], capture=True)
    return size


class UnixHTTP(http.client.HTTPConnection):
    """HTTP over a Unix socket: Firecracker's API."""

    def __init__(self, path, timeout=60):
        super().__init__("localhost", timeout=timeout)
        self.unix_path = path

    def connect(self):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(self.timeout)
        s.connect(self.unix_path)
        self.sock = s


class MicroVM:
    """One Firecracker process in network namespace ns, working in folder cwd, with its
    API on sock; its console and its own log go to console."""

    def __init__(self, ns, cwd, sock, console):
        self.ns, self.cwd, self.sock, self.console = ns, cwd, sock, console
        self.proc = None

    def start(self, *args):
        with contextlib.suppress(FileNotFoundError):
            os.unlink(self.sock)
        with open(self.console, "a") as log:
            # ip netns exec runs Firecracker in place of itself: the process is Firecracker.
            self.proc = subprocess.Popen(["ip", "netns", "exec", self.ns, FC_BIN, "--api-sock", self.sock, *args],
                                         cwd=self.cwd, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
                                         start_new_session=True)
        for _ in range(1000):
            if os.path.exists(self.sock) or self.proc.poll() is not None:
                break
            time.sleep(0.002)
        if not os.path.exists(self.sock):
            raise RuntimeError("Firecracker did not open its API socket")

    def api(self, method, path, body):
        """One call of Firecracker's API. The socket's file exists from Firecracker's bind,
        before it listens, so a connection refused, or a file not there yet, is tried again
        every 20 ms while Firecracker runs, for up to API_CONNECT_S; after that, or at once
        when Firecracker has ended, that error is raised."""
        deadline = time.monotonic() + API_CONNECT_S
        while True:
            conn = UnixHTTP(self.sock)
            try:
                conn.connect()
                break
            except (ConnectionRefusedError, FileNotFoundError):
                conn.close()
                if not self.alive() or time.monotonic() >= deadline:
                    raise
                time.sleep(0.02)
        try:
            conn.request(method, path, json.dumps(body), {"Content-Type": "application/json", "Accept": "application/json"})
            r = conn.getresponse()
            data = r.read()
        finally:
            conn.close()
        if r.status != 204:
            note(f"Firecracker {method} {path}: {r.status} {data[-1000:]!r}")
            raise RuntimeError("Firecracker refused a call")

    @property
    def pid(self):
        return self.proc.pid if self.proc else None

    def alive(self):
        return self.proc is not None and self.proc.poll() is None

    def stop(self):
        if self.proc is not None and self.proc.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                self.proc.kill()
            self.proc.wait()
        self.proc = None
        with contextlib.suppress(FileNotFoundError):
            os.unlink(self.sock)


class Source:
    """What the copies are made from: the process source (cold and criu), whose database
    server fc's source shares, or a microVM source (fc, fc_both) in namespace ns."""

    def __init__(self, server, ns=None, neon=False):
        self.server, self.ns, self.neon = server, ns, neon
        self.vm = self.pg = self.fp = self.cookies = self.dir = None
        self.srv = self.live = self.nfork = None   # a process source's server and folder; a Neon source's branch
        self.db_port = mf.PGPORT                    # where, from the root namespace, its database answers
        self.fwds = []
        self.bound_mib = None   # a measured microVM source's: its copies' bound in its pool (copy_bound_mib)


def psql_env(timeout, **extra):
    """psql's environment; with a timeout, its connection and each statement end after it."""
    env = dict(os.environ, **extra)
    if timeout:
        env.update(PGCONNECT_TIMEOUT=str(int(timeout)), PGOPTIONS=f"-c statement_timeout={int(timeout * 1000)}")
    return env


def psql_limit(timeout):
    """How long psql may run with a timeout: its connection's and its statement's."""
    return 2 * timeout + 2 if timeout else None


class PoolShort(RuntimeError):
    """A measured microVM source's pool of huge pages that came up short (huge_pool_reserved)."""


class DbUnread(RuntimeError):
    """A psql call that failed, or that did not end within its bound (psql_limit). Where
    it was caught is recorded as unread_where (UNREAD_WHERE)."""


def run_group(cmd, input=None, env=None, timeout=None):
    """cmd's result, its output captured, in a process group of its own: one that does not
    end within timeout is killed with every process of its group, then TimeoutExpired is
    raised. (subprocess.run's timeout kills cmd alone, which would leave psql running
    under runuser or ip netns exec.)"""
    with subprocess.Popen(cmd, text=True, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, start_new_session=True) as p:
        try:
            out, err = p.communicate(input, timeout=timeout)
        except subprocess.TimeoutExpired:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(p.pid, signal.SIGKILL)
            with contextlib.suppress(subprocess.TimeoutExpired):
                p.communicate(timeout=PROBE_S)
            raise
    return subprocess.CompletedProcess(cmd, p.returncode, out, err)


def longest(key, ms):
    LONGEST[key] = max(LONGEST[key], round(ms))


def psql_rows(cmd, sql, timeout, **env):
    """psql's rows for sql through stdin, ended with its process group after
    psql_limit(timeout); DbUnread when it fails or does not end in time. The longest call
    that ended is kept (LONGEST)."""
    t0 = time.monotonic()
    try:
        r = run_group([*cmd, "-XAtq", "-v", "ON_ERROR_STOP=1", "-F", "\t"], input=sql, env=psql_env(timeout, **env),
                      timeout=psql_limit(timeout))
    except subprocess.TimeoutExpired:
        note(f"psql did not end in {psql_limit(timeout)} s")
        raise DbUnread("psql did not end in time") from None
    longest("query_ms", (time.monotonic() - t0) * 1000)
    if r.returncode != 0:
        note("psql failed: " + (r.stderr or "")[-1000:])
        raise DbUnread("psql failed")
    return [line.split("\t") for line in r.stdout.splitlines() if line]


def fingerprint(pg, **kw):
    """mf.fingerprint, its time kept (LONGEST)."""
    t0 = time.monotonic()
    out = mf.fingerprint(pg, **kw)
    LONGEST["fingerprint_ms"].append(round((time.monotonic() - t0) * 1000))
    return out


def timed_fingerprint(pg):
    """fingerprint(pg) and its time in milliseconds: a source's, recorded per source,
    so a Neon source's time stands beside the local database's."""
    t0 = time.monotonic()
    fp = fingerprint(pg)
    return fp, round((time.monotonic() - t0) * 1000)


def bounds_record():
    """The run's bounds and the longest of what each bounds, which the next bounds rest
    on (README.md, Bounds): the longest answered request, psql call and fingerprint, in
    milliseconds, and the fingerprints taken."""
    fps = LONGEST["fingerprint_ms"]
    return {"request_s": REQUEST_S, "query_s": QUERY_S, "longest_step_ms": LONGEST["step_ms"],
            "longest_query_ms": LONGEST["query_ms"], "longest_fingerprint_ms": max(fps, default=0),
            "fingerprints": len(fps)}


class NeonPg:
    """psql over TCP as Neon's administrator to a compute's port: enough for mf.fingerprint
    and for counting connections."""

    def __init__(self, port, db, timeout=QUERY_S):
        self.port, self.db, self.timeout = port, db, timeout

    def rows(self, sql, db=None):
        return psql_rows([f"{mf.PGBIN}/psql", "-h", "127.0.0.1", "-p", str(self.port), "-U", NEON_USER,
                          "-d", db or self.db], sql, self.timeout, PGPASSWORD=NEON_USER)


class PgAt:
    """psql as postgres through a socket directory, as mf.Pg runs it, or over TCP to a
    microVM's server from its namespace ns: enough for mf.fingerprint and for counting
    connections."""

    def __init__(self, sock, db, ns=None, timeout=QUERY_S):
        self.sock, self.db, self.ns, self.timeout = sock, db, ns, timeout

    def rows(self, sql, db=None):
        pre = ["ip", "netns", "exec", self.ns] if self.ns else []
        return psql_rows([*pre, "runuser", "-u", "postgres", "--", f"{mf.PGBIN}/psql", "-h", self.sock,
                          "-p", str(mf.PGPORT), "-d", db or self.db], sql, self.timeout)


class Driver:
    """Slice 1's driver connection, as stage B gives it to bench.py: a copy's database is
    owned by the application's role; on a server before 18, which copies files only one
    way, the setting for that way is not sent (the clone setting is, so that the server
    answers for it); the last statement and its SQLSTATE are kept for the report."""

    def __init__(self, conn, major):
        self.conn, self.major = conn, major
        self.last = self.sqlstate = None

    def execute(self, sql, params=None):
        if self.major < 18 and " ".join(sql.split()) == "SET file_copy_method = copy":
            return None
        if re.match(r'CREATE DATABASE "copy\d+"', sql):
            sql = f"{sql} OWNER {mf.ROLE}"
        self.last, self.sqlstate = sql, None
        try:
            return self.conn.execute(sql, params)
        except Exception as e:
            self.sqlstate = getattr(e, "sqlstate", None) or "unknown"
            raise

    def close(self):
        self.conn.close()


def load_slice1():
    if S1 not in sys.path:
        sys.path.insert(0, S1)
    import bench as B  # noqa: E402
    import common as C  # noqa: E402
    if tuple(B.DB_METHODS) != DB_METHODS or tuple(B.CLUSTER_METHODS) != CLUSTER_METHODS:
        raise RuntimeError("slice 1's methods are not the ones stage B reports")
    return C, B


def make_bench(pg_root, logs, password):
    """Slice 1's Bench, made without its constructor (which sets up its own subject), for
    the source's server: its forks go beside the source's data directory, each copy's
    server listens on the source's port inside the copy's namespace, and the first answer
    is a fresh connection as the application's role over TCP, in the namespace the
    calling thread is in."""
    import psycopg
    C, B = load_slice1()
    C.DB, C.PGBIN = mf.DB, PGB16
    b = B.Bench.__new__(B.Bench)
    b.src = C.Server(mf.PGPORT, host=mf.SOCK, user="postgres")
    b.src_dir, b.forks_dir, b.logs = f"{pg_root}/bsrc", pg_root, logs
    b.forks, b.next_port = [], mf.PGPORT
    conn = psycopg.connect(host=mf.SOCK, port=mf.PGPORT, dbname="postgres", user="postgres", autocommit=True)
    b.driver = Driver(conn, conn.info.server_version // 10000)
    app_first_answer(C, password)
    return C, b


def app_first_answer(C, password):
    """Slice 1's first answer, for a copy's database (a target named copyN): a fresh
    connection as the application's role over TCP, in the namespace the calling thread is
    in. Any other target (Neon's own computes) is answered as slice 1 answers it."""
    original = C.first_answer
    if getattr(original, "mf_app", False):
        return

    def first_answer(t, deadline_ns, alive=None, sql=None):
        if not re.fullmatch(r"copy\d+", t.name or ""):
            return original(t, deadline_ns, alive=alive, **({} if sql is None else {"sql": sql}))
        tcp = C.Target(C.Server(t.server.port, host="127.0.0.1", user=mf.ROLE, password=password), t.db, t.name)
        return timed_answer(lambda counted: original(tcp, deadline_ns, alive=counted, sql="SELECT 1"), alive)
    first_answer.mf_app = True
    C.first_answer = first_answer


# The last copy database's first answer (timed_answer): when it began and ended
# (time.monotonic()), how many of its tries failed and whether it was answered.
LAST_ANSWER = {}


def timed_answer(call, alive=None):
    """call(counted) is slice 1's first answer, which polls with fresh connections and,
    after each that fails, asks counted whether the server still runs (alive's answer,
    True without one); its start, end, failed tries and outcome go to LAST_ANSWER."""
    tries = []

    def counted():
        tries.append(1)
        return True if alive is None else alive()
    LAST_ANSWER.clear()
    LAST_ANSWER.update(start=time.monotonic(), end=None, failed_tries=0, answered=0)
    try:
        got = call(counted)
    finally:
        LAST_ANSWER.update(end=time.monotonic(), failed_tries=len(tries))
    LAST_ANSWER["answered"] = int(got is not None)
    return got


def load_neon(password):
    """Slice 1's common.py and neon.py, pointed at the stack setup-neon.sh set up: PostgreSQL
    16, its storage on this VM's data disk, the application's database name."""
    C, _ = load_slice1()
    C.DB, C.PGBIN, C.MNT = mf.DB, PGB16, "/data"
    import neon as N  # noqa: E402
    N.PG_VERSION, N.ROOT, N.COMPOSE_DIR, N.DB = "16", NEON_ROOT, NEON_DIR, mf.DB
    app_first_answer(C, password)
    return C, N


def neon_env(N, out):
    """Slice 1's NeonEnv, whose compose runs in NEON_DIR and skips the build (setup-neon.sh
    built the compute image while the route was open), and whose up leaves the working
    folder as it was."""
    class Env(N.NeonEnv):
        def compose(self, *args, check=True):
            if args[:1] == ("build",):
                return subprocess.CompletedProcess(list(args), 0, "", "")
            r = subprocess.run(["docker", "compose", "-p", N.PROJECT, *args], cwd=NEON_DIR, capture_output=True,
                               text=True, timeout=3600, env=dict(os.environ, PG_VERSION=N.PG_VERSION))
            if check and r.returncode:
                note(f"docker compose {args[:1]} failed: {(r.stderr or '')[-1000:]}")
                raise RuntimeError("docker compose failed")
            return r

        def up(self, b=None):
            cwd = os.getcwd()
            try:
                return super().up(b)
            finally:
                os.chdir(cwd)
    return Env(out, {})


def neon_setup_command(text):
    """The command setup-neon.sh wrote for the step that failed, when it is one of its
    public commands' shape; else the script."""
    text = (text or "").strip()
    return text if re.fullmatch(r"[A-Za-z0-9 ./@:_-]{1,100}", text) else "bash /opt/mf/setup-neon.sh"


def server_env(prof, sec, db=mf.DB, db_host="127.0.0.1"):
    """The application's environment as stage A gives it."""
    return mf.app_env(prof, "start", sec, db=db, db_host=db_host)


# Every server's first process: a shell that stays root, starts the application as its
# user and waits for it. CRIU takes a dumped namespace's /proc through that process, and a
# process without privilege cannot mount the one that belongs to its namespace.
SERVER_INIT = ["sh", "-c", '"$@" & wait "$!"', "sh"]


def server_command(prof, here=HERE):
    """Every stage B server's command, so that every source and every cold copy runs as the
    same tree: nouring.py (here, its folder), because CRIU cannot dump a process that holds
    an io_uring; SERVER_INIT, as root; and under it the application's start command as its
    user."""
    return [sys.executable, "-I", f"{here}/nouring.py", *SERVER_INIT, *mf.as_app_user(mf.app_command(prof, "start"))]


def io_uring_off(facts):
    """A source's server runs as every source's does: at least one process, every one under
    nouring.py's filter, and no io_uring held. facts is nouring.report's, or None when no
    report came."""
    if facts is None:
        return False, {"processes": 0, "filtered": 0, "io_uring": -1, "disabled": "not reported"}
    ok = facts["processes"] >= 1 and facts["filtered"] == facts["processes"] and facts["io_uring"] == 0
    return ok, {k: facts[k] for k in ("processes", "filtered", "io_uring", "disabled")}


def app_user(facts):
    """A source's server runs as SERVER_INIT makes it: its first process alone as root, and
    at least one other, every one as the application's user. facts is nouring.report's, or
    None when no report came."""
    if facts is None:
        return False, {"root": -1, "user": -1, "other": -1}
    ok = facts["root"] == 1 and facts["user"] >= 1 and facts["other"] == 0
    return ok, {k: facts[k] for k in ("root", "user", "other")}


def app_uid():
    """The application user's ID; None where the user does not exist, so that no process
    counts as the user's."""
    try:
        return pwd.getpwnam(APP_USER).pw_uid
    except KeyError:
        return None


def parse_io_uring_report(text):
    """The last report fc-init.sh wrote to a microVM's console, as nouring.report's facts,
    or None."""
    for line in reversed(text.splitlines()):
        parts = line.strip().split()
        if parts[:1] == [nouring.REPORT_PREFIX]:
            try:
                kv = dict(p.split("=", 1) for p in parts[1:])
                return {k: kv[k] if k == "disabled" else int(kv[k]) for k in nouring.REPORT_KEYS}
            except (KeyError, ValueError):
                return None
    return None


def fc_cfg_files(prof, sec, server, app_root, diagnostics):
    """The text files of a microVM source's configuration drive, as fc-init.sh reads them:
    the server's environment and command NUL-separated (its database at the namespace's
    end of the link for fc, inside the microVM for fc_both), the folders (the application's,
    its user's run-time home and temporary folder), the role, and diagnostics (1: the
    procstate loop on the console, as DIAGNOSTICS gives it for the run's mode)."""
    env = server_env(prof, sec, db_host=FC_HOST if server == "fc" else "127.0.0.1")
    return {"env": "".join(f"{k}={v}\0" for k, v in env.items()),
            "argv": "".join(f"{a}\0" for a in server_command(prof, here=FC_CFG)),
            "app_dir": app_root, "home": env["HOME"], "tmp": env["TMPDIR"], "role": server, "pgbin": mf.PGBIN,
            "diagnostics": str(int(diagnostics))}


class SourceServer(mf.Server):
    """The source's server as stage A starts it, but in a process ID namespace of its own
    whose first process (SERVER_INIT) leads its own session, so that CRIU can dump its whole
    tree while it runs and restore it beside it in a new namespace. unshare gets no
    --kill-child: the parent-death signal it sets would pass to the first process, CRIU
    would restore it with the copy, and the copy's first process would be killed as soon as
    CRIU exits. stop() ends the namespace instead. A second source (Neon's) runs from a
    folder of its own, live."""
    live = None

    def start(self):
        self.logf = open(self.logpath, "w")
        cmd = ["unshare", "--pid", "--fork", "--", "setsid", *server_command(self.prof)]
        self.t0 = time.monotonic()
        self.proc = subprocess.Popen(cmd, cwd=self.live or f"{self.prof.app_root}/live", env=server_env(self.prof, self.sec),
                                     stdin=subprocess.DEVNULL, stdout=self.logf, stderr=subprocess.STDOUT,
                                     start_new_session=True)
        self.init = None

    def init_pid(self):
        """The namespace's first process, by its number outside the namespace, once it
        leads its own session."""
        for _ in range(500):
            try:
                with open(f"/proc/{self.proc.pid}/task/{self.proc.pid}/children") as f:
                    kids = [int(x) for x in f.read().split()]
                if kids and os.getsid(kids[0]) == kids[0]:
                    self.init = kids[0]
                    return self.init
            except OSError:
                pass
            time.sleep(0.01)
        raise RuntimeError("the source's namespace has no first process that leads its session")

    def pids(self):
        """The processes of the source's tree."""
        return [pid for pid, _, _ in processes() if self.init and _sid(pid) == self.init]

    def stop(self):
        # The first process of a process ID namespace takes the whole namespace with it.
        if getattr(self, "init", None):
            with contextlib.suppress(ProcessLookupError):
                os.kill(self.init, signal.SIGKILL)
        if self.live is None:
            super().stop()
            return
        # A second source: its own processes only (mf.Server.stop ends every process of
        # the application's user, the first source's too).
        if self.proc is not None and self.proc.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                self.proc.kill()
        if self.proc is not None:
            self.proc.wait()
        if getattr(self, "logf", None):
            self.logf.close()
        self.proc = self.logf = None


def _sid(pid):
    try:
        return os.getsid(pid)
    except OSError:
        return -1


class RestoredServer:
    """A copy's server restored by CRIU, known by the first process of its namespace."""

    def __init__(self, init):
        self.init = init

    def alive(self):
        try:
            with open(f"/proc/{self.init}/stat") as f:
                return f.read().rpartition(")")[2].split()[0] != "Z"
        except OSError:
            return False

    def stop(self):
        # The first process of a process ID namespace takes the whole namespace with it.
        with contextlib.suppress(ProcessLookupError):
            os.kill(self.init, signal.SIGKILL)


class CopyServer:
    """The application from a copy of the source's files, with its database named db; its
    stop ends its own process group only."""

    def __init__(self, prof, sec, cwd, db, logpath):
        self.prof, self.sec, self.cwd, self.db, self.logpath = prof, sec, cwd, db, logpath
        self.proc = self.logf = None

    def start(self):
        env = server_env(self.prof, self.sec, db=self.db)
        self.logf = open(self.logpath, "w")
        self.proc = subprocess.Popen(server_command(self.prof), cwd=self.cwd, env=env,
                                     stdout=self.logf, stderr=subprocess.STDOUT, start_new_session=True)

    def alive(self):
        return self.proc is not None and self.proc.poll() is None

    def stop(self):
        if self.proc is not None and self.proc.poll() is None:
            try:
                os.killpg(self.proc.pid, signal.SIGTERM)
                self.proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                os.killpg(self.proc.pid, signal.SIGKILL)
                self.proc.wait()
            except ProcessLookupError:
                pass
        if self.logf:
            self.logf.close()
        self.proc = self.logf = None


class Copy:
    def __init__(self, server, method, rep, k):
        self.server_method, self.method, self.rep, self.k = server, method, rep, k
        self.name, self.ns = f"copy{k}", f"mfb{k}"
        self.fork = self.server = self.pg = self.fp = None
        self.handler = self.bound_kib = None   # a microVM copy's uffd handler and bound in the pool
        # A microVM copy's restore asked for (time.monotonic()) and where its console was then
        self.t_restore, self.console_at = None, 0
        # When a restored copy's restore began (CRIU's or a microVM's), and of the source's
        # connections it restored, how many, and how many have their database end open in
        # the copy (fork_facts), and their application ports (restored_ports); a copy that
        # was not restored restored none.
        self.restored_at, self.restored_connections, self.restored_db_open = None, 0, 0
        self.restored_ports = frozenset()
        self.fwds = []
        self.left = False


# ---------------------------------------------------------------- stage B

class StageB(mf.StageA):
    PHASES = PHASES_B
    CHECK_IDS = CHECK_IDS_B
    CONDITIONS = mf.COPY_COST
    neon = None   # slice 1's Neon stack, while the Neon phase runs

    def __init__(self, prof, mode, run_name, fault="", servers=None):
        super().__init__(prof, mode, run_name)
        self.n = MODES_B[mode]
        # The most hugetlb memory a copy of each microVM server was seen to take, which
        # bounds its copies in the pool (copy_bound_mib).
        self.copy_max_kib = dict(COPY_HUGETLB_MAX_KIB)
        self.fault = fault
        self.fault_route_done = self.fault_left_done = self.fault_vm_done = self.fault_db_done = False
        self.pairs = tuple(p for p in PAIRS if servers is None or p[0] in servers)
        self.t_start = time.monotonic()   # fork_group's times count from here
        self.live = []
        self.sources = {}
        self.bench = None
        self.sign_ins = []   # when each sign-in of the run ended (time.monotonic())
        self.last_starts = {}   # when each step of the last sign-in began (sign_in)
        self.source_fp = None
        self.local_buffers = 0   # the process source's shared buffers in bytes (phase_source)
        LONGEST.update(step_ms=0, query_ms=0, fingerprint_ms=[])
        steps = prof.p["session"]["steps"]
        self.ws_index = next((k for k, s in enumerate(steps, start=1) if s.get("workspace")), None)
        if self.ws_index is None:
            raise ValueError("stage B needs a session step marked workspace")
        self.ws_step = steps[self.ws_index - 1]

    def phase_list(self):
        return (("build", self.phase_build), ("dump", self.phase_dump), ("restore", self.phase_restore),
                ("golden", self.phase_golden), ("source", self.phase_source), ("microvms", self.phase_microvms),
                ("forks", self.phase_forks), ("neon", self.phase_neon))

    def run(self):
        try:
            return super().run()
        finally:
            self.stop_sources()

    def summary(self):
        return summary_b(self.samples, self.checks, self.mode)

    def write_outputs(self):
        most = most_in_window(self.sign_ins, SIGN_IN_LIMIT[1])
        self.check("sign_ins_under_limit", most < SIGN_IN_LIMIT[0], sign_ins=len(self.sign_ins), most_in_window=most)
        self.sample("sign_ins", count=len(self.sign_ins), most_in_window=most, window_s=SIGN_IN_LIMIT[1],
                    limit=SIGN_IN_LIMIT[0], budget=SIGN_IN_BUDGET[0], budget_window_s=SIGN_IN_BUDGET[1])
        self.sample("bounds", **bounds_record())
        for ms in LONGEST["fingerprint_ms"]:
            self.sample("fingerprint_time", ms=ms)
        super().write_outputs()

    def sign_in(self, client=None, ready=None):
        """The profile's session, login first, once the run's sign-ins allow one more
        (SIGN_IN_BUDGET). Every sign-in of stage B, at a source or through a copy, comes
        here; each counts from when it ended, failed or not, which is never before the
        application saw it. Every request waits REQUEST_S at most (a client given is used
        as it is); a request that fails raises SessionFailed. ready, if given, is called
        once the budget allows the sign-in, just before its first request. When each step
        began is kept (last_starts) for a copy's records (step_starts)."""
        most, window = SIGN_IN_BUDGET
        while True:
            now = time.monotonic()
            recent = sorted(t for t in self.sign_ins if now - t < window)
            if len(recent) < most:
                break
            time.sleep(window - (now - recent[-most]) + 0.05)
        if ready is not None:
            ready()
        traced = Traced(client or http_client())
        try:
            return session_http.run_session(self.prof.p, mf.BASE_URL, self.creds, between=traced.between,
                                            client=traced)
        except REQUEST_ERRORS as e:
            raise traced.failed(e) from e
        finally:
            self.sign_ins.append(time.monotonic())
            self.last_starts = dict(traced.starts)

    def step_starts(self, c, during):
        """When each step of the last sign-in, through microVM copy c, began, in ms from
        c's restore (copy_step_start; nothing for a copy that was not restored)."""
        if c.t_restore is None:
            return
        for letter, t in sorted(self.last_starts.items(), key=lambda kv: kv[1]):
            self.sample("copy_step_start", server=c.server_method, method=c.method, rep=c.rep, copy=c.k,
                        during=DURING[during], step=letter, since_restore_ms=since_ms(t, c.t_restore))

    def console_counts(self, c, window, start):
        """Microvm copy c's console from byte start on, as counts only (app_log_counts):
        its app_log sample for window (APP_LOG_WINDOWS). Returns where the console ended."""
        text, end = console_from(c.server.console, start)
        self.sample("app_log", server=c.server_method, method=c.method, rep=c.rep, copy=c.k,
                    window=APP_LOG_WINDOWS[window], **app_log_counts(text))
        return end

    def session_failed(self, during, where, failure, state):
        """The records of a failed session (SessionFailed), in numbers and step letters
        only: the failure (session_failure), each step answered before it
        (session_answer) and the state failure_state read (failure_state)."""
        self.sample("session_failure", **where, during=DURING[during], **failure.facts)
        for letter, status, ms in failure.answers:
            self.sample("session_answer", **where, during=DURING[during], step=letter, status=status, ms=ms)
        self.sample("failure_state", **where, during=DURING[during], **state)
        say(f"a session failed at step {failure.facts['step']} (error {failure.facts['error']}, "
            f"{failure.facts['waited_ms']} ms)")

    def db_login(self, server, database=mf.DB):
        """What probe_db signs in with to a database of server, as (user, password,
        database): fc_both's server in its microVM trusts postgres from the namespace's
        end of the link (make_pg_drive); every other database is reached as the
        application is, with its role and password."""
        if server == "fc_both":
            return "postgres", "", mf.DB
        return mf.ROLE, self.sec.get("db_password", ""), database

    def failure_state(self, ns, server, pg, alive, vm=None, login=None):
        """How a server that failed a session stands, as counts and states only: whether
        its server runs; this VM's load and available memory (vm_state); in its namespace
        ns (None: the machine's own), its application's processes by state, the sockets
        toward the database's port by state and the CPUs' iowait and steal (procstate.py,
        namespace_...); alive is a value or a function that gives it (-1 when it cannot be
        read); for a microVM vm (its console and Firecracker's process), its guest as its
        console shows it and its Firecracker as this VM sees it (guest_state: guest_...,
        fc_...); its database's backends and accepted sessions (db_activity); and a fresh
        connection to the database from ns (probe_db, at probe_host, as login, by default
        db_login's for server and mf.DB), last, so that the
        reads before it do not count its connection. Each part is bounded by PROBE_S
        (procstate's two reads PROCSTATE_AGAIN_S apart within it), and each that cannot be
        read, for whatever reason, a namespace that is gone among them, is recorded as
        unread; nothing it meets escapes it. It runs only once a session has failed."""
        out = {"server_running": -1, **VM_UNREAD, **STATE_UNREAD, **DB_UNREAD, **PROBE_UNREAD,
               **(GUEST_UNREAD if vm else {})}

        def at(name, read):
            def part():
                with in_netns(name):
                    return read()
            return part

        def procstate_counts():
            r = run([sys.executable, "-I", f"{HERE}/procstate.py", "--once", APP_USER, str(mf.PGPORT),
                     str(PROCSTATE_AGAIN_S)], capture=True, check=False, timeout=2 * PROBE_S)
            return state_counts(r.stdout or "", "namespace_")
        def fc_pid():
            proc = getattr(vm, "proc", None)
            return proc.pid if proc is not None else None
        parts = [lambda: {"server_running": int(bool(alive() if callable(alive) else alive))}, vm_state,
                 at(ns or ROOT_NS, procstate_counts)]
        parts += [lambda: guest_state(vm.console, fc_pid())] if vm else []
        parts += [at(ROOT_NS, lambda: db_activity(bounded(pg) if pg is not None else None)),
                  at(ns or ROOT_NS, lambda: probe_db(probe_host(server), login or self.db_login(server)))]
        for part in parts:
            try:
                out.update(part())
            except Exception:  # noqa: BLE001 - a record of what could be read, never the run's verdict
                note(traceback.format_exc())
        return out

    def copy_state(self, c):
        """failure_state of copy c; a cold copy's database in the source's server is the
        copy's by its own name (its forwarder renames nothing)."""
        try:
            pg = copy_pg(c)
        except Exception:  # noqa: BLE001
            pg = None
        vm = c.server if isinstance(c.server, MicroVM) else None
        database = c.name if c.server_method == "cold" and c.method in DB_METHODS else mf.DB
        return self.failure_state(c.ns, c.server_method, pg, lambda: running(c.server), vm,
                                  self.db_login(c.server_method, database))

    def source_state(self, src):
        """failure_state of source src."""
        return self.failure_state(src.ns, src.server, src.pg, lambda: running(src.vm or src.srv), src.vm)

    @property
    def src_db(self):
        """The process source's database, the one stage A's self.pg reaches, as stage B's
        own queries reach it: through its socket, each psql call bounded by QUERY_S."""
        return PgAt(mf.SOCK, mf.DB)

    def seed(self):
        """Stage A's seed (seed_sql) through src_db, so bounded by QUERY_S, with the
        database's fingerprint from before it kept, so that each source can tell whether
        its database holds what the seed wrote (source_rows). False when the database
        fails it or does not answer in time."""
        try:
            self.pre_seed_fp = fingerprint(self.src_db)
            self.src_db.rows(self.seed_sql())
        except DbUnread:
            return False
        return True

    def source_sign_in(self, where, server, key, pg, client, ns=None, srv=None, vm=None):
        """A source's sign-in through client (in network namespace ns, if given), with two
        records of numbers and letters only: before it, how the source's database pg
        compares with golden (source_rows); after it, each step's letter, status, expected
        status, time and whether its count matched (sign_in_step). A sign-in that fails, by
        a request (session_failure) or by its steps, adds failure_state's record of the
        source's server srv (vm: a microVM's). Returns session_ok's verdict, False for a
        failed request."""
        self.sample("source_rows", server=server, **key, **source_rows(pg, self.golden_fp, self.pre_seed_fp))
        rec_key = {"server": server, **key}
        try:
            with in_netns(ns) if ns else contextlib.nullcontext():
                recs = self.sign_in(client)
        except SessionFailed as e:
            self.session_failed("source", rec_key, e, self.failure_state(ns, server, pg, running(srv), vm))
            return self.check("session_steps", False, **where, steps=e.facts["answered"] + 1, failing=1)
        for r in recs:
            self.sample("sign_in_step", **rec_key, during=DURING["source"], **step_record(r))
        ok = self.session_ok(where, recs)
        if not ok:
            self.sample("failure_state", **rec_key, during=DURING["source"],
                        **self.failure_state(ns, server, pg, running(srv), vm))
        return ok

    def keep_session(self, src, client):
        """After src signed in through client: src keeps the client's cookies, and each
        other source on src's database whose kept cookies no longer bring the signed-in
        page takes them too, in case the sign-in ended its session."""
        src.cookies = dict(client.cookies)
        for other in self.sources.values():
            if other is not src and other.pg is src.pg and other.cookies is not None:
                if not self.warm_source(other):
                    other.cookies = dict(src.cookies)

    def new_server(self):
        self.servers += 1
        self.server = SourceServer(self.prof, self.sec, self.private, self.servers)
        return self.server

    def write_versions(self):
        super().write_versions()
        r = run(["criu", "--version"], capture=True, check=False)
        m = re.search(r"Version: (\d+(\.\d+)*)", r.stdout or "")
        lines = [f"criu: {m.group(1) if m else 'not recorded'}"]
        r = run([FC_BIN, "--version"], capture=True, check=False) if os.path.exists(FC_BIN) else None
        m = re.search(r"Firecracker v(\d+(\.\d+)*)", r.stdout or "") if r else None
        lines.append(f"firecracker: {m.group(1) if m else 'not recorded'}")
        lines.append(f"microVM kernel: {FC_KERNEL_VERSION}, sha256 "
                     f"{mf.sha256_file(FC_KERNEL) if os.path.exists(FC_KERNEL) else 'not recorded'}")
        lines.append("application io_uring: off for every server, by a seccomp filter (guest/nouring.py: "
                     "io_uring_setup returns ENOSYS), not by an environment variable")
        lines.append(f"kernel.io_uring_disabled: {nouring.kernel_setting()}")
        set_up = os.path.exists(NEON_MARK)
        lines += [f"neon {label} image: {image if set_up else 'not set up'}" for label, image in NEON_IMAGES]
        lines.append("neon PostgreSQL: 16")
        with open(f"{self.out}/versions.txt", "a") as f:
            f.write("\n".join(lines) + "\n")

    # -- the sources

    def phase_source(self):
        """The prepared database as a running server with the application signed in."""
        pg_root, app_root = self.prof.pg_root, self.prof.app_root
        bsrc = f"{pg_root}/bsrc"
        mf.btrfs_snapshot(f"{pg_root}/golden", bsrc)
        # Slice 1's driver, pg_dump and the copies' checks connect as root through the
        # socket: root may connect as postgres to this copy of the cluster only.
        with open(f"{bsrc}/pg_hba.conf") as f:
            hba = f.read()
        with open(f"{bsrc}/pg_hba.conf", "w") as f:
            f.write("local all postgres peer map=mfb\n" + hba)
        with open(f"{bsrc}/pg_ident.conf", "a") as f:
            f.write("mfb root postgres\nmfb postgres postgres\n")
        self.pg.start(bsrc)
        mf.btrfs_snapshot(f"{app_root}/golden", f"{app_root}/live")
        mf.settle()
        srv = self.new_server()
        srv.start()
        srv.init_pid()
        srv.wait_ready(self.prof.p["ready_path"])
        client = http_client()
        if not self.source_sign_in({"source": 1}, "process", {}, self.src_db, client, srv=srv):
            raise Abort()
        report = nouring.report(srv.pids(), app_uid())
        ok, facts = app_user(report)
        if not self.check("source_app_user", ok, server="process", **facts):
            raise Abort()
        ok, facts = io_uring_off(report)
        if not self.check("source_io_uring_off", ok, server="process", **facts):
            raise Abort()
        src = self.sources["process"] = Source("process")
        src.srv, src.live = srv, f"{app_root}/live"
        src.pg = self.src_db
        self.keep_session(src, client)
        src.fp, fp_ms = timed_fingerprint(src.pg)
        self.source_fp = src.fp
        self.local_buffers = shared_buffers_bytes(self.src_db)
        huge = huge_pages_setting(src.pg)
        self.sample("source", server="process", tables=len(src.fp), connections_held=len(self.src_backends(src)),
                    fingerprint_ms=fp_ms, shared_buffers_mib=self.local_buffers // 2**20,
                    huge_pages_setting=huge, memavailable_mib=meminfo_available() // 2**20)
        self.db_hugetlb_check(huge, server="process")

    def phase_microvms(self):
        """The first fork group's microVM source (fork_groups), booted in a namespace of
        its own and signed in; the forks phase boots the next one once this one is
        stopped. Without /dev/kvm, every microVM server's pairs are reported as
        unavailable."""
        servers = [s for s in FC_SERVERS if any(sv == s for sv, _ in self.pairs)]
        if not servers:
            return
        if not os.path.exists("/dev/kvm"):
            self.drop_server(servers, *NO_KVM)
            return
        # Every measured microVM copy, Neon's too, is restored by Uffd.
        uffd = uffd_ready()
        if not self.check("uffd_ready", uffd["uffd_kernel"] and uffd["uffd_handler"], **uffd):
            self.drop_server(servers, *UFFD_UNREADY)
            return
        os.makedirs(FC_RUN, mode=0o700, exist_ok=True)
        # The Neon phase boots its own fc source.
        groups = fork_groups([p for p in self.pairs if p[1] != NEON])
        if groups and groups[0][0] is not None:
            self.boot_microvm_source(groups[0][0])
        # The fc source signed in on the process source's database: the fingerprint the
        # copies are compared with is taken after it. fc_both's source has a database of
        # its own.
        self.source_fp = self.sources["process"].fp = fingerprint(self.src_db)
        if "fc" in self.sources:
            self.sources["fc"].fp = self.source_fp

    def boot_microvm_source(self, server):
        """server's microVM source, booted on huge pages for its group's copies and signed
        in (start_microvm_source); one whose pool comes up short, or that does not answer
        signed in, is stopped and its pairs, Neon's apart, are reported as unavailable with
        why. Returns whether it runs."""
        k = FC_SERVERS.index(server) + 1
        src = self.sources[server] = Source(server, f"mfbs{k}")
        src.dir = f"{self.prof.app_root}/fcsrc{k}"
        try:
            ok = self.start_microvm_source(src, pool_copies=self.n["copies"])
        except Abort:
            raise
        except PoolShort:
            self.stop_source(self.sources.pop(server))
            self.drop_server([server], *POOL_SHORT, neon=False)
            return False
        except Exception:  # noqa: BLE001
            note(traceback.format_exc())
            ok = False
        if not self.check("microvm_source_ready", ok, server=server):
            self.stop_source(src)
            del self.sources[server]
            self.drop_server([server], "the microVM source did not answer signed in", FC_SOURCE_COMMAND,
                             neon=False)
        return bool(ok)

    def drop_server(self, servers, reason, command, neon=True):
        """The pairs of servers (with neon, their Neon pairs too) reported as unavailable."""
        self.drop_pairs([p for p in self.pairs if p[0] in servers and (neon or p[1] != NEON)], reason, command)

    def drop_pairs(self, pairs, reason, command):
        for sv, m in pairs:
            self.sample("unavailable", server=sv, method=m, rep=0, copy=0, sqlstate="none", reason=reason,
                        command=command)
        self.pairs = tuple(p for p in self.pairs if p not in pairs)

    def cfg_drive_files(self, server, app_root):
        """A microVM source's configuration drive files, its diagnostics by the run's mode."""
        return fc_cfg_files(self.prof, self.sec, server, app_root, DIAGNOSTICS[self.mode])

    def open_source_ns(self, src):
        """src's namespace, with the link to its microVM; aborts the run unless its route
        out is closed (source_route_closed)."""
        netns("create", src.ns, "tap")
        r = netns("check", src.ns, "tap", check=False)
        with open(f"{self.private}/net-{src.ns}-source.txt", "w") as f:
            f.write(r.stdout + (r.stderr or ""))
        ok, facts = copy_route_facts(r.stdout, r.returncode, taps=1)
        if not self.check("source_route_closed", ok, server=src.server, **source_key(src), **facts):
            raise Abort()

    def build_source_drives(self, server, folder):
        """server's microVM drives (FC_DRIVES) in folder: a reflink of the root
        filesystem, the application from a snapshot of its golden copy, fc_both's database
        (make_pg_drive) and the configuration drive. Returns the database's data
        directory's bytes (0 for fc)."""
        app_root = self.prof.app_root
        run(["cp", "--reflink=always", FC_ROOTFS, f"{folder}/rootfs.ext4"])
        stage = f"{app_root}/fcstage"
        remove_tree(stage)
        os.makedirs(stage, mode=0o700)
        try:
            mf.btrfs_snapshot(f"{app_root}/golden", f"{stage}/live")
            make_ext4(f"{stage}/live", f"{folder}/app.ext4", 256)
            remove_tree(f"{stage}/live")
            data_bytes = self.make_pg_drive(f"{folder}/pg.ext4") if server == "fc_both" else 0
            cfg = f"{stage}/cfg"
            os.makedirs(cfg)
            shutil.copy(f"{HERE}/fc-init.sh", f"{cfg}/init.sh")
            shutil.copy(f"{HERE}/nsfwd.py", f"{cfg}/nsfwd.py")
            shutil.copy(f"{HERE}/nouring.py", f"{cfg}/nouring.py")
            shutil.copy(f"{HERE}/procstate.py", f"{cfg}/procstate.py")
            for name, text in self.cfg_drive_files(server, app_root).items():
                with open(f"{cfg}/{name}", "w") as f:
                    f.write(text)
            make_ext4(cfg, f"{folder}/cfg.ext4", 16)
        finally:
            remove_tree(f"{stage}/live")
            shutil.rmtree(stage, ignore_errors=True)
        return data_bytes

    def source_vm(self, src, config, console):
        """src's microVM, not yet started: config as its vm.json, its forwarders (fc's to
        the database at src.db_port, and the application's inside the namespace) and its
        MicroVM, whose console is console."""
        with open(f"{src.dir}/vm.json", "w") as f:
            json.dump(config, f)
        if src.server == "fc":
            src.fwds.append(self.start_forwarder(src.ns, f"{FC_HOST}:{mf.PGPORT}", str(src.db_port)))
        src.fwds.append(self.start_forwarder(src.ns, f"127.0.0.1:{mf.APP_PORT}", f"{FC_GUEST}:{FC_RELAY_PORT}",
                                             inside=True))
        src.vm = MicroVM(src.ns, src.dir, f"{FC_RUN}/{src.ns}.sock", console)

    def start_microvm_source(self, src, huge_pages=False, pool_copies=None):
        """Builds the microVM's drives, boots it, waits for its ready page and signs in.
        Returns whether the session passed. A Neon source's database answers at
        src.db_port and is reached through src.pg. With huge_pages, its memory, rounded
        up to whole 2 MiB pages, is on huge pages, which must be reserved first
        (huge_pool): with pool_copies (the measured path's), by reserve_pool for the
        source and that many live copies, which raises PoolShort when the pool comes up
        short; without it (the restore diagnostic's), by the caller."""
        server = src.server
        key = source_key(src)
        huge_pages = huge_pages or pool_copies is not None
        self.open_source_ns(src)
        remove_tree(src.dir)
        os.makedirs(src.dir, mode=0o700)
        data_bytes = self.build_source_drives(server, src.dir)
        vcpus, mem_mib = fc_machine(server, self.local_buffers if server == "fc_both" else 0, data_bytes)
        if huge_pages:
            mem_mib = mib_2m(mem_mib)
        if pool_copies is not None:
            self.reserve_pool(src, mem_mib, pool_copies)
        self.source_vm(src, fc_config(server, vcpus, mem_mib, huge_pages), f"{self.private}/fc-{src.ns}.log")
        pg = src.pg or (self.src_db if server == "fc" else PgAt(FC_GUEST, mf.DB, ns=src.ns))
        t0 = time.monotonic()
        src.vm.start("--config-file", "vm.json")
        t_ready = self.wait_ready(src, pg, t0)
        self.sample("boot", server=server, **key, ready_ms=round((t_ready - t0) * 1000, 1))
        client = http_client()
        if not self.source_sign_in({"source": server, **key}, server, key, pg, client, ns=src.ns, srv=src.vm,
                                   vm=src.vm):
            return False
        report = self.console_report(src.vm)
        ok, facts = app_user(report)
        if not self.check("source_app_user", ok, server=server, **key, **facts):
            return False
        ok, facts = io_uring_off(report)
        if not self.check("source_io_uring_off", ok, server=server, **key, **facts):
            return False
        src.pg = pg
        self.keep_session(src, client)
        src.fp, fp_ms = timed_fingerprint(src.pg)
        huge = huge_pages_setting(src.pg)
        self.sample("source", server=server, **key, tables=len(src.fp), connections_held=len(self.src_backends(src)),
                    fingerprint_ms=fp_ms, vcpus=vcpus, mem_mib=mem_mib, data_mib=round(data_bytes / 2**20, 1),
                    huge_pages_setting=huge, memavailable_mib=meminfo_available() // 2**20)
        self.db_hugetlb_check(huge, server=server, **key)
        return True

    def reserve_pool(self, src, mem_mib, copies):
        """The pool of huge pages for measured source src of mem_mib and copies live
        copies of its bound (copy_bound_mib, pool_pages), reserved by fill_pool and checked
        as huge_pool_reserved with the pool's state then (pool_state); a pool that comes up
        short is released and raises PoolShort."""
        size = meminfo_value("Hugepagesize")
        bound = copy_bound_mib(mem_mib, self.copy_max_kib.get(src.server), COPY_BOUND_MARGIN[src.server])
        need = pool_pages(mem_mib, copies, bound)
        if size == HUGE_PAGE_KIB:
            facts = fill_pool(need)
        else:
            facts = {"reserved": 0, "tries": 0, "cache_dropped": 0, "memavailable_mib": -1}
        if not self.check("huge_pool_reserved", facts["reserved"] >= need, server=src.server, **source_key(src),
                          needed=need, **facts, size_kib=size, mem_mib=mem_mib, copies=copies, bound_mib=bound,
                          **pool_state(None, [])):
            huge_pool(0)
            raise PoolShort("the huge page pool came up short")
        src.bound_mib = bound

    @staticmethod
    def console_report(vm, wait_s=30):
        """fc-init.sh's io_uring report from vm's console, waiting up to wait_s for it."""
        deadline = time.monotonic() + wait_s
        while True:
            with contextlib.suppress(OSError), open(vm.console, errors="replace") as f:
                facts = parse_io_uring_report(f.read())
                if facts is not None:
                    return facts
            if time.monotonic() >= deadline or not vm.alive():
                return None
            time.sleep(0.5)

    def make_pg_drive(self, img):
        """fc_both's database drive: a snapshot of the golden data directory that listens
        on the microVM's link too, where postgres from the namespace's end may connect.
        Returns the data directory's bytes."""
        stage = f"{self.prof.pg_root}/fcstage"
        remove_tree(stage)
        os.makedirs(stage, mode=0o700)
        try:
            data = f"{stage}/pgdata"
            mf.btrfs_snapshot(f"{self.prof.pg_root}/golden", data)
            with open(f"{data}/postgresql.conf", "a") as f:
                f.write(f"listen_addresses = '127.0.0.1,{FC_GUEST}'\n")
            with open(f"{data}/pg_hba.conf") as f:
                hba = f.read()
            with open(f"{data}/pg_hba.conf", "w") as f:
                f.write(f"host all postgres {FC_HOST}/32 trust\n" + hba)
            return make_ext4(stage, img, 512)
        finally:
            remove_tree(f"{stage}/pgdata")
            shutil.rmtree(stage, ignore_errors=True)

    def wait_ready(self, src, pg, t0):
        """The time src's microVM answered its ready page, by t0 + FC_READY_S. A wait that
        fails records how it went (ready_failure, ready_facts) and how the source stood
        then (failure_state, during "ready", with pg as its database), and raises its
        NotReady."""
        try:
            with in_netns(src.ns):
                return self.wait_ready_at(src.vm, t0 + FC_READY_S)
        except NotReady as e:
            where = {"server": src.server, **source_key(src)}
            self.sample("ready_failure", **where, **ready_facts(**e.wait))
            self.sample("failure_state", **where, during=DURING["ready"],
                        **self.failure_state(src.ns, src.server, pg, lambda: running(src.vm), src.vm))
            raise

    def wait_ready_at(self, vm, deadline):
        """The ready page through the namespace the calling thread is in, while vm runs;
        NotReady when vm ends first or the deadline passes. Every request ends by the
        deadline, and an answer that comes after it is not in time, never ready."""
        client = http_client()
        t0 = time.monotonic()
        wait = ready_facts()

        def not_ready(msg, vm_running):
            return NotReady(msg, {**wait, "vm_running": vm_running,
                                  "waited_ms": round((time.monotonic() - t0) * 1000)})
        while time.monotonic() < deadline:
            if not vm.alive():
                raise not_ready("the microVM ended before it was ready", 0)
            wait["attempts"] += 1
            try:
                status, _, _, _ = client.request("GET", self.prof.p["ready_path"], deadline=deadline)
                if time.monotonic() >= deadline:   # an answer after the deadline is not in time
                    wait["last_error"] = 1
                    break
                if status == 200:
                    return time.monotonic()
                wait["answered"] += 1
                wait["last_status"] = status
            except REQUEST_ERRORS as e:
                wait["last_error"] = request_error(e)
            time.sleep(0.02)
        raise not_ready("the microVM was not ready in time", int(bool(vm.alive())))

    def stop_source(self, src):
        if src.srv is not None and src.srv is not self.server:
            src.srv.stop()
        if src.vm:
            src.vm.stop()
        for p in src.fwds:
            p.kill()
            p.wait()
        src.fwds = []
        if src.ns:
            for pid in netns_pids(src.ns):
                with contextlib.suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGKILL)
            run(["ip", "netns", "delete", src.ns], check=False, capture=True)
        if src.dir:
            remove_tree(src.dir)
        if src.live and src.srv is not self.server:
            remove_tree(src.live)
        if src.nfork is not None and self.neon is not None:
            # The source's branch and compute; the copies' are removed before it.
            with contextlib.suppress(Exception):
                src.nfork.driver.close()
            self.neon.drop(src.nfork)
        if src.bound_mib is not None:
            # A measured source's pool, released before the next group's is reserved; what
            # it still holds then (pool_total) is held by no source.
            huge_pool(0)
            src.bound_mib = None
            self.sample("pool", server=src.server, **source_key(src), at="stopped", **pool_state(None, []))

    def stop_sources(self):
        for name in [n for n in self.sources if n != "process"]:
            try:
                self.stop_source(self.sources.pop(name))
            except Exception:  # noqa: BLE001
                note(traceback.format_exc())

    def source_of(self, server, method=None):
        if method == NEON:
            return self.sources[NEON_SOURCES[server]]
        return self.sources[server if server in FC_SERVERS else "process"]

    @staticmethod
    def at(src):
        return in_netns(src.ns) if src.ns else contextlib.nullcontext()

    def src_pairs(self, src):
        """The source's connections to its database, as (local, peer): the process
        source's from its tree, fc's from its namespace's end, fc_both's as (backend pid,
        client port) in its own server."""
        if src.server == "process":
            where = ["ip", "netns", "exec", src.ns] if src.ns else []
            r = run([*where, "ss", "-Htnp", "state", "established"], capture=True, check=False)
            return ss_pairs(r.stdout, mf.PGPORT, src.srv.pids())
        if src.server == "fc":
            return fc_db_pairs(run(["ip", "netns", "exec", src.ns, "ss", "-Htn", "state", "established"],
                                   capture=True, check=False).stdout)
        return {(r[0], r[1]) for r in self.app_backends(src.pg)}

    def live_clusters(self, src, current):
        """The clusters live when copy current is forked, as (whose, how it is reached): the
        source's database server, and each earlier copy's that has one of its own (a copy
        made in the source's server is a database of the source's cluster)."""
        return ([(src, src.pg)]
                + [(c, copy_pg(c)) for c in self.live if c is not current and c.method not in DB_METHODS])

    def drop_cluster(self, pg):
        """The pairs still to run whose source's database is in pg's server, reported as
        unavailable (SOURCE_UNREAD): the pairs of other servers go on."""
        def needs(pair):
            try:
                src = self.source_of(*pair)
            except KeyError:   # a source not made yet (Neon's, before its phase)
                return False
            return src.pg is not None and cluster_of(src.pg) == cluster_of(pg)
        self.drop_pairs([p for p in self.pairs if needs(p)], *SOURCE_UNREAD)

    def src_backends(self, src):
        """The database backends that serve the source's connections (a Neon source's
        compute serves no other application)."""
        if src.server == "fc_both" or src.neon:
            return sorted(int(r[0]) for r in self.app_backends(src.pg))
        if src.server == "process":
            pairs = self.src_pairs(src)
        else:
            # fc's connections reach the server through its forwarder, from the root namespace.
            r = run(["ss", "-Htnp", "state", "established"], capture=True, check=False)
            pairs = ss_pairs(r.stdout, mf.PGPORT, [src.fwds[0].pid])
        return backends_of(self.app_backends(self.src_db), pairs)

    @staticmethod
    def app_backends(pg, db=mf.DB):
        """(pid, client port) of the application's backends on database db of pg's server."""
        return pg.rows(f"SELECT pid, coalesce(client_port, -1) FROM pg_stat_activity WHERE usename = '{mf.ROLE}' "
                       f"AND datname = '{db}' AND backend_type = 'client backend'", db="postgres")

    def warm_source(self, src):
        """A request for the signed-in page at the source with its kept cookies, so that its
        pool holds connections at the fork. Returns whether the page came, that is, whether
        the source still keeps the session; the cookies it sets are kept."""
        client = http_client()
        client.cookies = dict(src.cookies)
        try:
            with self.at(src):
                status, _, body, _ = client.request("GET", self.ws_path(),
                                                    headers={"Accept": self.ws_step.get("accept", "*/*")})
        except (OSError, http.client.HTTPException):
            note(traceback.format_exc())
            return False
        if not self.ws_ok(status, body):
            return False
        src.cookies = dict(client.cookies)
        return True

    def ws_path(self):
        return session_http.substitute(self.ws_step["path"], {"BASE_URL": mf.BASE_URL, **self.creds})

    def ws_ok(self, status, body):
        spec = self.ws_step.get("items")
        return page_ok(status, session_http.count_items(spec, body), self.ws_step.get("expect_status", 200),
                       spec.get("expect") if spec else None)

    # -- the copies

    def phase_forks(self):
        logs = f"{self.private}/bench"
        os.makedirs(logs, exist_ok=True)
        C, self.bench = make_bench(self.prof.pg_root, logs, self.sec["db_password"])
        self.src_target = C.Target(self.bench.src, mf.DB, "source")
        os.makedirs(COPY_SOCK, exist_ok=True)
        os.makedirs(CRIU_IMG, mode=0o700, exist_ok=True)
        try:
            for k, (server, pairs) in enumerate(fork_groups([p for p in self.pairs if p[1] != NEON]), start=1):
                if server is not None and server not in self.sources:
                    # One microVM source at a time: the group before's is stopped first.
                    self.stop_sources()
                    self.boot_microvm_source(server)
                t0 = time.monotonic()
                pairs = [p for p in pairs if p in self.pairs]   # not dropped since
                self.fork_pairs(pairs)
                self.sample("fork_group", group=k, server=server or "none", pairs=len(pairs),
                            start_s=round(t0 - self.t_start, 1), end_s=round(time.monotonic() - self.t_start, 1))
        finally:
            self.remove_copies()
            self.bench.driver.close()
            self.stop_sources()

    def fork_pairs(self, pairs):
        for rep in range(1, self.n["reps"] + 1):
            for server, method in rotated(pairs, rep) if pairs else ():
                if (server, method) in self.pairs:   # not dropped during the run (drop_cluster)
                    self.fork_method(server, method, rep)

    def remove_copies(self):
        for c in reversed(list(self.live)):
            if not c.left:
                try:
                    self.remove_copy(c)
                except Exception:  # noqa: BLE001
                    note(traceback.format_exc())

    # -- Neon

    def phase_neon(self):
        """The Neon pairs: slice 1's stack up, the source's database loaded into its main
        compute, a Neon source for each kind of server the pairs need, then the copies. A
        step that fails before the copies reports the pairs it leaves as unavailable."""
        pairs = [p for p in self.pairs if p[1] == NEON]
        if not pairs:
            return
        if not os.path.exists(NEON_MARK):
            try:
                with open(NEON_FAILED) as f:
                    text = f.read()
            except OSError:
                text = ""
            self.drop_pairs(pairs, NEON_SETUP, neon_setup_command(text))
            return
        C, N = load_neon(self.sec["db_password"])
        self.neon = neon_env(N, self.private)
        try:
            step = "up"
            try:
                main = self.neon.up()
                step = "load"
                self.neon_golden(N, main)
            except Abort:
                raise
            except Exception:  # noqa: BLE001
                note(traceback.format_exc())
                self.drop_pairs(pairs, *NEON_STEPS[step])
                return
            for name in ("neon-process", "neon-fc"):
                want = [p for p in self.pairs if p[1] == NEON and NEON_SOURCES[p[0]] == name]
                if not want:
                    continue
                if name == "neon-fc" and not os.path.exists("/dev/kvm"):
                    self.drop_pairs(want, *NO_KVM)
                    continue
                src = self.sources[name] = Source("process" if name == "neon-process" else "fc", NEON_NS[name],
                                                  neon=True)
                try:
                    ok = self.start_neon_source(C, N, src)
                except Abort:
                    raise
                except PoolShort:
                    self.stop_source(self.sources.pop(name))
                    self.drop_pairs(want, *POOL_SHORT)
                    continue
                except Exception:  # noqa: BLE001
                    note(traceback.format_exc())
                    ok = False
                if not self.check("neon_source_ready", ok, server=src.server, method=NEON):
                    self.stop_source(self.sources.pop(name))
                    self.drop_pairs(want, *NEON_STEPS["source"])
            self.fork_pairs([p for p in self.pairs if p[1] == NEON])
        finally:
            self.remove_copies()
            self.stop_sources()
            try:
                self.neon.down()
            except Exception:  # noqa: BLE001
                note(traceback.format_exc())
            self.neon = None

    def neon_golden(self, N, main):
        """The source's database in Neon's main compute, owned by the application's role
        as in the source, its golden timeline settled, the main compute stopped."""
        admin = NeonPg(N.MAIN_PORT, "postgres")
        password = self.sec["db_password"].replace("'", "''")
        admin.rows(f'CREATE ROLE "{mf.ROLE}" LOGIN PASSWORD \'{password}\'')
        admin.rows(f'CREATE DATABASE "{mf.DB}" OWNER "{mf.ROLE}"')
        t0 = time.monotonic()
        with open(f"{self.private}/neon-pg_dump.txt", "w") as err:
            dump = subprocess.Popen(["runuser", "-u", "postgres", "--", f"{mf.PGBIN}/pg_dump", "-h", mf.SOCK, "-p",
                                     str(mf.PGPORT), "-Fc", mf.DB], stdout=subprocess.PIPE, stderr=err)
            restore = subprocess.run([f"{mf.PGBIN}/pg_restore", "-h", "127.0.0.1", "-p", str(N.MAIN_PORT), "-U",
                                      NEON_USER, "-d", mf.DB], stdin=dump.stdout, capture_output=True, text=True,
                                     env=dict(os.environ, PGPASSWORD=NEON_USER))
            dump.stdout.close()
            dump_rc = dump.wait()
        with open(f"{self.private}/neon-pg_restore.txt", "w") as f:
            f.write(restore.stderr or "")
        if dump_rc != 0:
            raise RuntimeError("pg_dump of the source's database failed")
        # settled as the golden copy of the other methods (README.md, Database conditions)
        main.q(mf.DB, "VACUUM (FREEZE, ANALYZE)")
        main.checkpoint()
        self.neon.settle([(main, self.neon.golden)])
        self.neon.compose("stop", "compute1")
        self.sample("neon_golden", load_ms=round((time.monotonic() - t0) * 1000, 1),
                    restore_errors=sum(1 for line in (restore.stderr or "").splitlines() if "error:" in line))

    def start_neon_source(self, C, N, src):
        """A branch of the golden timeline with a compute of its own, and the source's
        server on it: in a namespace of its own (process) or as a microVM (fc), signed in.
        Returns whether it answered signed in."""
        env = self.neon
        port = env.next_port
        env.next_port += 1
        src.db_port = port
        src.nfork = N.NFork(env.branch(env.golden), "nsrc1" if src.server == "process" else "nsrc2", port)
        r = env.start_compute(src.nfork)
        if r.returncode:
            note(f"docker run of a Neon source compute failed: {(r.stderr or '')[-1000:]}")
            return False
        if C.first_answer(src.nfork.target, C.mono_ns() + FC_READY_S * 10**9, alive=lambda: env.alive(src.nfork),
                          sql="SELECT 1") is None:
            return False
        env.connect(src.nfork)
        src.pg = NeonPg(port, mf.DB)
        ok, facts = buffers_facts(shared_buffers_bytes(src.pg), self.local_buffers)
        if not self.check("neon_buffers_match", ok, server=src.server, method=NEON, **facts):
            return False
        if src.server == "fc":
            src.dir = f"{self.prof.app_root}/fcsrc4"
            return self.start_microvm_source(src, pool_copies=self.n["copies"])
        return self.start_neon_process_source(src)

    def start_neon_process_source(self, src):
        """The source's server, started as phase_source starts it, in network namespace
        src.ns, from a folder of its own, its database Neon's through a forwarder."""
        key = source_key(src)
        netns("create", src.ns)
        r = netns("check", src.ns, check=False)
        with open(f"{self.private}/net-{src.ns}-source.txt", "w") as f:
            f.write(r.stdout + (r.stderr or ""))
        ok, facts = copy_route_facts(r.stdout, r.returncode)
        if not self.check("source_route_closed", ok, server="process", **key, **facts):
            raise Abort()
        src.live = f"{self.prof.app_root}/nlive"
        remove_tree(src.live)
        mf.btrfs_snapshot(f"{self.prof.app_root}/golden", src.live)
        src.fwds.append(self.start_forwarder(src.ns, str(mf.PGPORT), str(src.db_port)))
        self.servers += 1
        srv = src.srv = SourceServer(self.prof, self.sec, self.private, self.servers)
        srv.live = src.live
        with in_netns(src.ns):
            srv.start()
            srv.init_pid()
            srv.wait_ready(self.prof.p["ready_path"])
        client = http_client()
        if not self.source_sign_in({"source": "process", **key}, "process", key, src.pg, client, ns=src.ns,
                                   srv=srv):
            return False
        report = nouring.report(srv.pids(), app_uid())
        for cid, rule in (("source_app_user", app_user), ("source_io_uring_off", io_uring_off)):
            ok, facts = rule(report)
            if not self.check(cid, ok, server="process", **key, **facts):
                return False
        self.keep_session(src, client)
        src.fp, fp_ms = timed_fingerprint(src.pg)
        huge = huge_pages_setting(src.pg)
        self.sample("source", server="process", **key, tables=len(src.fp),
                    connections_held=len(self.src_backends(src)), fingerprint_ms=fp_ms,
                    huge_pages_setting=huge, memavailable_mib=meminfo_available() // 2**20)
        self.db_hugetlb_check(huge, server="process", **key)
        return True

    def fork_method(self, server, method, rep):
        """Up to `copies` copies by one server method and one database method, the write
        test over the first two, then the source once more; every copy is removed before
        the next pair."""
        src = self.source_of(server, method)
        answered = []
        try:
            for k in range(1, self.n["copies"] + 1):
                try:
                    c, status = self.make_copy(server, method, rep, k)
                except DbUnread:
                    # A database of the pair that fails a query or does not answer within
                    # QUERY_S fails the copy's own-database check; the pair goes on.
                    self.check("copy_own_database", False, server=server, method=method, rep=rep, copy=k,
                               db_read=0, unread_where=UNREAD_WHERE["fork"])
                    break
                if status != "answered":
                    break
                answered.append(c)
            if len(answered) >= 2:
                self.write_test(src, answered[0], answered[1])
            self.source_still_serves(src, {"server": server, "method": method, "rep": rep})
        finally:
            for c in reversed(list(self.live)):
                if (self.fault == "copy_left" and not self.fault_left_done and method in CLUSTER_METHODS
                        and c is self.live[-1]):
                    # The fault: the last copy is not removed, here or at the end.
                    c.left = self.fault_left_done = True
                    say("fault: a copy is left running")
                if not c.left:
                    self.remove_copy(c)
        state = self.cleanup_state()
        if not self.check("copies_cleaned", cleaned(state), server=server, method=method, rep=rep, **state):
            raise Abort()

    def source_still_serves(self, src, where):
        """The session's steps at the source on its kept cookies, with no sign-in, which
        could end them; a request that fails fails the check and is recorded, and the
        pair goes on to its cleanup."""
        traced = Traced(http_client())
        traced.cookies = dict(src.cookies)
        try:
            with self.at(src):
                recs = session_http.run_session(self.prof.p, mf.BASE_URL, self.creds, between=traced.between,
                                                client=traced, login=False)
        except REQUEST_ERRORS as e:
            failure = traced.failed(e)
            self.session_failed("steps", where, failure, self.source_state(src))
            self.check("source_still_serves", False, **where, steps=failure.facts["answered"] + 1, failing=1)
            return
        src.cookies = dict(traced.cookies)
        bad = sum(1 for r in recs if not page_ok(r["status"], r["items"], r["expect_status"], r["expect_items"]))
        if not self.check("source_still_serves", bad == 0, **where, steps=len(recs), failing=bad):
            self.sample("failure_state", **where, during=DURING["steps"], **self.source_state(src))

    def make_copy(self, server, method, rep, k):
        """One copy, timed from the fork command to the signed-in page. Returns the copy
        and "answered", "refused" (a refusal that is a result) or "failed"."""
        c = Copy(server, method, rep, k)
        self.live.append(c)
        src = self.source_of(server, method)
        fc = server in FC_SERVERS
        tap = ["tap"] if fc else []
        where = {"server": server, "method": method, "rep": rep, "copy": k}
        tag = f"{server}-{method}-{rep}-{k}"
        netns("create", c.ns, *tap)
        if self.fault == "copy_route_open" and not self.fault_route_done:
            self.fault_route_done = True
            say("fault: a copy's route is left open")
            netns("fault-open", c.ns)
        r = netns("check", c.ns, *tap, check=False)
        with open(f"{self.private}/net-{c.ns}-{tag}.txt", "w") as f:
            f.write(r.stdout + (r.stderr or ""))
        ok, facts = copy_route_facts(r.stdout, r.returncode, taps=len(tap))
        if not self.check("copy_route_closed", ok, **where, **facts):
            raise Abort()
        self.copy_forwarders(c)
        states = []
        for whose, pg in self.live_clusters(src, c):
            try:
                states.append(maintenance_state(pg))
            except DbUnread:
                # A cluster that fails the read or does not answer within QUERY_S fails the
                # check with its state; the source's ends the pairs that need it, an
                # earlier copy's this copy; the rest of the run goes on.
                self.check("no_maintenance", False, **where, **maintenance_facts(states)[1], db_read=0,
                           unread_where=UNREAD_WHERE["maintenance"], source_cluster=int(whose is src))
                self.sample("failure_state", **where, during=DURING["maintenance"],
                            **(self.source_state(src) if whose is src else self.copy_state(whose)))
                if whose is src:
                    self.drop_cluster(pg)
                return c, "failed"
        ok, facts = maintenance_facts(states)
        if not self.check("no_maintenance", ok, **where, **facts):
            raise Abort()
        mf.settle()
        mem0, used0 = meminfo_available(), fs_used()
        # A copy is timed with the session from before the fork: a source that no longer
        # keeps it fails the pair here, and no sign-in is ever timed.
        if not self.check("source_session_kept", self.warm_source(src), **where):
            return c, "failed"
        before = (self.src_pairs(src), self.src_backends(src))
        self.check("source_holds_connections", len(before[1]) >= 1, **where, held=len(before[1]))
        if method != NEON:
            drv = self.bench.driver
            drv.last = drv.sqlstate = None
            self.bench.next_port = mf.PGPORT
        if fc:
            return self.make_fc_copy(c, src, where, tag, before, (mem0, used0))
        return self.make_process_copy(c, src, where, tag, before, (mem0, used0))

    def copy_forwarders(self, c):
        """What leads a copy's server to its database. A database in the source's server is
        reached through a forwarder from the copy's namespace; a restored server asks for
        the source's database by name, which the forwarder renames to the copy's. A Neon
        copy's compute is reached through a forwarder to its port. A microVM
        reaches its namespace's end of the link, which leads there, or to the copy's own
        server in the namespace; its page is relayed to the source's address there."""
        rename = f"{mf.DB}={c.name}"
        if c.method == NEON:
            # The port the copy's compute will be published on.
            port = str(self.neon.next_port)
            if c.server_method in ("cold", "criu"):
                c.fwds.append(self.start_forwarder(c.ns, str(mf.PGPORT), port))
                return
            c.fwds.append(self.start_forwarder(c.ns, f"{FC_HOST}:{mf.PGPORT}", port))
            c.fwds.append(self.start_forwarder(c.ns, f"127.0.0.1:{mf.APP_PORT}", f"{FC_GUEST}:{FC_RELAY_PORT}",
                                               inside=True))
            return
        if c.server_method in ("cold", "criu"):
            if c.method in DB_METHODS:
                c.fwds.append(self.start_forwarder(c.ns, str(mf.PGPORT), str(mf.PGPORT),
                                                   rename if c.server_method == "criu" else None))
            return
        if c.method in DB_METHODS:
            c.fwds.append(self.start_forwarder(c.ns, f"{FC_HOST}:{mf.PGPORT}", str(mf.PGPORT), rename))
        elif c.method in CLUSTER_METHODS:
            c.fwds.append(self.start_forwarder(c.ns, f"{FC_HOST}:{mf.PGPORT}", f"127.0.0.1:{mf.PGPORT}", inside=True))
        c.fwds.append(self.start_forwarder(c.ns, f"127.0.0.1:{mf.APP_PORT}", f"{FC_GUEST}:{FC_RELAY_PORT}", inside=True))

    def fork_database(self, c):
        """The copy's database by slice 1's method, by the same path for every kind of
        server: a database in the source's server and a Neon branch are made and first
        answered from the root namespace, where that server is and where the computes'
        ports are published; a second server is started and first answered in the copy's
        namespace. Returns (ran, milliseconds or None, error text)."""
        with in_netns(c.ns if c.method in CLUSTER_METHODS else ROOT_NS):
            return self.fork_database_here(c)

    def fork_database_here(self, c):
        if c.method == NEON:
            try:
                c.fork, elapsed_ns, err = self.neon.fork(self.source_of(c.server_method, NEON).nfork, c.name,
                                                         deadline_s=DEADLINE_S)
            except Exception:  # noqa: BLE001
                c.fork, elapsed_ns, err = None, None, traceback.format_exc()
            ran = c.fork is not None and err is None
            return ran, (round(elapsed_ns / 1e6, 1) if ran else None), err
        drv = self.bench.driver
        try:
            c.fork, elapsed_ns, err = self.bench.fork(c.method, self.src_target, c.name, deadline_s=DEADLINE_S)
        except Exception:  # noqa: BLE001
            # A statement slice 1 sends outside its own error handling (the setting).
            if drv.sqlstate is None:
                raise
            c.fork, elapsed_ns, err = None, None, traceback.format_exc()
        ran = c.fork is not None and err is None
        return ran, (round(elapsed_ns / 1e6, 1) if ran else None), err

    def method_outcome(self, c, where, tag, ran, err):
        """The method_outcome check; a method that did not run is reported. Returns the
        status make_copy returns, or None when the method ran."""
        sqlstate, last = (None, None) if c.method == NEON else (self.bench.driver.sqlstate, self.bench.driver.last)
        self.check("method_outcome", outcome_ok(c.method, ran, sqlstate), **where, ran=int(ran))
        if ran:
            return None
        note(f"{tag}: {sqlstate} {last}\n{err}")
        self.sample("unavailable", **where, sqlstate=sqlstate or "none", reason=public_reason(sqlstate),
                    command=public_command(c.method, sqlstate, last))
        return "refused" if outcome_ok(c.method, False, sqlstate) else "failed"

    def make_process_copy(self, c, src, where, tag, before, base):
        app_root = self.prof.app_root
        img = f"{CRIU_IMG}/{c.name}"
        if c.server_method == "criu":
            os.makedirs(img)
        res = {"answered": False}
        made = (None, 0)
        t0 = t_capture = time.monotonic()
        if c.server_method == "criu":
            # In the source's network namespace: CRIU dumps a tree in its own.
            with self.at(src):
                dump_rc = run(criu_dump_cmd(src.srv.init, img), capture=True, check=False,
                              env=criu_dump_env()).returncode
            t_capture = time.monotonic()
            if dump_rc != 0:
                self.keep_criu_logs(img, tag)
                return self.server_failed(c, where, "dump", dump_rc)
        with in_netns(c.ns):
            mf.btrfs_snapshot(src.live, f"{app_root}/{c.name}")
            t_files = time.monotonic()
            ran, db_ms, err = self.fork_database(c)
            if ran:
                t_db = time.monotonic()
                if c.server_method == "cold":
                    c.server = CopyServer(self.prof, self.sec, f"{app_root}/{c.name}",
                                          c.name if c.method in DB_METHODS else mf.DB,
                                          f"{self.private}/server-{tag}.log")
                    c.server.start()
                else:
                    c.restored_at = t_db
                    made = self.criu_restore(c, img, f"{self.private}/server-{tag}.log")
                    c.server = made[0]
                t_server = time.monotonic()
                if c.server:
                    res = self.wait_page(c, t0 + DEADLINE_S, src)
        status = self.method_outcome(c, where, tag, ran, err)
        if status:
            return c, status
        if c.server is None:
            self.keep_criu_logs(img, tag)
            return self.server_failed(c, where, "restore", made[1])
        if c.server_method == "criu":
            self.check("server_made", True, **where, step="restore", exit=0)
        if not self.check("copy_answered", res["answered"], **where, not_ok_responses=res.get("not_ok", 0)):
            return c, "failed"
        extra = {}
        if c.server_method == "criu":
            r = netns("restored", c.ns, str(mf.APP_PORT), check=False)
            with open(f"{self.private}/net-{c.ns}-{tag}-restored.txt", "w") as f:
                f.write(r.stdout + (r.stderr or ""))
            ok, facts = restored_route_facts(r.stdout, r.returncode)
            if not self.check("restored_route_closed", ok, **where, **facts):
                raise Abort()
            extra = {"capture_ms": round((t_capture - t0) * 1000, 1), "restore_ms": round((t_server - t_db) * 1000, 1),
                     "image_bytes": self.keep_criu_logs(img, tag)}
            shutil.rmtree(img, ignore_errors=True)
            listing = run(["ip", "netns", "exec", c.ns, "ss", "-Htn", "state", "established"],
                          capture=True, check=False).stdout
            extra.update(fork_facts(before[0], self.src_pairs(src), ss_pairs(listing, mf.PGPORT), before[1],
                                    self.src_backends(src), db_side=db_end_pairs(listing, mf.PGPORT)))
            c.restored_ports = restored_ports(c.server_method, before[0])
        c.pg = copy_pg(c)
        return self.record_copy(c, src, where, res, base, t0, t_db, files_ms=round((t_files - t_capture) * 1000, 1),
                                db_ms=db_ms, **extra)

    def make_fc_copy(self, c, src, where, tag, before, base):
        """A Full snapshot of the paused source microVM and reflinks of its drives in the
        copy's folder, the source resumed; then the copy's database (fc) and the snapshot
        restored by a Firecracker of the copy's own in the copy's namespace, its memory
        on 2 MiB huge pages placed by a uffd handler of its own from the snapshot's
        memory file, within its bound in the source's pool (src.bound_mib). Its sample
        has Firecracker's and the handler's faults and memory when the page came
        (proc_memory)."""
        cdir = f"{self.prof.app_root}/{c.name}"
        os.makedirs(cdir, mode=0o700)
        t0 = time.monotonic()
        try:
            t_capture, t_files, t_resumed = self.snapshot_source(src, cdir)
        except Exception:  # noqa: BLE001
            note(traceback.format_exc())
            return self.server_failed(c, where, "snapshot", 1)
        db_ms, t_db = None, time.monotonic()
        LAST_ANSWER.clear()
        if c.method != IN_VM:
            ran, db_ms, err = self.fork_database(c)
            t_db = time.monotonic()
        else:
            ran, err = True, None
        answer = dict(LAST_ANSWER)
        status = self.method_outcome(c, where, tag, ran, err)
        if status:
            return c, status
        sock = f"{FC_RUN}/{c.name}.uffd"
        c.bound_kib = src.bound_mib * 1024
        c.server = MicroVM(c.ns, cdir, f"{FC_RUN}/{c.name}.sock", f"{self.private}/fc-{tag}.log")
        try:
            c.handler = self.start_handler(c.ns, sock, f"{cdir}/vm.mem", f"{self.private}/uffd-{tag}.log")
            c.server.start()
            c.console_at, c.t_restore = console_size(c.server.console), time.monotonic()
            c.restored_at = c.t_restore
            c.server.api("PUT", "/snapshot/load", {"snapshot_path": f"{cdir}/vm.state", "resume_vm": True,
                                                   "mem_backend": {"backend_type": "Uffd", "backend_path": sock}})
        except Exception:  # noqa: BLE001
            note(traceback.format_exc())
            return self.server_failed(c, where, "restore", 1)
        t_server = time.monotonic()
        try:
            return self.restored_fc_copy(c, src, where, before, base, t0, t_db, db_ms, answer, t_capture, t_files,
                                         t_resumed, t_server)
        finally:
            c.console_at = self.console_counts(c, "page", c.console_at)

    def restored_fc_copy(self, c, src, where, before, base, t0, t_db, db_ms, answer, t_capture, t_files, t_resumed,
                         t_server):
        """make_fc_copy's restored copy c: its page, its timing from its restore
        (copy_timing), its checks and its sample."""
        cdir = f"{self.prof.app_root}/{c.name}"
        self.check("server_made", True, **where, step="restore", exit=0)
        with in_netns(c.ns):
            res = self.wait_page(c, t0 + DEADLINE_S, src)
        self.sample("copy_timing", **where, **copy_timing(
            c.t_restore, t_server, answer, db_log_times(getattr(c.fork, "logfile", None), c.t_restore),
            res.get("first"), res.get("t") if res.get("kept") else None))
        memory = {**prefixed("fc_", proc_memory(c.server.pid)), **prefixed("handler_", proc_memory(c.handler.pid))}
        if not self.check("copy_answered", res["answered"], **where, not_ok_responses=res.get("not_ok", 0)):
            return c, "failed"
        ok, facts = own_drives(open_files(c.server.pid), cdir, FC_DRIVES[src.server])
        self.check("microvm_own_drives", ok, **where, **facts)
        drives = [f"{cdir}/{d}" for d in FC_DRIVES[src.server]]
        du = run(["btrfs", "filesystem", "du", "-s", "--raw", *drives], capture=True, check=False).stdout
        ok, facts = reflinked(fs_type(cdir), parse_fi_du(du, 0), parse_fi_du(du, 1))
        self.check("drives_reflinked", ok, **where, **facts)
        c.pg = copy_pg(c)
        if src.server == "fc":
            in_copy = fc_db_pairs(run(["ip", "netns", "exec", c.ns, "ss", "-Htn", "state", "established"],
                                      capture=True, check=False).stdout)
        else:
            in_copy = {(r[0], r[1]) for r in self.app_backends(c.pg)}
        extra = {"capture_ms": round((t_capture - t0) * 1000, 1), "paused_ms": round((t_resumed - t0) * 1000, 1),
                 "restore_ms": round((t_server - t_db) * 1000, 1),
                 "image_bytes": sum(os.path.getsize(f"{cdir}/{n}") for n in ("vm.state", "vm.mem")),
                 **fork_facts(before[0], self.src_pairs(src), in_copy, before[1], self.src_backends(src)), **memory}
        if db_ms is not None:
            extra["db_ms"] = db_ms
        c.restored_ports = restored_ports(c.server_method, before[0])
        return self.record_copy(c, src, where, res, base, t0, t_db, files_ms=round((t_files - t_capture) * 1000, 1),
                                **extra)

    @staticmethod
    def snapshot_source(src, cdir):
        """A Full snapshot of microVM source src, paused for it, in folder cdir (vm.state
        and vm.mem) with reflinks of its drives; the source is resumed whatever became of
        the snapshot. Returns when the snapshot was written, when the drives were and when
        the source was resumed (time.monotonic()); raises what failed."""
        vm = src.vm
        vm.api("PATCH", "/vm", {"state": "Paused"})
        try:
            vm.api("PUT", "/snapshot/create", {"snapshot_type": "Full", "snapshot_path": f"{cdir}/vm.state",
                                               "mem_file_path": f"{cdir}/vm.mem"})
            t_capture = time.monotonic()
            run(["cp", "--reflink=always", *[f"{src.dir}/{d}" for d in FC_DRIVES[src.server]], cdir], capture=True)
            t_files = time.monotonic()
        finally:
            vm.api("PATCH", "/vm", {"state": "Resumed"})
        return t_capture, t_files, time.monotonic()

    def record_copy(self, c, src, where, res, base, t0, t_db, **timings):
        """The copy's own database check and its sample: the page's time (only when the
        copy kept the session from before the fork, so never with a sign-in in it), its
        cost in memory and disk, and its connections. Its PSS leaves its uffd handler out,
        which runs in its namespace: the handler's PSS is the page cache of the snapshot's
        memory file it reads pages from (shared, and the kernel can drop it), which the
        guest's hugetlb pages hold again, and is recorded apart (handler_pss_mib, 0 for a
        copy without one). A database that fails a query or does not answer within QUERY_S
        keeps the sample, with connections -1 and db_read 0, and fails the check
        (unread_where copy)."""
        mem0, used0 = base
        if "restored_connections" in timings:
            c.restored_connections, c.restored_db_open = timings["restored_connections"], timings["restored_db_open"]
        page = {}
        if res["kept"]:
            page = {"page_ms": round((res["t"] - t0) * 1000, 1), "server_ms": round((res["t"] - t_db) * 1000, 1)}
        read = True
        try:
            conns = self.copy_connections(c)
            db_pids = self.backends(c.name) if c.method in DB_METHODS else []
        except DbUnread:
            read, conns, db_pids = False, -1, []
        huge = huge_pages_setting(c.pg) if read else -1
        pids = netns_pids(c.ns) + [p.pid for p in c.fwds] + db_pids
        neon = {}
        if c.method == NEON:
            pid = run(["docker", "inspect", "-f", "{{.State.Pid}}", c.fork.container], capture=True, check=False).stdout
            pids += nouring.tree(int(pid)) if pid.strip().isdigit() and int(pid) > 0 else []
        handler = c.handler.pid if c.handler is not None else None
        pss = pss_bytes([p for p in pids if p != handler])
        handler_pss = pss_bytes([handler]) if handler else 0
        mem_now = meminfo_available()
        mem_drop = mem0 - mem_now
        run(["sync"])
        used = fs_used() - used0
        if c.method == NEON:
            rw = run(["docker", "inspect", "--size", "-f", "{{.SizeRw}}", c.fork.container], capture=True,
                     check=False).stdout.strip()
            neon = {"neon_branch_bytes": sum(self.neon.components(c.fork.timeline).values()),
                    "container_writable_bytes": int(rw) if rw.isdigit() else 0}
            files = []
        else:
            files = (c.fork.files if c.method in DB_METHODS else [c.fork.datadir]) if c.fork else []
        excl = exclusive_bytes([f"{self.prof.app_root}/{c.name}"] + files) + sum(neon.values())
        if read:
            try:
                c.fp = fingerprint(c.pg)
            except DbUnread:
                read = False
        if read:
            ok, facts = own_database(c.fp, src.fp, self.login_tables, conns)
            self.check("copy_own_database", ok, **where, **facts)
        else:
            self.check("copy_own_database", False, **where, db_read=0, unread_where=UNREAD_WHERE["copy"])
        self.sample("copy", **where, **page, first_response_ms=round((res["first"] - t0) * 1000, 1),
                    not_ok_responses=res["not_ok"], session_kept=res["kept"], connections=conns,
                    huge_pages_setting=huge, pss_mib=round(pss / 2**20, 1),
                    handler_pss_mib=round(handler_pss / 2**20, 1), memavailable_drop_mib=round(mem_drop / 2**20, 1),
                    memavailable_mib=mem_now // 2**20, exclusive_bytes=excl, fs_used_bytes=used, **neon, **timings, **({} if read else {"db_read": 0}))
        self.db_hugetlb_check(huge, **where)
        say(f"copy {c.k} by {c.server_method} and {c.method}: "
            + (f"page {page['page_ms']:.0f} ms" if page else "the session from before the fork was not kept"))
        return c, "answered" if read else "failed"

    def server_failed(self, c, where, step, rc):
        """A server method's step failed: the pair reported."""
        self.check("server_made", False, **where, step=step, exit=rc)
        reason, command = server_failure(c.server_method, step)
        self.sample("unavailable", **where, sqlstate="none", reason=reason, command=command)
        return c, "failed"

    def keep_criu_logs(self, img, tag):
        """Copies CRIU's logs of a copy to the private notes; returns the images' bytes."""
        total = 0
        for name in sorted(os.listdir(img)) if os.path.isdir(img) else []:
            path = os.path.join(img, name)
            if name.endswith(".log"):
                shutil.copy(path, f"{self.private}/criu-{tag}-{name}")
            else:
                total += os.path.getsize(path)
        return total

    def criu_restore(self, c, img, logpath):
        """Restores the source's dump in the copy's namespace. Returns the restored server
        (None when CRIU failed or left no first process of a namespace there) and CRIU's
        exit code."""
        src = self.source_of(c.server_method, c.method)
        with open(logpath, "w") as logf:
            r = subprocess.run(criu_restore_cmd(c.ns, f"{self.prof.app_root}/{c.name}", src.live, img,
                                                src.srv.logpath, logf.fileno()),
                               pass_fds=(logf.fileno(),), capture_output=True, text=True)
        if r.returncode != 0:
            note(f"criu restore failed ({r.returncode}): {(r.stderr or '')[-2000:]}")
            return None, r.returncode
        init = restored_init(netns_pids(c.ns))
        return (RestoredServer(init) if init else None), 0

    def wait_page(self, c, deadline, src):
        """Polls the copy for the signed-in page with the source's cookies from before the
        fork, and never signs in while it is timed: the page's time ("t") is the first
        page on those cookies. A copy that answers but not with that page by the deadline
        has not kept the session; it is then signed in afresh, after the window and within
        the run's sign-ins, to tell whether it serves the page at all, and it has no
        page's time. A copy that answered no request, or whose server stopped, is recorded
        as a failed session at the page's step (error: the last request's, 0 for none;
        waited_ms: the window; answered: the requests answered with another page) with
        the copy's state. Every request of the window ends by the deadline, and an
        answer that comes after it is not in time (error 1), never the page."""
        path, accept = self.ws_path(), self.ws_step.get("accept", "*/*")
        client = http_client()
        first, not_ok, error, t_start = None, 0, 0, time.monotonic()
        where = {"server": c.server_method, "method": c.method, "rep": c.rep, "copy": c.k}
        while time.monotonic() < deadline and c.server.alive():
            client.cookies = dict(src.cookies)
            try:
                status, _, body, _ = client.request("GET", path, headers={"Accept": accept}, deadline=deadline)
            except REQUEST_ERRORS as e:
                error = request_error(e)
                time.sleep(0.005)
                continue
            t = time.monotonic()
            if t >= deadline:   # an answer after the deadline is not in time
                error = 1
                break
            first = first or t
            if self.ws_ok(status, body):
                return {"answered": True, "t": t, "first": first, "not_ok": not_ok, "kept": 1}
            not_ok += 1
            time.sleep(0.005)
        if first is None or not c.server.alive():
            facts = {"step": session_http.LETTERS[self.ws_index], "error": error,
                     "waited_ms": round((time.monotonic() - t_start) * 1000), "answered": not_ok}
            self.session_failed("page", where, SessionFailed(facts, []), self.copy_state(c))
            return {"answered": False, "not_ok": not_ok}
        try:
            recs = self.sign_in()
        except SessionFailed as e:
            self.step_starts(c, "page")
            self.session_failed("page", where, e, self.copy_state(c))
            return {"answered": False, "not_ok": not_ok}
        self.step_starts(c, "page")
        for r in recs:
            self.sample("sign_in_step", **where, during=DURING["page"], **step_record(r))
        ws = recs[self.ws_index]
        answered = page_ok(ws["status"], ws["items"], ws["expect_status"], ws["expect_items"])
        if not answered:
            self.sample("failure_state", **where, during=DURING["page"], **self.copy_state(c))
        return {"answered": answered, "first": first, "not_ok": not_ok, "kept": 0}

    def start_forwarder(self, ns, listen, connect, rename=None, inside=False):
        """nsfwd.py: listening in namespace ns and connecting from the root namespace, or,
        inside, started in ns and doing both there. One that has not said it is ready
        within FORWARDER_S is stopped and fails."""
        log = open(f"{self.private}/nsfwd-{ns}.log", "a")
        args = ["-", listen, connect] if inside else [ns, listen, connect]
        cmd = [sys.executable, "-I", f"{HERE}/nsfwd.py", *args] + ([rename] if rename else [])
        if inside:
            cmd = ["ip", "netns", "exec", ns, *cmd]
        p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=log, text=True)
        log.close()
        ready, _, _ = select.select([p.stdout], [], [], FORWARDER_S)
        if not ready or p.stdout.readline().strip() != "ready":
            p.kill()
            p.wait()
            raise RuntimeError("the forwarder did not start")
        return p

    def copy_connections(self, c):
        """The application's connections to the copy's own database."""
        if c.method in DB_METHODS:
            return len(self.app_backends(self.src_db, c.name))
        return len(self.app_backends(c.pg))

    def backends(self, db):
        rows = self.src_db.rows(f"SELECT pid FROM pg_stat_activity WHERE datname = '{db}'", db="postgres")
        return [int(r[0]) for r in rows]

    def write_test(self, src, c1, c2):
        """A sign-in through c1, which writes, then where it wrote (write_isolated), in
        attempts (write_attempt). A first attempt that failed on a stale connection
        (stale_connection) is retried once through c1, under the run's sign-in limit; any
        other failed attempt, a failed retry, or an attempt that changed the source, the
        second copy or a table outside those logging in writes, failed or not, fails the
        check. The last attempt is then judged as one sign-in always was: the tables
        changed in c1 since its fork are at least one, all written by logging in, and
        none changed in the source or c2 (isolation). A database that fails a query or
        does not answer within QUERY_S fails the check with db_read=0. Either way the
        pair goes on."""
        where = {"server": c1.server_method, "method": c1.method, "rep": c1.rep}
        try:
            src_before = fingerprint(src.pg)
            before = fingerprint(c1.pg), src_before, fingerprint(c2.pg)
        except DbUnread:
            return self.write_unread(where)
        if self.fault == "copy_db_stopped" and not self.fault_db_done and c1.method in CLUSTER_METHODS:
            # The fault: the first copy's own database server is stopped before the write.
            self.fault_db_done = True
            ended = stop_postmaster(c1.fork.datadir)
            say(f"fault: a copy's database server is stopped before the write ({'ended' if ended else 'not ended'})")
        attempts = []
        while True:
            a = self.write_attempt(c1, c2, src, where, len(attempts) + 1, before)
            if a is None:
                return self.write_unread(where)
            attempts.append(a)
            if a["outcome"] != STALE:
                break
            before = a["after"]
        after = attempts[-1]["after"]
        ok, facts = isolation(c1.fp, after[0], src_before, after[1], c2.fp, after[2], self.login_tables)
        leaked = sum(1 for a in attempts if not a["clean"])
        failed = [a for a in attempts if a["error"] is not None]
        facts.update(attempts=len(attempts), stale_first=int(attempts[0]["outcome"] == STALE),
                     attempts_leaking=leaked, sign_in_failed=int(bool(failed)))
        if failed:
            facts["error"] = failed[0]["error"]
        ok = ok and not leaked and attempts[-1]["outcome"] == WRITTEN
        self.check("write_isolated", ok, **where, **facts)
        self.sample("isolation", **where, isolated=int(ok), **facts)

    def write_attempt(self, c1, c2, src, where, n, before):
        """Write attempt n: the sign-in through c1, with the resets c1's namespace sent
        from the database's port from just before its first request (after any wait for
        the sign-in budget) to its end, toward the ports of the connections c1's restore
        brought back (db_resets) and toward any other port (db_resets_other), and those
        toward the restored ports during that wait (db_resets_wait, recorded only and not
        evidence), each -1 unread; then the three databases read again (attempt_leaks
        against before, read just before it). A sign-in whose request fails is recorded
        with c1's state (session_failed), one answered with a wrong page too
        (failure_state). Its outcome:
        written (every page right and a table written in c1), stale_connection (a first
        attempt that stale_connection classifies, by db_resets only) or failed; its
        write_attempt sample, failed with its four counts -1 when a database could not be
        read after it. Returns its facts with the databases as read after it (after), or
        None when one could not be read."""
        t0 = time.monotonic()
        start = self.db_resets(c1)
        read0 = []   # the reset counts as ready read them, once the budget allowed the sign-in
        failure, error, step, status, state = None, None, "none", -1, None
        try:
            recs = self.write_sign_in(c1, ready=lambda: read0.append(self.db_resets(c1)))
        except SessionFailed as e:
            recs, failure, error, step = None, e, e.facts["error"], e.facts["step"]
        ready = read0[0] if read0 else None
        wait = reset_deltas(start, ready, c1.restored_ports)[0]
        resets, resets_other = reset_deltas(ready, self.db_resets(c1), c1.restored_ports)
        if failure is not None:
            state = self.copy_state(c1)
            self.session_failed("write", {**where, "copy": c1.k}, failure, state)
        else:
            for r in recs:
                self.sample("sign_in_step", **where, copy=c1.k, during=DURING["write"], **step_record(r))
            wrong = [r for r in recs if not page_ok(r["status"], r["items"], r["expect_status"], r["expect_items"])]
            if wrong:
                step, status = step_record(wrong[0])["step"] or "none", step_record(wrong[0])["status"]
                state = self.copy_state(c1)
                self.sample("failure_state", **where, copy=c1.k, during=DURING["write"], **state)
        time.sleep(0.3)
        try:
            after = fingerprint(c1.pg), fingerprint(src.pg), fingerprint(c2.pg)
            clean, counts = attempt_leaks(before[0], after[0], before[1], after[1], before[2], after[2],
                                          self.login_tables)
        except DbUnread:
            after, clean, counts = None, False, dict.fromkeys(attempt_leaks({}, {}, {}, {}, {}, {}, [])[1], -1)
        probe = state or PROBE_UNREAD
        if after is None:
            outcome = FAILED
        elif state is None and counts["tables_written"] >= 1:
            outcome = WRITTEN
        elif n == 1 and stale_connection(c1.restored_connections, c1.restored_db_open, status,
                                         counts["tables_written"], probe["probe_db_answered"], resets):
            outcome = STALE
        else:
            outcome = FAILED
        since = since_ms(t0, c1.restored_at)
        self.sample("write_attempt", **where, copy=c1.k, attempt=n, outcome=outcome, step=step, status=status,
                    since_restore_ms=-1 if since is None else round(since), db_resets=resets,
                    db_resets_other=resets_other, db_resets_wait=wait,
                    restored_connections=c1.restored_connections, restored_db_open=c1.restored_db_open,
                    probe_read=probe["probe_read"], probe_db_answered=probe["probe_db_answered"], **counts)
        if outcome == STALE:
            say(f"write attempt {n} failed on a stale connection; retried once")
        if after is None:
            return None
        return {"outcome": outcome, "clean": clean, "error": error, "after": after}

    def db_resets(self, c):
        """The resets copy c's namespace has sent from the database's port, per port of the
        application's end (netns-b.sh resets, resets_count), None when they cannot be read."""
        return resets_count(netns("resets", c.ns, check=False).stdout or "")

    def write_sign_in(self, c1, ready=None):
        """The write test's sign-in through c1 (logging in is the write; ready as sign_in
        has it); for a microVM copy, when its steps began (step_starts) and its console's
        counts meanwhile (console_counts), whether it was answered or failed."""
        start = console_size(c1.server.console) if c1.t_restore is not None else 0
        try:
            with in_netns(c1.ns):
                return self.sign_in(ready=ready)
        finally:
            if c1.t_restore is not None:
                self.step_starts(c1, "write")
                c1.console_at = self.console_counts(c1, "write", start)

    def write_unread(self, where):
        """The write test of a pair whose database could not be read."""
        self.check("write_isolated", False, **where, sign_in_failed=0, db_read=0, unread_where=UNREAD_WHERE["write"])
        self.sample("isolation", **where, isolated=0, sign_in_failed=0, db_read=0, unread_where=UNREAD_WHERE["write"])

    def remove_copy(self, c):
        if c.bound_kib is not None and c.server is not None and c.server.proc is not None:
            self.copy_in_pool(c)
        keep = None
        if c.server:
            if self.fault == "microvm_left" and not self.fault_vm_done and isinstance(c.server, MicroVM):
                # The fault: the first microVM copy's Firecracker is left running.
                self.fault_vm_done = True
                keep = c.server.pid
                say("fault: a copy's microVM is left running")
            else:
                c.server.stop()
        if c.handler is not None:
            with contextlib.suppress(ProcessLookupError):
                c.handler.kill()
            c.handler.wait()
            c.handler = None
            with contextlib.suppress(FileNotFoundError):
                os.unlink(f"{FC_RUN}/{c.name}.uffd")
        for p in c.fwds:
            p.kill()
            p.wait()
        c.fwds = []
        if c.fork is not None:
            try:
                if c.method == NEON:
                    self.neon.drop(c.fork)
                else:
                    self.bench.drop(c.fork)
            except Exception:  # noqa: BLE001
                note(traceback.format_exc())
            c.fork = None
        if c.method in DB_METHODS:
            try:
                self.src_db.rows(f'DROP DATABASE IF EXISTS "{c.name}" WITH (FORCE)', db="postgres")
            except DbUnread:
                pass   # noted; cleanup_state counts what is left
        for _ in range(100):
            pids = [p for p in netns_pids(c.ns) if p != keep]
            if not pids:
                break
            for pid in pids:
                with contextlib.suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGKILL)
            time.sleep(0.1)
        r = netns("counter", c.ns, check=False)
        m = re.fullmatch(r"dropped (\d+)\s*", r.stdout or "")
        self.sample("copy_end", server=c.server_method, method=c.method, rep=c.rep, copy=c.k,
                    dropped_packets=int(m.group(1)) if m else -1)
        remove_tree(f"{self.prof.app_root}/{c.name}")
        remove_tree(f"{self.prof.pg_root}/{c.name}")
        shutil.rmtree(f"{CRIU_IMG}/{c.name}", ignore_errors=True)
        run(["ip", "netns", "delete", c.ns], check=False, capture=True)
        shutil.rmtree(f"{COPY_SOCK}/{c.name}", ignore_errors=True)
        self.live.remove(c)
        if self.measured_copy(c):
            # The pool once the copy is gone, whether it was restored or not (its source
            # was snapshotted either way): what the source and the copies left hold.
            self.sample("pool", server=c.server_method, method=c.method, rep=c.rep, copy=c.k, at="removed",
                        **self.pool_now(c))

    def measured_copy(self, c):
        """Whether c is a copy of a measured microVM source, which holds a pool."""
        if c.server_method not in FC_SERVERS:
            return False
        try:
            return self.source_of(c.server_method, c.method).bound_mib is not None
        except KeyError:
            return False

    def copy_in_pool(self, c):
        """The copy_in_pool check of a measured microVM copy whose Firecracker was started,
        read before it is stopped (copy_pool_facts): a copy over its bound, or one its pool
        could not serve, fails it and the run goes on."""
        fc_rc = c.server.proc.poll()
        handler_rc = c.handler.poll() if c.handler is not None else -1
        ok, facts = copy_pool_facts(proc_memory(c.server.pid)["hugetlb_kib"], c.bound_kib, fc_rc, handler_rc,
                                    self.pool_now(c))
        self.check("copy_in_pool", ok, server=c.server_method, method=c.method, rep=c.rep, copy=c.k, **facts)

    def db_hugetlb_check(self, setting, **where):
        """db_no_hugetlb (db_hugetlb_facts), read once a source has signed in and once a
        copy is measured, over every database server then running in this VM and setting,
        the huge_pages setting of the source's or copy's own server; a server is expected
        in this VM unless it is fc_both's. A failure is recorded and the run goes on."""
        ok, facts = db_hugetlb_facts(setting, where["server"] != "fc_both")
        self.check("db_no_hugetlb", ok, **where, **facts)

    def pool_now(self, c):
        """The pool's state (pool_state) of copy c's measured source, with the running
        copies' Firecrackers and their running uffd handlers, c's among them while they run."""
        src = self.source_of(c.server_method, c.method)
        return pool_state(src.vm.pid if src.vm else None,
                          [x.server.pid for x in self.live if isinstance(x.server, MicroVM) and x.server.alive()],
                          [x.handler.pid for x in self.live if x.handler is not None and x.handler.poll() is None])

    @staticmethod
    def start_handler(ns, sock, mem, log):
        """UFFD_HANDLER for memory file mem in namespace ns (so that the copy's removal
        stops it too), once it listens on sock; one that has not within UFFD_SOCKET_S is
        stopped and fails."""
        with contextlib.suppress(FileNotFoundError):
            os.unlink(sock)
        with open(log, "a") as f:
            # ip netns exec runs the handler in place of itself: the process is the handler.
            p = subprocess.Popen(["ip", "netns", "exec", ns, UFFD_HANDLER, sock, mem], stdin=subprocess.DEVNULL,
                                 stdout=f, stderr=subprocess.STDOUT, start_new_session=True)
        deadline = time.monotonic() + UFFD_SOCKET_S
        while not os.path.exists(sock):
            if p.poll() is not None or time.monotonic() >= deadline:
                with contextlib.suppress(ProcessLookupError):
                    p.kill()
                p.wait()
                raise RuntimeError("the uffd handler did not open its socket")
            time.sleep(0.002)
        return p

    def cleanup_state(self):
        """What of the copies is left, as counts (leftovers)."""
        entries = [e for root in (self.prof.app_root, self.prof.pg_root) for e in os.listdir(root)]
        try:
            dbs = int(self.src_db.rows("SELECT count(*) FROM pg_database WHERE datname ~ '^copy[0-9]+$'",
                                       db="postgres")[0][0])
        except DbUnread:
            dbs = -1   # unread: not cleaned
        procs = []
        for pid, comm, uid in processes():
            try:
                with open(f"/proc/{pid}/cgroup") as f:
                    if in_docker(f.read()):
                        continue
                procs.append((comm, uid, os.stat(f"/proc/{pid}/ns/net").st_ino, os.getsid(pid), cmdline(pid)))
            except OSError:
                continue
        src_sid = self.server.init if self.server and self.server.proc and self.server.init else -1
        images = os.listdir(CRIU_IMG) if os.path.isdir(CRIU_IMG) else []
        source_ns = set()
        for s in self.sources.values():
            if s.ns:
                with contextlib.suppress(OSError):
                    source_ns.add(os.stat(f"/run/netns/{s.ns}").st_ino)
        containers, timelines = (), 0
        if self.neon is not None:
            containers = run(["docker", "ps", "-a", "--format", "{{.Names}}"], capture=True, check=False).stdout.split()
            held = {s.nfork.timeline for s in self.sources.values() if s.nfork}
            timelines = sum(1 for tl in self.neon.live if tl not in held)
        return leftovers(netns_list(), entries, dbs, procs, os.stat(ROOT_NS).st_ino,
                         app_uid(), src_sid, images, source_ns, containers, timelines)


# ---------------------------------------------------------------- summary

def memory_low(samples):
    """(the lowest of this VM's available memory in MiB, how many reads) over the
    samples that read it, or None with none read."""
    got = [v for s in samples for v in (s.get("memavailable_mib"), s.get("vm_memavailable_mib"))
           if isinstance(v, int) and v >= 0]
    return (min(got), len(got)) if got else None


def copy_hugetlb_mib(s):
    """A copy sample's hugetlb memory in MiB, which its PSS leaves out: its microVM's
    Firecracker's hugetlbfs pages (fc_hugetlb_kib), 0 for a copy without a microVM,
    None when a microVM's was not read."""
    if s["server"] not in FC_SERVERS:
        return 0
    kib = s.get("fc_hugetlb_kib", -1)
    return kib / 1024 if isinstance(kib, int) and kib >= 0 else None


def summary_b(samples, checks, mode):
    by = collections.defaultdict(list)
    for s in samples:
        by[s["kind"]].append(s)
    out = [f"# Stage B ({mode} run)", "",
           "Copies of the whole running application, its server and its database, made while the source runs, "
           "is signed in and holds database connections. Medians with minimum to maximum and the number of copies. "
           "Each copy's time runs from the fork command to the signed-in page from the copy's own database, with "
           "the session from before the fork. The server is a cold start from a snapshot of the source's files "
           "(cold), the source's running server dumped by CRIU and restored in the copy's namespace (criu), or a "
           "Full snapshot of a source microVM, restored by Firecracker in the copy's namespace: fc, whose database "
           "is forked by the same methods as the others', and fc_both, whose database is in the microVM "
           "(in_vm). Last, the database by Neon (neon): the source's database loaded once into Neon, sources of "
           "their own on branches of it, and each copy a branch of its source at the source's flush LSN with a "
           "compute of its own.", ""]
    failed = [c for c in checks if not c["ok"]]
    out += [f"Checks: {len(checks) - len(failed)} of {len(checks)} pass.", ""]
    def on(s):
        return " on Neon" if s.get("method") == NEON else ""
    for s in by["source"]:
        out.append(f"- The {s['server']} source{on(s)} held {s['connections_held']} database connections after its "
                   "session"
                   + (f"; its database's fingerprint took {s['fingerprint_ms']} ms" if "fingerprint_ms" in s else "")
                   + (f"; its shared buffers are {s['shared_buffers_mib']} MiB" if "shared_buffers_mib" in s else "")
                   + (f"; its microVM has {s['vcpus']} vCPUs and {s['mem_mib']} MiB"
                      + (f", of which {s['data_mib']:.1f} MiB for its data directory" if s.get("data_mib") else "")
                      if "mem_mib" in s else "") + ".")
    for s in by["boot"]:
        out.append(f"- The {s['server']} source microVM{on(s)} answered its ready page {s['ready_ms']:.0f} ms after its "
                   "start.")
    for s in by["ready_failure"]:
        out.append(f"- The {s['server']} source microVM{on(s)} did not answer its ready page; it was waited for "
                   f"{s['waited_ms']} ms, with {s['attempts']} requests, of which {s['answered']} answered.")
    for s in by["neon_golden"]:
        out.append(f"- The source's database was loaded into Neon in {s['load_ms']:.0f} ms, with {s['restore_errors']} "
                   "pg_restore error lines.")
    for s in by["fork_group"]:
        out.append(f"- Fork group {s['group']}, "
                   + (f"with the {s['server']} source microVM" if s["server"] != "none" else "with no source microVM")
                   + f": {s['pairs']} pair{'' if s['pairs'] == 1 else 's'}, their copies from {s['start_s']:.1f} s to "
                   f"{s['end_s']:.1f} s after the stage's start.")
    if len(by["fork_group"]) > 1:
        out.append("- Each fork group's copies are made after the group before's, not between them, so a comparison "
                   "of pairs in two groups includes whatever changed between their times.")
    if by["source"] or by["boot"] or by["ready_failure"] or by["neon_golden"] or by["fork_group"]:
        out.append("")

    def pairs(rows):
        """(server, method, rows of that pair) in the order of PAIRS, for pairs with rows."""
        return [(sv, m, r) for sv, m in PAIRS for r in [[s for s in rows if s["server"] == sv and s["method"] == m]] if r]
    cp = by["copy"]
    out += ["## Copies by method", "",
            "| server | database | copies | to the signed-in page (ms) | of which the database (ms) | "
            "of which the files (ms) | of which the server (ms) | session from before the fork kept |",
            "|---|---|---|---|---|---|---|---|"]
    for sv, m, rows in pairs(cp):
        out.append(f"| {sv} | {m} | {len(rows)} | {fmt(stats([s['page_ms'] for s in rows if 'page_ms' in s]))} | "
                   f"{fmt(stats([s['db_ms'] for s in rows if 'db_ms' in s]))} | "
                   f"{fmt(stats([s['files_ms'] for s in rows]), digits=1)} | "
                   f"{fmt(stats([s['server_ms'] for s in rows if 'server_ms' in s]))} | "
                   f"{sum(s['session_kept'] for s in rows)} of {len(rows)} |")
    if any(not s["session_kept"] for s in cp):
        out += ["", "A copy that did not keep the session from before the fork has no page time: it was signed in "
                "afresh only after its window, to tell whether it serves the page."]
    out += ["", "## Cost of each further copy", "",
            "Memory: the proportional memory (PSS) of the copy's processes, its server's backends in the source's "
            "server included and its uffd handler left out; the handler's PSS apart, the page cache of the memory "
            "file of its snapshot that it reads its pages from (shared, and the kernel can drop it), which the "
            "guest's hugetlb pages hold again (0 for a copy without a microVM); the hugetlb memory a microVM's guest "
            "runs in, which PSS leaves out (its Firecracker's hugetlb pages; a copy without a microVM holds none); "
            "the sum of the copy's PSS and its hugetlb memory, the same figure for every kind of copy; and the drop "
            "in available memory, which leaves the reserved hugetlb pool out as PSS does. Disk: the "
            "bytes only the copy's files and data hold, and the growth of the data disk's use."
            + (" A Neon copy's exclusive disk adds its branch's own files in Neon's storage (pageserver layers, the "
               "folder standing in for remote storage, the safekeepers) and its compute container's writable layer."
               if any(s["method"] == NEON for s in cp) else ""), "",
            "| server | database | memory (MiB, PSS, the uffd handler left out) | "
            "uffd handler (MiB, PSS: the snapshot file's page cache, shared, which the kernel can drop) | "
            "hugetlb (MiB, a microVM's guest memory) | "
            "memory with hugetlb (MiB, PSS + hugetlb) | available memory used (MiB) | exclusive disk (MB) | "
            "data disk used (MB) | database connections of the copy |", "|---|---|---|---|---|---|---|---|---|---|"]
    for sv, m, rows in pairs(cp):
        huge = [copy_hugetlb_mib(s) for s in rows]
        out.append(f"| {sv} | {m} | {fmt(stats([s['pss_mib'] for s in rows]), digits=1)} | "
                   f"{fmt(stats([s['handler_pss_mib'] for s in rows]), digits=1)} | "
                   f"{fmt(stats(huge), digits=1)} | "
                   f"{fmt(stats([None if h is None else s['pss_mib'] + h for s, h in zip(rows, huge)]), digits=1)} | "
                   f"{fmt(stats([s['memavailable_drop_mib'] for s in rows]), digits=1)} | "
                   f"{fmt(stats([s['exclusive_bytes'] for s in rows]), 1e-6, 1)} | "
                   f"{fmt(stats([s['fs_used_bytes'] for s in rows]), 1e-6, 1)} | "
                   f"{fmt(stats([s['connections'] for s in rows if s['connections'] >= 0]))} |")
    low = memory_low(samples)
    if low:
        out += ["", f"This VM's available memory at its lowest: {low[0]} MiB, the least of {low[1]} reads (each "
                "source once it signed in, each copy after its measurements, each failure_state)."]
    cr = [s for s in cp if "capture_ms" in s]
    if cr:
        out += ["", "## Forks of the running server", "",
                "CRIU dumps the source's server while it keeps running; Firecracker pauses the source microVM, writes "
                "a Full snapshot of it, reflinks its drives and resumes it (the source's pause is shown apart). The "
                "restore puts the source's connections to its database into the copy's namespace, where the same "
                "address leads to the copy's database, which has no such connection (fc_both's database is restored "
                "with them). Connections: those of the source at the capture, those of them still open in the copy "
                "once it answered, those the copy opened anew, and those the source still has after the capture.", "",
                "| server | database | capture (ms) | source paused (ms) | restore (ms) | images (MB) | restored | "
                "still open in the copy | opened anew | kept by the source | database backends kept by the source |",
                "|---|---|---|---|---|---|---|---|---|---|---|"]
        for sv, m, rows in pairs(cr):
            out.append(f"| {sv} | {m} | {fmt(stats([s['capture_ms'] for s in rows]))} | "
                       f"{fmt(stats([s['paused_ms'] for s in rows if 'paused_ms' in s]))} | "
                       f"{fmt(stats([s['restore_ms'] for s in rows]))} | "
                       f"{fmt(stats([s['image_bytes'] for s in rows]), 1e-6, 1)} | "
                       f"{fmt(stats([s['restored_connections'] for s in rows]))} | "
                       f"{fmt(stats([s['restored_still_open'] for s in rows]))} | "
                       f"{fmt(stats([s['new_connections'] for s in rows]))} | "
                       f"{sum(s['source_connections_kept'] for s in rows)} of {sum(s['restored_connections'] for s in rows)} | "
                       f"{sum(s['source_backends_kept'] for s in rows)} of {sum(s['source_backends_before'] for s in rows)} |")
    un = by["unavailable"]
    if un:
        groups = collections.Counter((s["server"], s["method"], s["sqlstate"], s["reason"], s["command"]) for s in un)
        out += ["", "## Methods that did not make a copy", "",
                "| server | database | SQLSTATE | reason | command | times |", "|---|---|---|---|---|---|"]
        for (sv, m, code, reason, command), n in sorted(groups.items(), key=lambda kv: PAIRS.index(kv[0][:2])):
            out.append(f"| {sv} | {m} | {code} | {reason} | `{command}` | {n} |")
    iso = by["isolation"]
    out += ["", "## A write through one copy", "",
            "A login through the first copy, then the tables it changed are compared in the source and in the "
            "second copy. A first attempt that failed on a stale connection is retried once through the same "
            "copy; isolated counts the pairs whose every attempt changed nothing outside the copy and whose last "
            "one wrote there.", "",
            "| server | database | write tests | isolated | sign-in failed | stale first attempts "
            "| tables written in the copy (median) |",
            "|---|---|---|---|---|---|---|"]
    for sv, m, rows in pairs(iso):
        st = stats([s.get("tables_written") for s in rows])
        first = sum(1 for s in rows if "attempts" in s)
        out.append(f"| {sv} | {m} | {len(rows)} | {sum(s['isolated'] for s in rows)} | "
                   f"{sum(s.get('sign_in_failed', 0) for s in rows)} | "
                   f"{sum(s.get('stale_first', 0) for s in rows)} of {first} | {st['median'] if st else 'none'} |")
    failed = by["session_failure"]
    if failed:
        during = {v: k for k, v in DURING.items()}
        out += ["", "## Sessions whose request failed", "",
                "`during`: source (a source's sign-in), page (a copy's page in its window, or its sign-in after "
                "it), write (the write test), steps (the source's steps after a pair). `error`: 0 none (the copy's "
                "server stopped), 1 no answer in "
                f"{REQUEST_S} s, 2 refused, 3 reset or closed, 4 another error of the system, 5 not HTTP.", "",
                "| server | database | during | step | error | waited (ms) |", "|---|---|---|---|---|---|"]
        for s in failed:
            out.append(f"| {s['server']} | {s.get('method', 'none')} | {during.get(s['during'], s['during'])} | "
                       f"{s['step']} | {s['error']} | {s['waited_ms']} |")
    ends = by["copy_end"]
    if ends:
        out += ["", f"Packets dropped in the copies' namespaces, all copies: {sum(max(s['dropped_packets'], 0) for s in ends)}; "
                f"copies whose count could not be read: {sum(1 for s in ends if s['dropped_packets'] < 0)}.", ""]
    else:
        out.append("")
    for s in by["sign_ins"]:
        out += [f"The run signed in {s['count']} times, at most {s['most_in_window']} in any {s['window_s']:.0f} s "
                f"(at most {s['budget']} in any {s['budget_window_s']:.0f} s by design, under a limit of "
                f"{s['limit']} in {s['window_s']:.0f} s); no copy's time includes a sign-in.", ""]
    for s in by["bounds"]:
        out += [f"Bounds: {s['request_s']} s for each socket operation of a request (the longest answered request "
                f"took {s['longest_step_ms']} ms), {s['query_s']} s for a psql call's connection and each statement "
                f"(the longest call took {s['longest_query_ms']} ms; the longest of {s['fingerprints']} fingerprints "
                f"{s['longest_fingerprint_ms']} ms).", ""]
    out += ["## Checks", ""] + [f"- {'PASS' if c['ok'] else 'FAIL'} {c['check']} "
                                + " ".join(f"{k}={v}" for k, v in c.items() if k not in ("check", "ok")) for c in checks]
    return "\n".join(out) + "\n"


# ---------------------------------------------------------------- the boot diagnostic

class BootDiag(StageB):
    """The boot diagnostic (README.md, Stage B's boot diagnostic), never a measured run:
    stage B's phases up to the process source, then microVM sources booted one at a
    time, with no forks and no sign-in, each arm of DIAG_ARMS DIAG_REPEATS times in a
    shuffled order (diag_plan). Each boot waits DIAG_READY_S at most for its ready page
    and is stopped before the next starts; its record (diag_boot) is numbers only. It
    runs as a quick run, so that the microVMs write their procstate lines."""
    PHASES = PHASES_DIAG
    CHECK_IDS = CHECK_IDS_DIAG

    def __init__(self, prof, run_name, rng=None):
        super().__init__(prof, "quick", run_name, servers=FC_SERVERS)
        self.rng = rng or random.SystemRandom()

    def phase_list(self):
        return (("build", self.phase_build), ("dump", self.phase_dump), ("restore", self.phase_restore),
                ("golden", self.phase_golden), ("source", self.phase_source), ("bootdiag", self.phase_bootdiag))

    def summary(self):
        return summary_diag(self.samples, self.checks)

    def phase_bootdiag(self):
        if not self.check("diag_kvm", os.path.exists("/dev/kvm")):
            raise Abort()
        os.makedirs(FC_RUN, mode=0o700, exist_ok=True)
        masters = {}
        try:
            # Each server's drives are built once; every boot starts from reflinks of them,
            # so that no boot finds what an earlier one wrote.
            for server in FC_SERVERS:
                if any(arm[0] == server for arm in DIAG_ARMS):
                    d = masters[server] = f"{self.prof.app_root}/fcdiag{FC_SERVERS.index(server) + 1}"
                    remove_tree(d)
                    os.makedirs(d, mode=0o700)
                    self.build_source_drives(server, d)
            plan = diag_plan(self.rng)
            self.sample("diag_plan", boots=len(plan), arms=len(DIAG_ARMS), repeats=DIAG_REPEATS, cap_s=DIAG_READY_S,
                        order=" ".join(str(arm + 1) for arm, _ in plan))
            for n, (arm, rep) in enumerate(plan, start=1):
                self.diag_boot(n, arm, rep, masters)
        finally:
            for d in masters.values():
                remove_tree(d)

    def diag_boot(self, n, arm, rep, masters):
        """Boot n of the plan: arm (an index of DIAG_ARMS) for its repeat rep, from reflinks
        of masters' drives, recorded as diag_boot. One whose huge pages cannot be
        reserved, or whose start fails, is recorded unbooted and the plan goes on."""
        server, mem_mib, huge = DIAG_ARMS[arm]
        alive = sum(1 for _, comm, _ in processes() if comm == "firecracker")
        if not self.check("diag_one_microvm", alive == 0, boot=n, alive=alive):
            raise Abort()
        where = {"boot": n, "arm": arm + 1, "rep": rep, "server": server, "mem_mib": mem_mib, "huge_pages": huge}
        unbooted = {"wait": {"vm_running": 0}}
        pool = {}
        if huge:
            size = meminfo_value("Hugepagesize")
            need = mem_mib * 1024 // HUGE_PAGE_KIB
            got = huge_pool(need) if size == HUGE_PAGE_KIB else 0
            pool = {"huge_needed": need, "huge_reserved": got, "huge_size_kib": size}
            if got < need:
                huge_pool(0)
                self.sample("diag_boot", **where, vcpus=0,
                            **diag_facts(**unbooted, **pool, boot_error=BOOT_ERRORS["huge_pages_short"]))
                return
        k = FC_SERVERS.index(server) + 1
        src = self.sources[server] = Source(server, f"mfbs{k}")
        src.dir = f"{self.prof.app_root}/fcsrc{k}"
        console = f"{self.private}/fc-diag{n}.log"
        vcpus = fc_machine(server)[0]
        sampler, started = VmSampler(), False
        mem_start, ready_ms, wait, fc_first, fc_last = -1, -1, None, None, None
        try:
            self.open_source_ns(src)
            remove_tree(src.dir)
            os.makedirs(src.dir, mode=0o700)
            for name in FC_DRIVES[server]:
                run(["cp", "--reflink=always", f"{masters[server]}/{name}", f"{src.dir}/{name}"])
            self.source_vm(src, fc_config(server, vcpus, mem_mib, huge_pages=huge), console)
            mem_start = meminfo_available() // 2**20
            sampler.start()
            t0 = time.monotonic()
            src.vm.start("--config-file", "vm.json")
            started = True
            fc_first = self.fc_snapshot(src.vm)
            try:
                with in_netns(src.ns):
                    ready_ms = round((self.wait_ready_at(src.vm, t0 + DIAG_READY_S) - t0) * 1000, 1)
            except NotReady as e:
                wait = e.wait
            fc_last = self.fc_snapshot(src.vm)
        except Abort:
            raise
        except Exception:  # noqa: BLE001
            note(traceback.format_exc())
        finally:
            sampler.stop()
            self.stop_source(self.sources.pop(server))
            if huge:
                huge_pool(0)
        if not started:
            self.sample("diag_boot", **where, vcpus=vcpus,
                        **diag_facts(**unbooted, **pool, boot_error=BOOT_ERRORS["start_failed"]))
            return
        text, _ = read_console(console)
        self.sample("diag_boot", **where, vcpus=vcpus,
                    **diag_facts(text, ready_ms, wait, sampler.steal, sampler.mem, mem_start, fc_first, fc_last, **pool))

    @staticmethod
    def fc_snapshot(vm):
        """fc_read of vm's Firecracker, or None when it cannot be read."""
        try:
            return fc_read(vm.pid) if vm.pid else None
        except (OSError, IndexError, ValueError):
            return None


def summary_diag(samples, checks):
    """The boot diagnostic's summary: its plan, one row per boot in the order they ran
    and the checks."""
    plan = [s for s in samples if s["kind"] == "diag_plan"]
    boots = [s for s in samples if s["kind"] == "diag_boot"]
    failed = [c for c in checks if not c["ok"]]
    out = ["# Stage B boot diagnostic (quick run)", "",
           "MicroVM sources booted one at a time, with no forks and no sign-in, each stopped before the next "
           "starts. The guest's times run from its kernel's first stamped line; the ready time from Firecracker's "
           "start. Steal: ticks taken by the machine underneath, the guest's per procstate line and this VM's per "
           "read. Not a measured run: none of it goes to results.", "",
           f"Checks: {len(checks) - len(failed)} of {len(checks)} pass.", ""]
    for s in plan:
        out += [f"Plan: {s['boots']} boots, {s['arms']} arms each {s['repeats']} times in the order of arms "
                f"{s['order']}, each waited for at most {s['cap_s']} s.", ""]
    out += ["| boot | arm | server | memory (MiB) | huge pages | booted | ready | ready (ms) | smp (ms) | "
            "clocksource (ms) | init (ms) | last mount (ms) | guest steal (median) | VM steal (median) | "
            "VM available memory at its lowest (MiB) |",
            "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for s in boots:
        out.append(f"| {s['boot']} | {s['arm']} | {s['server']} | {s['mem_mib']} | {s['huge_pages']} | {s['booted']} | "
                   f"{s['ready']} | {s['ready_ms']} | {s['smp_ms']} | {s['clocksource_ms']} | {s['init_ms']} | "
                   f"{s['last_mount_ms']} | {s['guest_steal_median']} | {s['vm_steal_median']} | "
                   f"{s['vm_memavailable_low_mib']} |")
    out += ["", "## Checks", ""] + [f"- {'PASS' if c['ok'] else 'FAIL'} {c['check']} "
                                    + " ".join(f"{k}={v}" for k, v in c.items() if k not in ("check", "ok"))
                                    for c in checks]
    return "\n".join(out) + "\n"


class RestoreDiag(StageB):
    """The restore diagnostic (README.md, Stage B's restore diagnostic), never a measured
    run: stage B's phases up to the process source, then two fc sources of
    RDIAG_MEM_MIB that run throughout, one on 4 KiB pages and one on 2 MiB huge pages,
    and copies restored from them one at a time, each arm of RDIAG_ARMS RDIAG_REPEATS
    times RDIAG_COPIES copies in one shuffled order (rdiag_plan). Each copy is made as the
    measured path makes an fc copy, from a Full snapshot of its paused source taken for
    it, with the source's session from before the snapshot, but with no database fork:
    its server reaches the process source's database itself. It waits DEADLINE_S at most
    for the signed-in page and is removed before the next starts; its record (rdiag_copy)
    is numbers only. It runs as a quick run, so that the microVMs write their procstate
    lines."""
    PHASES = PHASES_RDIAG
    CHECK_IDS = CHECK_IDS_RDIAG

    def __init__(self, prof, run_name, rng=None):
        super().__init__(prof, "quick", run_name, servers=("fc",))
        self.rng = rng or random.SystemRandom()
        self.rdiag_sources = []   # by RDIAG_SOURCES' order: each source, or None for one that does not run

    def phase_list(self):
        return (("build", self.phase_build), ("dump", self.phase_dump), ("restore", self.phase_restore),
                ("golden", self.phase_golden), ("source", self.phase_source),
                ("restorediag", self.phase_restorediag))

    def summary(self):
        return summary_rdiag(self.samples, self.checks)

    def phase_restorediag(self):
        if not self.check("diag_kvm", os.path.exists("/dev/kvm")):
            raise Abort()
        os.makedirs(FC_RUN, mode=0o700, exist_ok=True)
        uffd = uffd_ready()
        plan = rdiag_plan(self.rng)
        self.sample("rdiag_plan", copies=len(plan), arms=len(RDIAG_ARMS), repeats=RDIAG_REPEATS,
                    per_repeat=RDIAG_COPIES, mem_mib=RDIAG_MEM_MIB, cap_s=DEADLINE_S, hold_s=RDIAG_HOLD_S,
                    order=" ".join(RDIAG_ARMS[a][0] for a, _, _ in plan), **uffd)
        try:
            for i in range(len(RDIAG_SOURCES)):
                self.rdiag_source(i)
            for n, (arm, rep, k) in enumerate(plan, start=1):
                self.rdiag_copy(n, arm, rep, k, uffd)
        finally:
            self.stop_sources()
            self.rdiag_sources = []
            huge_pool(0)

    def rdiag_source(self, i):
        """Source i of RDIAG_SOURCES, booted and signed in (start_microvm_source), and
        recorded as rdiag_source; the huge one first reserves the pool for itself and one
        copy (rdiag_pool_pages). One that cannot run is recorded with why and is None in
        rdiag_sources, and the copies of its arms are recorded unrestored."""
        num, huge = RDIAG_SOURCES[i]
        where = {"source": i + 1, "huge_pages": huge}
        pool = {}
        if huge:
            size = meminfo_value("Hugepagesize")
            need = rdiag_pool_pages(RDIAG_MEM_MIB)
            got = huge_pool(need) if size == HUGE_PAGE_KIB else 0
            pool = {"huge_needed": need, "huge_reserved": got, "huge_size_kib": size}
            if got < need:
                huge_pool(0)
                self.rdiag_sources.append(None)
                self.sample("rdiag_source", **where,
                            **rdiag_source_facts(**pool, source_error=SOURCE_ERRORS["huge_pages_short"]))
                return
        src = self.sources[RDIAG_KEYS[i]] = Source("fc", f"mfbs{num}")
        src.dir = f"{self.prof.app_root}/fcsrc{num}"
        boots = sum(1 for s in self.samples if s["kind"] == "boot")
        try:
            ok = self.start_microvm_source(src, huge_pages=bool(huge))
        except Abort:
            raise
        except Exception:  # noqa: BLE001
            note(traceback.format_exc())
            ok = False
        ready = [s["ready_ms"] for s in self.samples if s["kind"] == "boot"][boots:]
        if not ok:
            self.stop_source(self.sources.pop(RDIAG_KEYS[i]))
            if huge:
                huge_pool(0)
            self.rdiag_sources.append(None)
            self.sample("rdiag_source", **where, **rdiag_source_facts(ready[-1] if ready else -1, **pool,
                                                                      source_error=SOURCE_ERRORS["not_ready"]))
            return
        used = meminfo_value("HugePages_Total") - meminfo_value("HugePages_Free") if huge else -1
        self.rdiag_sources.append(src)
        self.sample("rdiag_source", **where, **rdiag_source_facts(ready[-1] if ready else -1, proc_memory(src.vm.pid),
                                                                  **pool, pool_used=used))

    def rdiag_copy(self, n, arm, rep, k, uffd):
        """Copy n of the plan: arm (an index of RDIAG_ARMS) for its repeat rep, copy k,
        from a Full snapshot of the arm's source taken for it, restored in a namespace of
        its own, timed to its signed-in page, kept RDIAG_HOLD_S more and removed;
        recorded as rdiag_copy. Only the sources' Firecrackers may run when it starts
        (diag_one_copy), and nothing of it may be left after (copies_cleaned)."""
        _, si, backend, _ = RDIAG_ARMS[arm]
        procs = [comm for _, comm, _ in processes()]
        alive, handlers = procs.count("firecracker"), procs.count(UFFD_COMM)
        running = sum(1 for s in self.rdiag_sources if s is not None)
        if not self.check("diag_one_copy", alive == running and handlers == 0, copy=n, alive=alive, sources=running,
                          handlers=handlers):
            raise Abort()
        where = {"copy": n, "arm": arm + 1, "rep": rep, "k": k, "source": si + 1}
        src = self.rdiag_sources[si] if si < len(self.rdiag_sources) else None
        if src is None:
            error = RESTORE_ERRORS["source_unavailable"]
        elif backend == "Uffd" and not (uffd["uffd_kernel"] and uffd["uffd_handler"]):
            error = RESTORE_ERRORS["uffd_unavailable"]
        else:
            # As before a measured copy: the disk settled, and the source's session from
            # before the snapshot kept (never a sign-in in the timed window).
            mf.settle()
            error = 0 if self.warm_source(src) else RESTORE_ERRORS["session_lost"]
        if error:
            self.sample("rdiag_copy", **where, **rdiag_copy_facts(restore_error=error))
            return
        c = Copy("fc", RDIAG_METHOD, rep, n)
        cdir = f"{self.prof.app_root}/{c.name}"
        console = f"{self.private}/fc-rdiag{n}.log"
        sock = f"{FC_RUN}/{c.name}.uffd"
        sampler, handler = VmSampler(), None
        timings, res, fc, handler_mem, image = {}, None, None, None, -1
        self.live.append(c)
        try:
            netns("create", c.ns, "tap")
            r = netns("check", c.ns, "tap", check=False)
            with open(f"{self.private}/net-{c.ns}-rdiag{n}.txt", "w") as f:
                f.write(r.stdout + (r.stderr or ""))
            ok, facts = copy_route_facts(r.stdout, r.returncode, taps=1)
            if not self.check("copy_route_closed", ok, **where, **facts):
                raise Abort()
            # The copy's server asks for the database where the source's does: the process
            # source's, by its own name (no fork, so no rename).
            c.fwds.append(self.start_forwarder(c.ns, f"{FC_HOST}:{mf.PGPORT}", str(mf.PGPORT)))
            c.fwds.append(self.start_forwarder(c.ns, f"127.0.0.1:{mf.APP_PORT}", f"{FC_GUEST}:{FC_RELAY_PORT}",
                                               inside=True))
            os.makedirs(cdir, mode=0o700)
            sampler.start()
            t0 = time.monotonic()
            try:
                t_capture, t_files, t_resumed = self.snapshot_source(src, cdir)
            except Exception:  # noqa: BLE001
                note(traceback.format_exc())
                error = RESTORE_ERRORS["snapshot_failed"]
            if not error:
                image = sum(os.path.getsize(f"{cdir}/{name}") for name in ("vm.state", "vm.mem"))
                t_r0 = time.monotonic()
                try:
                    if backend == "Uffd":
                        handler = self.start_handler(c.ns, sock, f"{cdir}/vm.mem", f"{self.private}/uffd-rdiag{n}.log")
                    c.server = MicroVM(c.ns, cdir, f"{FC_RUN}/{c.name}.sock", console)
                    c.server.start()
                    c.server.api("PUT", "/snapshot/load", rdiag_load(arm, cdir, sock))
                except Exception:  # noqa: BLE001
                    note(traceback.format_exc())
                    error = RESTORE_ERRORS["restore_failed"]
            if not error:
                t_server = time.monotonic()
                with in_netns(c.ns):
                    res = self.wait_page(c, t0 + DEADLINE_S, src)
                fc, handler_mem = proc_memory(c.server.pid), (proc_memory(handler.pid) if handler else None)
                timings = {"capture_ms": ms_between(t0, t_capture), "paused_ms": ms_between(t0, t_resumed),
                           "files_ms": ms_between(t_capture, t_files), "restore_ms": ms_between(t_r0, t_server)}
                if res.get("first"):
                    timings["first_response_ms"] = ms_between(t0, res["first"])
                if res.get("kept"):
                    timings.update(page_ms=ms_between(t0, res["t"]), server_ms=ms_between(t_r0, res["t"]))
                time.sleep(RDIAG_HOLD_S)
        finally:
            sampler.stop()
            if handler is not None:
                with contextlib.suppress(ProcessLookupError):
                    handler.kill()
                handler.wait()
            with contextlib.suppress(FileNotFoundError):
                os.unlink(sock)
            self.remove_copy(c)
        state = self.cleanup_state()
        if not self.check("copies_cleaned", cleaned(state), **where, **state):
            raise Abort()
        self.sample("rdiag_copy", **where, **rdiag_copy_facts(timings, res, fc, handler_mem, read_console(console)[0],
                                                              sampler.steal, sampler.mem, image, error))
        say(f"restore diagnostic copy {n} of arm {RDIAG_ARMS[arm][0]}: "
            + (f"page {timings['page_ms']:.0f} ms" if "page_ms" in timings else "no page on the kept session"))


def ms_between(t0, t1):
    return round((t1 - t0) * 1000, 1)


def summary_rdiag(samples, checks):
    """The restore diagnostic's summary: its plan, one row per source and per copy in
    the order they ran, each arm's medians over the copies that kept the session, and
    the checks."""
    plan = [s for s in samples if s["kind"] == "rdiag_plan"]
    sources = [s for s in samples if s["kind"] == "rdiag_source"]
    copies = [s for s in samples if s["kind"] == "rdiag_copy"]
    failed = [c for c in checks if not c["ok"]]
    out = ["# Stage B restore diagnostic (quick run)", "",
           "Copies restored one at a time from two microVM sources that run throughout, one on 4 KiB pages and one "
           "on 2 MiB huge pages. Arm a: a File restore of the first source. Arm b: a File restore of the second on "
           "the default pages. Arm c: a Uffd restore of the second on its huge pages, its faults served by the "
           "handler. Each copy has a Full snapshot of its own and the session from before it, and no database fork. "
           "Times run from the source's pause; the restore's and the server's from the restore's start. Faults and "
           "memory are Firecracker's and the handler's when the page came. Not a measured run: none of it goes to "
           "results.", "",
           f"Checks: {len(checks) - len(failed)} of {len(checks)} pass.", ""]
    for s in plan:
        out += [f"Plan: {s['copies']} copies, {s['arms']} arms each {s['repeats']} times {s['per_repeat']} copies "
                f"in the order of arms {s['order']}, each waited for at most {s['cap_s']} s and kept {s['hold_s']} s "
                f"after its page. Sources of {s['mem_mib']} MiB. Userfaultfd in the kernel: {s['uffd_kernel']}; "
                f"the handler with its sha256: {s['uffd_handler']}.", ""]
    out += ["## Sources", "",
            "| source | huge pages | running | error | ready (ms) | huge pages needed | reserved | in use | "
            "page size (KiB) | Firecracker resident peak (KiB) | Firecracker huge pages (KiB) | largest page (KiB) |",
            "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for s in sources:
        out.append(f"| {s['source']} | {s['huge_pages']} | {s['running']} | {s['source_error']} | {s['ready_ms']} | "
                   f"{s['huge_needed']} | {s['huge_reserved']} | {s['pool_used']} | {s['huge_size_kib']} | "
                   f"{s['fc_hwm_kib']} | {s['fc_hugetlb_kib']} | {s['fc_page_kib']} |")
    out += ["", "## Copies", "",
            "| copy | arm | repeat | restored | error | kept | restore (ms) | server (ms) | page (ms) | "
            "minor faults | major faults | resident peak (KiB) | huge pages (KiB) | largest page (KiB) | "
            "handler minor faults | handler major faults | guest steal (median) | VM steal (median) |",
            "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for s in copies:
        out.append(f"| {s['copy']} | {RDIAG_ARMS[s['arm'] - 1][0]} | {s['rep']} | {s['restored']} | "
                   f"{s['restore_error']} | {s['session_kept']} | {s['restore_ms']} | {s['server_ms']} | "
                   f"{s['page_ms']} | {s['fc_minflt']} | {s['fc_majflt']} | {s['fc_hwm_kib']} | {s['fc_hugetlb_kib']} | "
                   f"{s['fc_page_kib']} | {s['handler_minflt']} | {s['handler_majflt']} | {s['guest_steal_median']} | "
                   f"{s['vm_steal_median']} |")
    out += ["", "## Arms", "", "Lower medians over each arm's copies that kept the session (-1 with none).", "",
            "| arm | copies | kept | restore (ms) | server (ms) | page (ms) | minor faults | major faults | "
            "resident peak (KiB) | handler minor faults | guest steal | VM steal |",
            "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for a, (letter, *_) in enumerate(RDIAG_ARMS, start=1):
        mine = [s for s in copies if s["arm"] == a]
        kept = [s for s in mine if s["session_kept"]]
        med = {key: median_or_unread([s[key] for s in kept if s[key] >= 0])
               for key in ("restore_ms", "server_ms", "page_ms", "fc_minflt", "fc_majflt", "fc_hwm_kib",
                           "handler_minflt", "guest_steal_median", "vm_steal_median")}
        out.append(f"| {letter} | {len(mine)} | {len(kept)} | {med['restore_ms']} | {med['server_ms']} | "
                   f"{med['page_ms']} | {med['fc_minflt']} | {med['fc_majflt']} | {med['fc_hwm_kib']} | "
                   f"{med['handler_minflt']} | {med['guest_steal_median']} | {med['vm_steal_median']} |")
    out += ["", "## Checks", ""] + [f"- {'PASS' if c['ok'] else 'FAIL'} {c['check']} "
                                    + " ".join(f"{k}={v}" for k, v in c.items() if k not in ("check", "ok"))
                                    for c in checks]
    return "\n".join(out) + "\n"


# ---------------------------------------------------------------- scrub and main

def scrub(keep_run=None):
    """Stops what stage B started (sweep-b.sh), removes the copies' trees and the
    source's data directory and the microVMs' folders, then runs mf.py's scrub (which
    keeps keep_run's folder, the run that is going on, and no other run's). Fails when
    sweep-b.sh failed, or a stage B namespace, a database or application process, a
    forwarder, a microVM, a uffd handler or a container, running or stopped, is still there (a container
    list that cannot be read counts as one). As in mf.py's scrub, a step that fails does
    not stop the later ones: mf.py's scrub (the subject's data, the core dumps last) runs
    whatever tree could not be removed, and the scrub then fails with the first error."""
    errors = []

    def step(fn, *args):
        try:
            fn(*args)
        except Exception as e:
            errors.append(e)

    def remove_copies(root):
        for name in os.listdir(root) if os.path.isdir(root) else []:
            d = os.path.join(root, name)
            for e in os.listdir(d) if os.path.isdir(d) else []:
                if re.fullmatch(r"copy\d+|bsrc|nlive|fcsrc\d+|fcdiag\d+|fcstage", e):
                    step(remove_tree, os.path.join(d, e))

    swept = run(["bash", f"{HERE}/sweep-b.sh"], check=False).returncode
    if swept == 3:
        mf.say("scrub: Docker did not start")
    swept = swept == 0
    for root in ("/data/app", "/data/pg"):
        step(remove_copies, root)
    shutil.rmtree(COPY_SOCK, ignore_errors=True)
    shutil.rmtree(CRIU_IMG, ignore_errors=True)
    shutil.rmtree(FC_RUN, ignore_errors=True)
    shutil.rmtree(NEON_ROOT, ignore_errors=True)
    step(mf.scrub, keep_run)
    left = sum(1 for n in netns_list() if re.fullmatch(r"mfbs?\d+", n))
    left += sum(1 for pid, comm, uid in processes()
                if comm in ("postgres", "firecracker", UFFD_COMM) or "nsfwd.py" in cmdline(pid))
    left += len(mf.Server.pids())
    left += appdata.running()["containers"]
    if left or not swept:
        print("scrub: something of stage B is still there", file=sys.stderr)
    if errors:
        raise errors[0]
    return 1 if left or not swept else 0


def main(argv):
    mf.no_cores()
    if argv[1:2] == ["scrub"] and (len(argv) == 2 or (len(argv) == 3 and mf.RUN_NAME.fullmatch(argv[2]))):
        return scrub(argv[2] if len(argv) == 3 else None)
    if len(argv) == 5 and argv[1] == "stage-b" and argv[3] in MODES_B:
        fault = os.environ.get("MF_FAULT", "")
        if fault and fault not in FAULTS_B:
            print("stage-b: unknown fault", file=sys.stderr)
            return 2
        listed = os.environ.get("MF_SERVERS", "")
        servers = tuple(listed.split(",")) if listed else None
        if servers is not None and (not set(servers) <= set(SERVERS) or argv[3] != "quick"):
            print("stage-b: MF_SERVERS lists server methods, for a quick run only", file=sys.stderr)
            return 2
        diag = os.environ.get("MF_BOOT_DIAG", "")
        if diag not in ("", "1") or (diag and (argv[3] != "quick" or servers is not None or fault)):
            print("stage-b: MF_BOOT_DIAG=1 is for a quick run with neither MF_SERVERS nor MF_FAULT", file=sys.stderr)
            return 2
        rdiag = os.environ.get("MF_RESTORE_DIAG", "")
        if rdiag not in ("", "1") or (rdiag and (argv[3] != "quick" or servers is not None or fault or diag)):
            print("stage-b: MF_RESTORE_DIAG=1 is for a quick run with neither MF_SERVERS, MF_FAULT nor MF_BOOT_DIAG",
                  file=sys.stderr)
            return 2
        prof = mf.Profile(argv[2])
        out, private = prof.run_dirs(argv[4])
        os.makedirs(out, exist_ok=True)
        os.makedirs(private, exist_ok=True)
        mf.LOG = open(f"{private}/run.log", "a")
        os.makedirs(prof.pg_root, exist_ok=True)
        run(["chown", "postgres:postgres", prof.pg_root, private])
        os.chmod(private, 0o770)
        os.chmod(os.path.dirname(private), 0o711)
        os.chmod("/data/private", 0o711)
        if diag:
            return BootDiag(prof, argv[4]).run()
        if rdiag:
            return RestoreDiag(prof, argv[4]).run()
        return StageB(prof, argv[3], argv[4], fault, servers).run()
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
