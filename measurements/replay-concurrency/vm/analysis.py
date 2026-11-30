"""What the bench computes from its runs, and the checks that give the numbers
their meaning. Standard library only, no I/O beyond the files it is handed,
so vm/test_analysis.py runs it on the host.

Job 1 (startup): which source each differing Go startup replay comes from.
Job 2 (load): what a replay of the Python build gives with 16 requests in
flight, with the control's log kept per load client.

A run is a dict, one line of runs.jsonl.gz (read_runs); bench.py fills it from the run's
files with the parse functions here, and evaluate() checks and summarizes
all of them. The fields each check reads are named in its docstring.
"""

import base64
import collections
import gzip
import hashlib
import json
import os

PROTOCOL_3 = 196608  # PostgreSQL protocol 3.0, the startup message's code
STARTUP_CONNECTIONS = 16  # the Go service opens 16 connections at start
SOURCE_LABELS = ("thread", "draws", "mixed", "unattributed")
DIFFERING_LABELS = SOURCE_LABELS + ("unobserved",)  # the labels of a differing replay
REPLAY_LABELS = ("identical",) + DIFFERING_LABELS
# The parameters lib/pq v1.10.9 sends for the service's DSN: its options map
# holds these five and host, port and sslmode, which stay in the driver.
WIRE_PARAMS = frozenset(("extra_float_digits", "user", "database", "client_encoding", "datestyle"))
# The Go runtime settings of every startup run: no garbage collection, and a
# trace line for any cycle that starts all the same (check_startup_gc).
STARTUP_GO_ENV = {"GOGC": "off", "GODEBUG": "gctrace=1"}
CREATE_FIELDS = ("seq", "order_id", "customer", "item", "qty", "warehouse", "quote_id", "unit_cents",
                 "total_cents", "created_at", "quoted_at")
FEW_VALUES = 50  # a field with fewer distinct recorded values is reported as changed, never as moved


# ---------------------------------------------------------------- shared

UTC_ZONES = frozenset(("UTC", "Etc/UTC"))


def zone_problems(localtime_target, pg_timezone):
    """Why the bench may not start, as far as time zones go: [] when the guest (its /etc/localtime, resolved) and
    PostgreSQL (SHOW timezone) both run in UTC. The guest takes the host's zone by default and PostgreSQL reports
    its zone to every client, which the recordings keep, so another zone would put the host's zone name in the
    output. The reasons never name the zone."""
    problems = []
    if localtime_target.partition("zoneinfo/")[2] not in UTC_ZONES:
        problems.append("the guest's /etc/localtime is not UTC")
    if pg_timezone not in UTC_ZONES:
        problems.append("PostgreSQL's timezone is not UTC")
    return problems


# The guest's own package upgrades. Ubuntu's apt-daily-upgrade timer fired
# under the final of 2026-11-27 and needrestart restarted PostgreSQL mid-run;
# vm/provision.sh masks these units and bench.py guards against the class.
UPGRADE_UNITS = ("apt-daily.timer", "apt-daily-upgrade.timer", "unattended-upgrades.service")
# pgrep's pattern for a package job at the start (process names, cut at 15 characters as the kernel keeps them).
PACKAGE_JOB_PATTERN = "^(apt|apt-get|dpkg|unattended-upgr|apt.systemd.dai)$"


def unmasked_units(units, is_enabled_out):
    """The units that `systemctl is-enabled UNITS` (one state per line, in the units' order) does not report as
    masked, each with its state; [] when every one is masked. vm/provision.sh fails on any."""
    states = is_enabled_out.split("\n")
    out = []
    for i, unit in enumerate(units):
        state = states[i].strip() if i < len(states) else ""
        if state != "masked":
            out.append(f"{unit} ({state or 'no state'})")
    return out


def unattended_upgrades(uu_log, apt_history):
    """Each unattended upgrade that planned packages, as (start, planned, installed): uu_log is
    /var/log/unattended-upgrades/unattended-upgrades.log, apt_history /var/log/apt/history.log, and installed
    counts the planned packages that unattended-upgrade's own entries in apt's history installed or upgraded
    between this start and the next. An entry with no End-Date was cut off before apt finished it, so it counts
    as installing nothing. installed < planned is an upgrade cut short, as the VM's stop did to the one under the
    final of 2026-11-27; bench.py writes these into versions.txt."""
    runs = []  # [start, planned names]
    for line in uu_log.splitlines():
        stamp = " ".join(line.split()[:2]).split(",")[0]
        if "INFO Starting unattended upgrades script" in line:
            runs.append([stamp, set()])
        elif "INFO Packages that will be upgraded:" in line and runs:
            runs[-1][1] = set(line.partition("upgraded:")[2].split())
    done = []  # (start date, names) of unattended-upgrade's entries in apt's history
    for block in apt_history.split("\n\n"):
        fields = dict(line.partition(": ")[::2] for line in block.strip().splitlines() if ": " in line)
        if (fields.get("Commandline", "").endswith("unattended-upgrade") and "Start-Date" in fields
                and "End-Date" in fields):
            names = set()
            for key in ("Upgrade", "Install"):
                for entry in fields.get(key, "").split("), "):
                    if entry.strip():
                        names.add(entry.split()[0].split(":")[0])
            done.append((" ".join(fields["Start-Date"].split()), names))
    out = []
    for i, (start, planned) in enumerate(runs):
        if not planned:
            continue
        end = runs[i + 1][0] if i + 1 < len(runs) else "9999"
        installed = set().union(*[n for t, n in done if start <= t < end]) & planned
        out.append((start, len(planned), len(installed)))
    return out


def package_jobs(pgrep_rc, pgrep_out, pgrep_err=""):
    """Why the bench may not start, as far as package jobs go, from `pgrep -l PACKAGE_JOB_PATTERN`'s exit status
    and output: [] only when pgrep exited 1 (no process matched) and printed nothing. An upgrade running beside the
    bench takes CPU from it even when it restarts nothing. Any other status (2 for a bad pattern, 3 for a fatal
    error) means the processes were not read, so it is a reason too, as is a status that disagrees with the output."""
    names = [line.split()[-1] for line in pgrep_out.splitlines() if line.strip()]
    if pgrep_rc == 1 and not names:
        return []
    if pgrep_rc == 0 and names:
        return [f"an apt or dpkg process was running at the start: {', '.join(names)}"]
    err = " ".join(pgrep_err.split())
    return [f"pgrep exited {pgrep_rc} with {len(names)} processes listed, so the apt and dpkg processes at the start"
            f" are unknown{': ' + err if err else ''}"]


def guest_changes(start, end):
    """What changed in the guest under the bench, one reason per change: start and end are bench.guest_state()'s
    dicts (boot_id, postmaster_start, which is None when PostgreSQL does not answer, and dpkg_status_sha)."""
    reasons = []
    if start["boot_id"] != end["boot_id"]:
        reasons.append("the guest rebooted during the run")
    if start["postmaster_start"] != end["postmaster_start"]:
        reasons.append("PostgreSQL restarted during the run (or does not answer at its end)")
    if start["dpkg_status_sha"] != end["dpkg_status_sha"]:
        reasons.append("the guest's packages changed during the run")
    return reasons


def dir_sha(path):
    """SHA-256 over every regular file under path: its relative path and the SHA-256 of its content."""
    h = hashlib.sha256()
    for root, dirs, files in os.walk(path):
        dirs.sort()
        for name in sorted(files):
            p = os.path.join(root, name)
            if os.path.islink(p) or not os.path.isfile(p):
                continue
            with open(p, "rb") as f:
                digest = hashlib.sha256(f.read()).hexdigest()
            h.update(f"{os.path.relpath(p, path)}\0{digest}\n".encode())
    return h.hexdigest()


def check_recording_unchanged(run):
    """A replay must run against the recording as it was made: run['rec_sha'] is
    the recording's hash taken when it was made, rec_sha_before and rec_sha_after
    the hashes taken just before and just after this replay."""
    want = run.get("rec_sha")
    for k in ("rec_sha_before", "rec_sha_after"):
        if not want or run.get(k) != want:
            return f"{run['name']}: recording {run['rec']} hash {k} {run.get(k)} is not the recorded {want}"
    return None


def check_control_replay(run):
    """A control replay must answer every clock and random read from the
    recording: no real wall-clock value, no real random byte, no open of
    /dev/(u)random, no read past the end of the log (the control answers it
    with zeros), and in the Go build the AT_RANDOM bytes replayed."""
    s = run.get("ctl")
    if s is None:
        return f"{run['name']}: no control stats (the control did not run)"
    bad = [k for k in ("wall_real", "random_real", "random_dev_opens", "wall_exhausted", "random_exhausted")
           if s.get(k, 0) != 0]
    if run.get("build") == "go" and s.get("at_random") != 1:
        bad.append("at_random")
    return f"{run['name']}: control replay did not answer from its log: {', '.join(bad)}" if bad else None


def log_values(text):
    """How many values a control log holds: W lines and R bytes (format in src/ctl/ctl.h)."""
    out = {"wall": 0, "random": 0}
    for line in text.splitlines():
        p = line.split()
        if p and p[0] == "W":
            out["wall"] += 1
        elif p and p[0] == "R":
            out["random"] += len(p[2]) // 2
    return out


def unread(values, stats):
    """What a replay left unread of its log (values from log_values, stats its
    control stats). Reported, not checked: a replay that reads fewer values than
    its recording still answered every read it made from the log; the shortfall
    is part of how it diverged."""
    return {"wall": values["wall"] - stats.get("wall_replayed", 0),
            "random": values["random"] - stats.get("random_replayed", 0)}


# ---------------------------------------------------------------- job 1: startup

def parse_startup_log(text):
    """The tracer's samples (format in src/ctl/ctl.h): one dict per S line, in
    order, with its packet (hex) and, as 'pre', the sample of its connection's
    P line. A connection's P line is the P line of the same goroutine since that
    goroutine's previous S line; 'pre_count' says how many there were, and pre
    is None unless there was exactly one. A state is [seed, i, c], or None when
    unreadable."""
    out, pending = [], collections.defaultdict(list)
    for line in text.splitlines():
        p = line.split()
        if not p or p[0] not in ("P", "S"):
            continue
        if len(p) != (9 if p[0] == "P" else 10):
            raise ValueError(f"malformed startup line: {line[:120]}")
        s = {"k": int(p[1]), "thread": int(p[2]), "tid": int(p[3]), "g": p[4], "m": int(p[5]),
             "state": None if p[6] == "-" else [p[6], int(p[7]), int(p[8])]}
        if p[0] == "P":
            pending[s["g"]].append(s)
            continue
        pre = pending.pop(s["g"], [])
        s.update(packet=p[9], pre=pre[0] if len(pre) == 1 else None, pre_count=len(pre))
        out.append(s)
    return out


def proxy_startups(pg_lines):
    """The startup messages the database proxy received, in connection order, as hex of
    the message after its length field (protocol code and parameters). SSL and GSS
    requests are not startup messages and are left out."""
    by_conn = {}
    for line in pg_lines:
        e = json.loads(line)
        if e.get("dir") != "C" or e.get("type") != "startup":
            continue
        payload = base64.b64decode(e.get("payload") or "")
        if len(payload) >= 4 and int.from_bytes(payload[:4], "big") == PROTOCOL_3:
            by_conn.setdefault(e["conn"], payload.hex())
    return [by_conn[c] for c in sorted(by_conn)]


def param_order(payload_hex):
    """The parameter names of a startup message, in the order sent."""
    parts = bytes.fromhex(payload_hex)[4:].split(b"\0")
    return tuple(parts[i].decode(errors="replace") for i in range(0, len(parts) - 1, 2) if parts[i])


def check_startup_count(run):
    """Every run, recording or replay, must show the service's 16 startup messages (run['payloads'])."""
    n = len(run.get("payloads") or [])
    return None if n == STARTUP_CONNECTIONS else f"{run['name']}: {n} startup messages, not {STARTUP_CONNECTIONS}"


def check_observer_aligned(run):
    """In an observed arm the tracer's k-th startup write (run['obs']) must be the
    proxy's k-th startup message (run['payloads']), be joined to exactly one
    .pgpass sample, and both samples must carry a readable M and generator
    state; otherwise the samples cannot be matched to the connections they
    explain."""
    obs, payloads = run.get("obs") or [], run.get("payloads") or []
    if len(obs) != len(payloads):
        return f"{run['name']}: tracer saw {len(obs)} startup writes, proxy {len(payloads)} startup messages"
    for k, (o, p) in enumerate(zip(obs, payloads)):
        if o["k"] != k or o["packet"][8:] != p:
            return f"{run['name']}: startup write {k} is not the proxy's message {k}"
        if o["pre_count"] != 1:
            return f"{run['name']}: startup write {k} has {o['pre_count']} .pgpass samples, not one"
        for point, s in (("startup write", o), (".pgpass sample", o["pre"])):
            if s["m"] < 0 or s["state"] is None:
                return f"{run['name']}: {point} {k} has no readable M or generator state"
    return None


def check_held_fixed(run):
    """In the locked arm the service holds its connection loop on one thread, so
    all 16 connections of a run must be sampled on one M, at both points;
    otherwise the lock did not hold and the arm measures nothing. Whether that
    M is the recording's is a result (the contingency), not a check."""
    obs = run.get("obs") or []
    ms = sorted({o["m"] for o in obs} | {o["pre"]["m"] for o in obs if o.get("pre")})
    return f"{run['name']}: locked arm, connections sampled on {len(ms)} Ms {ms}, not one" if len(ms) != 1 else None


def check_startup_options(run):
    """lib/pq orders the startup parameters by iterating its map of the
    connection's options twice (README). With 8 options or fewer the map is a
    single group whose order the two iteration draws set alone; with more, the
    hash seed comes in. The service's DSN gives 8. A PG* variable in the
    service's environment (run['env_keys']) or a .pgpass file in its home
    (run['home_files']) would add options, so neither may be there, and every
    startup message (run['payloads']) must carry WIRE_PARAMS, each once."""
    env, home = run.get("env_keys"), run.get("home_files")
    if env is None or home is None:
        return f"{run['name']}: the service's environment or home was not recorded"
    pg = [k for k in env if k.startswith("PG")]
    if pg:
        return f"{run['name']}: PG variables in the service's environment: {pg}"
    if ".pgpass" in home:
        return f"{run['name']}: a .pgpass in the service's home"
    for k, p in enumerate(run.get("payloads") or []):
        names = param_order(p)
        if len(names) != len(set(names)) or set(names) != WIRE_PARAMS:
            return f"{run['name']}: startup message {k} carries {list(names)}, not {sorted(WIRE_PARAMS)}"
    return None


def gc_cycles(text):
    """The garbage-collection cycles a Go program's output reports under
    GODEBUG=gctrace=1: one line 'gc N @...' per cycle."""
    return sum(1 for line in text.splitlines() if line.startswith("gc ") and line[3:].split(" @")[0].isdigit())


def check_startup_gc(run):
    """An allocation can park the goroutine between a map draw and its sample
    (starting a GC cycle, or a mark assist during one), and it may resume on
    another M, which no sample would show. So every startup run has the Go
    runtime settings STARTUP_GO_ENV (run['go_env']) and its output reports no
    GC cycle (run['gc_cycles'], from gc_cycles)."""
    if run.get("go_env") != STARTUP_GO_ENV:
        return f"{run['name']}: Go runtime settings {run.get('go_env')}, not {STARTUP_GO_ENV}"
    if run.get("gc_cycles") != 0:
        return f"{run['name']}: {run.get('gc_cycles')} GC cycles during startup, not 0"
    return None


def _points(obs):
    """A connection's two samples, P (before the dial) then S (at the startup write)."""
    return (("P", obs.get("pre")), ("S", obs))


def connection_source(rec_obs, rep_obs):
    """Why one connection's startup message may differ between a recording and a
    replay, from the samples at both points: thread when the M differs at either
    point (a draw came from another M's generator), draws when the M is the same
    at both and the generator state differs at either (the same M, at another
    point of its stream), none when every sample matches or one is missing."""
    pairs = [(a, b) for (_, a), (_, b) in zip(_points(rec_obs), _points(rep_obs))]
    if any(a is None or b is None for a, b in pairs):
        return "none"
    if any(a["m"] != b["m"] for a, b in pairs):
        return "thread"
    if any(a["state"] != b["state"] for a, b in pairs):
        return "draws"
    return "none"


def _contingency_key(order_same, rec_obs, rep_obs):
    """order, then m and state at P and at S, each same/differs (missing when a sample is)."""
    out = ["order-same" if order_same else "order-differs"]
    for (point, a), (_, b) in zip(_points(rec_obs), _points(rep_obs)):
        for f in ("m", "state"):
            out.append(f"{point}:{f}-" + ("missing" if a is None or b is None else
                                          "same" if a[f] == b[f] else "differs"))
    return " ".join(out)


def attribute_replay(rec, rep):
    """Compares a replay's startup messages with its recording's, connection by
    connection. Returns the differing connections, the replay's labels (a list
    that holds exactly one of REPLAY_LABELS) and, when both runs were observed,
    one contingency key per connection (_contingency_key).

    A differing replay is labelled from its differing connections' sources:
    thread when all are thread, draws when all are draws, mixed when there are
    both, unattributed when any is none (or could not be compared), and
    unobserved when the runs were not sampled (the plain arm)."""
    a, b = rec["payloads"], rep["payloads"]
    differing = [k for k in range(max(len(a), len(b))) if k >= len(a) or k >= len(b) or a[k] != b[k]]
    out = {"differing": differing, "contingency": []}
    ro, po = rec.get("obs"), rep.get("obs")
    if not differing:
        out["labels"] = ["identical"]
    elif ro is None or po is None:
        out["labels"] = ["unobserved"]
    else:
        sources = [connection_source(ro[k], po[k]) if k < len(ro) and k < len(po) else "none" for k in differing]
        if "none" in sources:
            out["labels"] = ["unattributed"]
        elif len(set(sources)) == 1:
            out["labels"] = [sources[0]]
        else:
            out["labels"] = ["mixed"]
    if ro is not None and po is not None:
        for k in range(min(len(a), len(b), len(ro), len(po))):
            out["contingency"].append(_contingency_key(a[k] == b[k], ro[k], po[k]))
    return out


def tally_attribution(attributions):
    """Counts the replays per label. Every replay must have exactly one label, the
    identical ones 'identical' and the differing ones one of DIFFERING_LABELS, so
    that those labels sum to the number of differing replays, counted apart from
    the labels. Returns (tally, failures)."""
    tally = collections.Counter()
    failures = []
    for name, at in attributions:
        labels = at["labels"]
        tally.update(labels)
        if len(labels) != 1:
            failures.append(f"{name}: {len(labels)} labels {labels}, not one")
        elif at["differing"] and labels[0] not in DIFFERING_LABELS:
            failures.append(f"{name}: differs in {len(at['differing'])} connections but labelled {labels[0]}")
        elif not at["differing"] and labels[0] != "identical":
            failures.append(f"{name}: identical but labelled {labels[0]}")
    n_differing = sum(1 for _, at in attributions if at["differing"])
    if sum(tally[l] for l in DIFFERING_LABELS) != n_differing:
        failures.append(f"differing labels sum to {sum(tally[l] for l in DIFFERING_LABELS)}, "
                        f"differing replays are {n_differing}")
    return tally, failures


# ---------------------------------------------------------------- job 2: load

def max_in_flight(intervals):
    """The largest number of requests outstanding at once, each request the
    half-open interval [start, end): one that ends when another starts does not
    overlap it."""
    events = sorted([(s, 1) for s, _ in intervals] + [(e, -1) for _, e in intervals])
    cur = best = 0
    for _, d in events:
        cur += d
        best = max(best, cur)
    return best


def check_in_flight(run):
    """A run claims run['clients'] requests in flight, and both ends must have
    had exactly that many at once: the load tool (run['in_flight'],
    max_in_flight over the responses' send and answer times) and the service
    (run['service_in_flight'], the most handlers it ran at once). Fewer means
    the run did not have the concurrency it reports (at the client, or because
    the service took the requests one by one); more means the load tool did not
    hold each client to one request at a time."""
    for side, k in (("load tool", "in_flight"), ("service", "service_in_flight")):
        if run.get(k) != run["clients"]:
            return f"{run['name']}: {run.get(k)} requests in flight at the {side}, {run['clients']} claimed"
    return None


def check_keyed(run):
    """A keyed arm must have made reads under every client's key: bit c of
    run['ctl']['keys_seen'] for client c, 0 <= c < run['clients'] (client c's
    port is the port base + c). A key with no reads means that client's
    requests were not served from its own log."""
    if run["key"] != "client":
        return None
    seen = (run.get("ctl") or {}).get("keys_seen", 0)
    n = run["clients"]
    missing = [c for c in range(n) if not seen >> c & 1]
    if missing or seen >> n:
        return f"{run['name']}: keys seen {seen:#x}, want clients 0..{n - 1} (missing {missing})"
    return None


def answered(kinds, resps):
    """How a load run's requests were answered: responses written, transport
    errors (status 599: no HTTP answer) and creates answered 200."""
    return {"responses": len(resps), "transport_errors": sum(1 for v in resps.values() if v[0] == 599),
            "created": sum(1 for i, v in resps.items() if kinds.get(i) == "create" and v[0] == 200)}


def check_load_answered(run):
    """A load replay must have answered every request over HTTP: one response
    per request (run['responses'], run['load']['requests']), no transport error
    (run['transport_errors']), and one database row per create answered 200
    (run['rows'], run['created']). Other statuses are results of the replay."""
    if run.get("responses") != run["load"].get("requests"):
        return f"{run['name']}: {run.get('responses')} responses to {run['load'].get('requests')} requests"
    if run.get("transport_errors") != 0:
        return f"{run['name']}: {run.get('transport_errors')} transport errors"
    if run.get("rows") != run.get("created"):
        return f"{run['name']}: {run.get('rows')} rows after the replay, {run.get('created')} creates answered 200"
    return None


def check_recording(run):
    """A recording must have had no load error (run['load']['errors']) and must end with
    one database row per create request (run['rows'], run['expected_rows'])."""
    if run["load"].get("errors", 0) != 0:
        return f"{run['name']}: recording had {run['load']['errors']} load errors"
    if run.get("rows") != run.get("expected_rows"):
        return f"{run['name']}: {run.get('rows')} rows after the recording, {run.get('expected_rows')} creates sent"
    return None


def check_offline(run):
    """A replay must not reach the real downstream service (run['real_downstream_listening'])."""
    return f"{run['name']}: the real downstream service was listening" if run.get("real_downstream_listening") else None


def request_kinds(req_lines):
    """idx -> create, recent or stats, from the requests file."""
    out = {}
    for line in req_lines:
        q = json.loads(line)
        out[int(q["idx"])] = "create" if q["method"] == "POST" else ("stats" if q["path"] == "/stats" else "recent")
    return out


def load_responses(lines):
    """idx -> (status, body bytes, client, start_ns, end_ns), from the load tool's output."""
    out = {}
    for line in lines:
        e = json.loads(line)
        out[int(e["idx"])] = (e["status"], base64.b64decode(e.get("body") or ""), e["client"], e["start_ns"],
                              e["end_ns"])
    return out


def _json(body):
    try:
        return json.loads(body)
    except ValueError:
        return None


def field_kind(recorded_values, rep_value):
    """How a create field's replayed value differs from the recorded one: changed when
    the field has few distinct recorded values (a warehouse is one of 5, so it would
    nearly always be found elsewhere), moved when the value was recorded for another
    request, new when it was not recorded at all."""
    if len(recorded_values) < FEW_VALUES:
        return "changed"
    return "moved" if json.dumps(rep_value, sort_keys=True) in recorded_values else "new"


def compare_load(kinds, rec, rep):
    """A replay's responses against its recording's, request by request.
    rec and rep are load_responses() results. Returns counts: differing requests,
    status differences (missing responses included), per create field how many
    creates had it same/changed/moved/new, creates identical but for seq, and how
    many recent-orders and stats reads differed."""
    rec_values = collections.defaultdict(set)
    for idx, kind in kinds.items():
        if kind == "create" and idx in rec and rec[idx][0] == 200:
            j = _json(rec[idx][1])
            if isinstance(j, dict):
                for f, v in j.items():
                    rec_values[f].add(json.dumps(v, sort_keys=True))
    out = {"requests": len(kinds), "differing": 0, "status": 0, "creates": 0, "creates_same_except_seq": 0,
           "create_fields": {f: dict.fromkeys(("same", "changed", "moved", "new"), 0) for f in CREATE_FIELDS},
           "recent_differs": 0, "stats_differs": 0}
    for idx, kind in sorted(kinds.items()):
        a, b = rec.get(idx), rep.get(idx)
        if a is None:
            continue
        same = b is not None and a[:2] == b[:2]
        out["differing"] += 0 if same else 1
        if b is None or a[0] != b[0]:
            out["status"] += 1
            continue
        if kind == "create":
            out["creates"] += 1
            ja, jb = _json(a[1]), _json(b[1])
            if not isinstance(ja, dict) or not isinstance(jb, dict):
                continue
            for f in CREATE_FIELDS:
                if ja.get(f) == jb.get(f):
                    out["create_fields"][f]["same"] += 1
                else:
                    out["create_fields"][f][field_kind(rec_values[f], jb.get(f))] += 1
            if {k: v for k, v in ja.items() if k != "seq"} == {k: v for k, v in jb.items() if k != "seq"}:
                out["creates_same_except_seq"] += 1
        elif not same:
            out[f"{kind}_differs"] += 1
    return out


def compare_rows(rec_rows, rep_rows):
    """The database after a replay against the database after its recording: identical
    row for row in sequence order, and identical as a set of rows when seq (the
    order of the inserts) is left out."""
    def without_seq(rows):
        return sorted(json.dumps({k: v for k, v in r.items() if k != "seq"}, sort_keys=True) for r in rows)
    return {"identical": rec_rows == rep_rows, "identical_except_seq": without_seq(rec_rows) == without_seq(rep_rows)}


def compare_replay(kinds, rec, rep, rec_rows, rep_rows):
    """compare_load and compare_rows together; identical means every response and the
    database identical."""
    c = compare_load(kinds, rec, rep)
    c["db"] = compare_rows(rec_rows, rep_rows)
    c["identical"] = c["differing"] == 0 and c["db"]["identical"]
    return c


def check_sanity_identical(run):
    """The keyed log at one client in flight must give identical replays, as the
    global log does in the record-replay slice; otherwise keying broke the control."""
    c = run.get("comparison") or {}
    if run["arm"] == "keyed-c1" and not c.get("identical"):
        return f"{run['name']}: keyed-c1 replay not identical ({c.get('differing')} requests differ)"
    return None


# ---------------------------------------------------------------- runs file

# How bench.py compresses runs.jsonl: no file name and no time in the header,
# so the same lines always give the same bytes.
GZIP_RUNS = ["gzip", "-n", "-9"]


def read_runs(path):
    """The runs of a runs.jsonl.gz, in the order the bench made them."""
    with gzip.open(path, "rt", encoding="utf-8") as f:
        return [json.loads(line) for line in f]


# ---------------------------------------------------------------- schedule

def startup_schedule(arms, nrec, nrep):
    """Job 1's runs in the order the bench makes them, as (arm, mode, rec, name).

    Round i makes recording i of every arm, then replays each nrep times, the
    arms taking turns run by run; the first arm moves on by one every round.
    So no arm runs in a stretch of time of its own, and none always first."""
    out = []
    for i in range(nrec):
        k = i % len(arms)
        order = arms[k:] + arms[:k]
        out += [(arm, "record", f"startup-{arm}-rec{i}", f"startup-{arm}-rec{i}") for arm in order]
        for j in range(nrep):
            out += [(arm, "replay", f"startup-{arm}-rec{i}", f"startup-{arm}-rep{i * nrep + j}") for arm in order]
    return out


def wilson(k, n, z=1.96):
    """The Wilson score interval (95% with z = 1.96) for k successes in n trials, or None for n = 0."""
    if n == 0:
        return None
    p = k / n
    centre = (p + z * z / (2 * n)) / (1 + z * z / n)
    half = z * (p * (1 - p) / n + z * z / (4 * n * n)) ** 0.5 / (1 + z * z / n)
    return [round(max(0.0, centre - half), 4), round(min(1.0, centre + half), 4)]


# ---------------------------------------------------------------- evaluate

def _range(xs):
    xs = sorted(xs)
    return [xs[0], xs[len(xs) // 2], xs[-1]] if xs else None


def evaluate(runs):
    """Checks every run and summarizes per arm. Returns (summary, failures)."""
    failures = []

    def fail(msg):
        if msg:
            failures.append(msg)

    recs = {(r["job"], r["arm"], r["rec"]): r for r in runs if r["mode"] == "record"}
    summary = {"startup": {}, "load": {}}

    for r in runs:
        if r["mode"] == "replay":
            fail(check_recording_unchanged(r))
            fail(check_control_replay(r))
            if r["job"] == "load":
                fail(check_offline(r))
        if r["job"] == "startup":
            fail(check_startup_count(r))
            fail(check_startup_options(r))
            fail(check_startup_gc(r))
            if r["arm"] != "plain":
                fail(check_observer_aligned(r))
            if r["arm"] == "locked":
                fail(check_held_fixed(r))
        else:
            fail(check_in_flight(r))
            fail(check_keyed(r))
            if r["mode"] == "record":
                fail(check_recording(r))
            else:
                fail(check_load_answered(r))
                fail(check_sanity_identical(r))

    arms = sorted({r["arm"] for r in runs if r["job"] == "startup"})
    for arm in arms:
        attributions, contingency = [], collections.Counter()
        orders = collections.Counter()
        per_rec = collections.defaultdict(lambda: [0, 0])
        for r in runs:
            if r["job"] != "startup" or r["arm"] != arm:
                continue
            orders.update(param_order(p) for p in r.get("payloads") or [])
            if r["mode"] != "replay":
                # Every recording is in the rate's denominator, a replayed one or not.
                per_rec.setdefault(r["rec"], [0, 0])
                continue
            rec = recs.get(("startup", arm, r["rec"]))
            if rec is None:
                fail(f"{r['name']}: its recording {r['rec']} is not among the runs")
                continue
            at = attribute_replay(rec, r)
            attributions.append((r["name"], at))
            contingency.update(at["contingency"])
            per_rec[r["rec"]][0] += 1
            per_rec[r["rec"]][1] += 1 if at["differing"] else 0
        # A recording with no replay says nothing about the rate, and left out it would shrink the denominator
        # unseen: the run fails instead.
        for rec_name, (n, _) in sorted(per_rec.items()):
            if n == 0:
                fail(f"startup {arm}: recording {rec_name} has no replay")
        arm_reps = [r for r in runs if r["job"] == "startup" and r["arm"] == arm and r["mode"] == "replay"]
        tally, tfail = tally_attribution(attributions)
        failures.extend(tfail)
        # The rate is read per recording: whether any replay of a recording
        # differs. Replays of one recording are not independent trials.
        rec_differing = sum(1 for v in per_rec.values() if v[1])
        summary["startup"][arm] = {
            "recordings": len(per_rec),
            "recordings_differing": rec_differing,
            "recordings_differing_wilson95": wilson(rec_differing, len(per_rec)),
            "replays": len(attributions),
            "differing_replays": sum(1 for _, at in attributions if at["differing"]),
            "differing_connections": sum(len(at["differing"]) for _, at in attributions),
            "labels": {l: tally.get(l, 0) for l in REPLAY_LABELS},
            "connections": dict(sorted(contingency.items())),
            "per_recording": {k: {"replays": v[0], "differing": v[1]} for k, v in sorted(per_rec.items())},
            "parameter_orders": len(orders),
            "unread_wall": _range([(r.get("unread") or {}).get("wall", 0) for r in arm_reps]),
            "unread_random": _range([(r.get("unread") or {}).get("random", 0) for r in arm_reps]),
        }

    arms = sorted({r["arm"] for r in runs if r["job"] == "load"})
    for arm in arms:
        reps = [r for r in runs if r["job"] == "load" and r["arm"] == arm and r["mode"] == "replay"]
        cs = [r["comparison"] for r in reps if r.get("comparison")]
        fields = {f: {k: sum(c["create_fields"][f][k] for c in cs) for k in ("same", "changed", "moved", "new")}
                  for f in CREATE_FIELDS}
        summary["load"][arm] = {
            "replays": len(reps),
            "identical": sum(1 for c in cs if c["identical"]),
            "differing_requests": _range([c["differing"] for c in cs]),
            "status_differs": sum(c["status"] for c in cs),
            "creates": sum(c["creates"] for c in cs),
            "creates_same_except_seq": sum(c["creates_same_except_seq"] for c in cs),
            "create_fields": fields,
            "recent_differs": sum(c["recent_differs"] for c in cs),
            "stats_differs": sum(c["stats_differs"] for c in cs),
            "db_identical": sum(1 for c in cs if c["db"]["identical"]),
            "db_identical_except_seq": sum(1 for c in cs if c["db"]["identical_except_seq"]),
            "in_flight": _range([r.get("in_flight") for r in runs if r["job"] == "load" and r["arm"] == arm]),
            "service_in_flight": _range([r.get("service_in_flight") or 0 for r in runs
                                         if r["job"] == "load" and r["arm"] == arm]),
            "keyed_reads": _range([(r.get("ctl") or {}).get("keyed_reads", 0) for r in reps]),
            "unread_wall": _range([(r.get("unread") or {}).get("wall", 0) for r in reps]),
            "unread_random": _range([(r.get("unread") or {}).get("random", 0) for r in reps]),
        }
    return summary, failures


if __name__ == "__main__":
    # python3 -I vm/analysis.py runs.jsonl.gz: the summary evaluate() gives,
    # as bench.py writes it to summary.json less its "parameters".
    # vm/provision.sh: --upgrade-units prints UPGRADE_UNITS, one per line;
    # --check-masked reads `systemctl is-enabled` of them on stdin and exits 1,
    # naming each, if one is not masked.
    import sys
    if sys.argv[1] == "--upgrade-units":
        print("\n".join(UPGRADE_UNITS))
        sys.exit(0)
    if sys.argv[1] == "--check-masked":
        bad = unmasked_units(UPGRADE_UNITS, sys.stdin.read())
        if bad:
            print("not masked: " + ", ".join(bad), file=sys.stderr)
        sys.exit(1 if bad else 0)
    json.dump(evaluate(read_runs(sys.argv[1]))[0], sys.stdout, indent=1)
    print()
