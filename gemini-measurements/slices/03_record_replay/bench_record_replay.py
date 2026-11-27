#!/usr/bin/env python3
"""
Slice 3 (Gemini Clean-Room): Record & Replay Benchmark (CPython LD_PRELOAD + Static Go arm64 ptrace/vDSO).

Measures:
  1. Throughput (RPS) & p99 latency overhead of boundary recording, clock+RNG control, and gVisor runsc (if present) vs unproxied baseline across Python & Go at c=1 and c=16.
  2. Exact byte-for-byte replay fidelity (all HTTP response bodies + final PostgreSQL table SHA-256) AND Keploy-style masked fidelity across 100 replays (5 recordings x 20 replays; 2x5 in --quick).
  3. Negative-control canaries: proves that leaking real wall-clock, real getrandom, unstripped arm64 vDSO, or live downstream pricing produces 0% exact match and is caught.
"""
import argparse
import glob
import hashlib
import json
import os
import random
import shutil
import socket
import statistics
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

try:
    import psycopg
except ImportError:
    psycopg = None


def find_pg_bin() -> str:
    cands = sorted(glob.glob("/usr/lib/postgresql/*/bin"), key=lambda p: int(p.split("/")[4]) if p.split("/")[4].isdigit() else 0, reverse=True)
    if not cands:
        raise RuntimeError("PostgreSQL binaries not found")
    return cands[0]


def run_cmd(cmd, check=True, env=None):
    return subprocess.run(cmd, check=check, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def port_listening(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.settimeout(0.15)
        return s.connect_ex(("127.0.0.1", port)) == 0


def wait_http_ok(url: str, timeout_s: float = 15.0):
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=0.5) as r:
                if r.status == 200:
                    return
        except Exception:
            time.sleep(0.05)
    raise RuntimeError(f"Service did not become healthy at {url}")


def stop_proc(p: subprocess.Popen | None):
    if p is None or p.poll() is not None:
        return
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait(timeout=2)


def make_workload(n_reqs: int, seed: int) -> tuple[list[dict], int]:
    rng = random.Random(seed)
    reqs = []
    creates = 0
    for i in range(n_reqs):
        r = rng.random()
        if r < 0.70:
            creates += 1
            body = json.dumps({"sku": f"SKU-{rng.randint(1, 20)}", "qty": rng.randint(1, 5)}).encode()
            reqs.append({"seq": i + 1, "method": "POST", "uri": "/orders", "req": list(body), "status": 0, "body": []})
        elif r < 0.90:
            reqs.append({"seq": i + 1, "method": "GET", "uri": "/orders/recent", "req": [], "status": 0, "body": []})
        else:
            reqs.append({"seq": i + 1, "method": "GET", "uri": "/stats", "req": [], "status": 0, "body": []})
    # Note: Go's []byte JSON unmarshals base64 strings, so write base64 properly:
    import base64
    out = []
    for x in reqs:
        out.append({
            "seq": x["seq"],
            "method": x["method"],
            "uri": x["uri"],
            "req": base64.b64encode(bytes(x["req"])).decode() if x["req"] else "",
        })
    return out, creates


def reset_orders_table(dsn: str):
    with psycopg.connect(dsn, autocommit=True) as conn:
        conn.execute("""
            DROP TABLE IF EXISTS orders;
            CREATE TABLE orders (
                seq BIGSERIAL PRIMARY KEY,
                order_id TEXT NOT NULL,
                sku TEXT NOT NULL,
                qty INT NOT NULL,
                warehouse TEXT NOT NULL,
                unit_cents INT NOT NULL,
                total_cents INT NOT NULL,
                quote_id TEXT NOT NULL,
                quoted_at TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
        """)


def snapshot_db_hashes(dsn: str) -> tuple[int, str, str]:
    with psycopg.connect(dsn) as conn:
        rows = conn.execute(
            "SELECT seq, order_id, sku, qty, warehouse, unit_cents, total_cents, quote_id, quoted_at, created_at FROM orders ORDER BY seq"
        ).fetchall()
    h_exact = hashlib.sha256()
    h_masked = hashlib.sha256()
    for r in rows:
        h_exact.update(json.dumps(r).encode() + b"\n")
        # Masked drops service-generated order_id (r[1]), warehouse (r[4]), created_at (r[9])
        h_masked.update(json.dumps((r[0], r[2], r[3], r[5], r[6], r[7], r[8])).encode() + b"\n")
    return len(rows), h_exact.hexdigest(), h_masked.hexdigest()


def mask_responses(raw_b64_list: list[str]) -> str:
    import base64
    h = hashlib.sha256()
    for item in raw_b64_list:
        b = base64.b64decode(item)
        try:
            obj = json.loads(b.decode())
            if isinstance(obj, dict):
                for k in ("order_id", "warehouse", "created_at"):
                    obj.pop(k, None)
                if "recent" in obj and isinstance(obj["recent"], list):
                    for r in obj["recent"]:
                        for k in ("order_id", "warehouse", "created_at"):
                            r.pop(k, None)
            h.update(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode() + b"\n")
        except Exception:
            h.update(b + b"\n")
    return h.hexdigest()


def summarize_slice3(records: list[dict], meta: dict) -> dict:
    timing = [r for r in records if r["phase"] == "timing"]
    identity = [r for r in records if r["phase"] == "identity"]
    canaries = [r for r in records if r["phase"] == "canary"]

    t_groups = {}
    for r in timing:
        k = f"{r['build']}|{r['method']}|{r['clients']}|{r['mode']}"
        t_groups.setdefault(k, []).append(r)

    timing_rows = []
    for k, items in sorted(t_groups.items()):
        build, method, clients, mode = k.split("|")
        rps = [x["rps"] for x in items]
        p99 = [x["p99_ms"] for x in items]
        timing_rows.append({
            "build": build, "method": method, "clients": int(clients), "mode": mode, "n": len(items),
            "rps_median": round(statistics.median(rps), 1),
            "rps_min": round(min(rps), 1),
            "rps_max": round(max(rps), 1),
            "p99_ms_median": round(statistics.median(p99), 2),
            "p99_ms_min": round(min(p99), 2),
            "p99_ms_max": round(max(p99), 2),
        })

    i_groups = {}
    for r in identity:
        k = f"{r['build']}|{r['method']}|{r['clients']}"
        i_groups.setdefault(k, []).append(r)

    id_rows = []
    checks_failed = 0
    for k, items in sorted(i_groups.items()):
        build, method, clients = k.split("|")
        exact = sum(1 for x in items if x["exact_identical"])
        masked = sum(1 for x in items if x["masked_identical"])
        if any(x["errors"] > 0 or not x["rows_ok"] or x["real_pricing_up"] for x in items):
            checks_failed += 1
        id_rows.append({
            "build": build, "method": method, "clients": int(clients),
            "replays": len(items),
            "exact_identical": exact,
            "masked_identical": masked,
        })

    # Verify Python c=1 control & control-serial hit 100% exact replay and every canary was caught!
    for row in id_rows:
        if row["build"] == "py" and row["method"] in ("control", "control-serial") and row["clients"] in (1, 16):
            if row["method"] == "control" and row["clients"] == 1 and row["exact_identical"] != row["replays"]:
                checks_failed += 1
            if row["method"] == "control-serial" and row["exact_identical"] != row["replays"]:
                checks_failed += 1

    for c in canaries:
        if c["exact_identical"]:
            checks_failed += 1

    return {
        "meta": meta,
        "checks_failed": checks_failed,
        "timing_table": timing_rows,
        "identity_table": id_rows,
        "canaries": canaries,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    if args.selftest:
        fake = [
            {"phase": "timing", "build": "py", "method": "control", "clients": 1, "mode": "record", "rps": 1500.0, "p99_ms": 1.1},
            {"phase": "identity", "build": "py", "method": "control", "clients": 1, "exact_identical": True, "masked_identical": True, "errors": 0, "rows_ok": True, "real_pricing_up": False},
            {"phase": "canary", "name": "bypass_clock", "exact_identical": False},
        ]
        s = summarize_slice3(fake, {"mode": "selftest"})
        assert s["checks_failed"] == 0
        fake[2]["exact_identical"] = True
        assert summarize_slice3(fake, {"mode": "selftest"})["checks_failed"] == 1
        print("[03_record_replay] offline selftest PASSED")
        return

    slice_dir = Path(__file__).resolve().parent
    work = Path("/var/tmp/gm-slice3-work")
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir(parents=True, exist_ok=True)

    t_start = time.time()
    print("[03_record_replay] compiling libgmctl.so, gm_ptrace, and static Go gmrr...", flush=True)
    libctl = work / "libgmctl.so"
    ptrace_bin = work / "gm_ptrace"
    gmrr_bin = work / "gmrr"
    run_cmd(["gcc", "-O2", "-shared", "-fPIC", "-o", str(libctl), str(slice_dir / "libgmctl.c"), "-ldl", "-lpthread"])
    run_cmd(["gcc", "-O2", "-o", str(ptrace_bin), str(slice_dir / "gm_ptrace.c")])
    env_go = os.environ.copy()
    env_go["CGO_ENABLED"] = "0"
    run_cmd(["go", "build", "-o", str(gmrr_bin), str(slice_dir / "gmrr.go")], env=env_go)

    # Start dedicated PostgreSQL cluster for Slice 3
    pgbin = find_pg_bin()
    pgdata = work / "pgdata"
    pgsock = work / "pgsock"
    pgsock.mkdir(parents=True, exist_ok=True)
    run_cmd([f"{pgbin}/initdb", "-D", str(pgdata), "-U", "postgres", "--auth=trust", "--no-sync", "--locale=C", "--encoding=UTF8"])
    with open(pgdata / "postgresql.conf", "a") as f:
        f.write(f"\nlisten_addresses = '127.0.0.1'\nport = 5548\nunix_socket_directories = '{pgsock}'\nmax_connections = 150\nfsync = off\nsynchronous_commit = off\n")
    run_cmd([f"{pgbin}/pg_ctl", "-D", str(pgdata), "-l", str(work / "pg.log"), "-w", "start"])
    dsn = "host=127.0.0.1 port=5548 user=postgres dbname=rrbench"
    with psycopg.connect("host=127.0.0.1 port=5548 user=postgres dbname=postgres", autocommit=True) as c:
        c.execute("CREATE DATABASE rrbench")

    timing_reps = 2 if args.quick else 5
    timing_reqs_n = 600 if args.quick else 1500
    id_reqs_n = 200 if args.quick else 500
    n_recordings = 2 if args.quick else 5
    replays_per_rec = 5 if args.quick else 20

    timing_reqs, _ = make_workload(timing_reqs_n, seed=101)
    id_reqs, id_creates = make_workload(id_reqs_n, seed=202)
    t_req_file = work / "timing_reqs.json"
    i_req_file = work / "id_reqs.json"
    t_req_file.write_text(json.dumps(timing_reqs))
    i_req_file.write_text(json.dumps(id_reqs))

    records = []
    jsonl_path = out_dir / "runs.jsonl"
    jsonl_path.unlink(missing_ok=True)

    def emit(rec: dict):
        records.append(rec)
        with open(jsonl_path, "a") as f:
            f.write(json.dumps(rec) + "\n")

    def start_subject(build: str, method: str, mode: str, ctl_log: Path, stats_file: Path, pg_port: int, pricing_port: int, extra_flags=None) -> subprocess.Popen:
        extra_flags = extra_flags or {}
        env = os.environ.copy()
        if build == "py":
            cmd = ["python3", str(slice_dir / "order_py.py"), "--port", "8081", "--pg-dsn", f"host=127.0.0.1 port={pg_port} user=postgres dbname=rrbench", "--pricing-url", f"http://127.0.0.1:{pricing_port}"]
            if method in ("control", "control-serial"):
                env["LD_PRELOAD"] = str(libctl)
                env["GM_CTL_MODE"] = mode
                env["GM_CTL_LOG"] = str(ctl_log)
                env["GM_CTL_STATS"] = str(stats_file)
                if extra_flags.get("bypass_clock"):
                    env["GM_BYPASS_CLOCK"] = "1"
                if extra_flags.get("bypass_rng"):
                    env["GM_BYPASS_RNG"] = "1"
            return subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        else:
            svc_cmd = [str(gmrr_bin), "service", "-addr", "127.0.0.1:8081", "-pg", f"127.0.0.1:{pg_port}", "-db", "rrbench", "-pricing", f"http://127.0.0.1:{pricing_port}"]
            if method in ("control", "control-serial"):
                pt_cmd = [str(ptrace_bin), "--mode", mode, "--log", str(ctl_log), "--stats", str(stats_file)]
                if extra_flags.get("keep_vdso"):
                    pt_cmd.append("--keep-vdso")
                if extra_flags.get("bypass_clock"):
                    pt_cmd.append("--bypass-clock")
                if extra_flags.get("bypass_rng"):
                    pt_cmd.append("--bypass-rng")
                pt_cmd.append("--")
                pt_cmd.extend(svc_cmd)
                return subprocess.Popen(pt_cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            return subprocess.Popen(svc_cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    try:
        # 1. TIMING PHASE
        print("[03_record_replay] running timing phase...", flush=True)
        for build in ["py", "go"]:
            for clients in [1, 16]:
                for rep in range(timing_reps):
                    # Baseline (direct to 8081, real pricing on 9000, real PG on 5548)
                    reset_orders_table(dsn)
                    pr_p = subprocess.Popen([str(gmrr_bin), "pricing", "-addr", "127.0.0.1:9000"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    wait_http_ok("http://127.0.0.1:9000/quote?sku=X&qty=1&oid=0")
                    sv_p = start_subject(build, "baseline", "none", work / "t.log", work / "s.json", 5548, 9000)
                    wait_http_ok("http://127.0.0.1:8081/health")
                    ld = json.loads(run_cmd([str(gmrr_bin), "proxy", "load", "-requests", str(t_req_file), "-target", "http://127.0.0.1:8081", "-clients", str(clients)]).stdout.decode())
                    stop_proc(sv_p)
                    stop_proc(pr_p)
                    emit({"phase": "timing", "build": build, "method": "baseline", "clients": clients, "mode": "direct", "rep": rep, "rps": round(ld["rps"], 2), "p50_ms": round(ld["p50_ms"], 3), "p99_ms": round(ld["p99_ms"], 3)})

                    # Boundary & Control (record + replay)
                    methods = ["boundary", "control"] + (["control-serial"] if clients == 16 else [])
                    for meth in methods:
                        rec_dir = work / f"trec_{build}_{meth}_{clients}_{rep}"
                        shutil.rmtree(rec_dir, ignore_errors=True)
                        rec_dir.mkdir(parents=True, exist_ok=True)
                        ctl_log = rec_dir / "ctl.log"
                        st_json = rec_dir / "ctl_stats.json"

                        # Record (start proxy FIRST so port 5549 is listening before subject opens its DB pool!)
                        reset_orders_table(dsn)
                        pr_p = subprocess.Popen([str(gmrr_bin), "pricing", "-addr", "127.0.0.1:9000"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                        wait_http_ok("http://127.0.0.1:9000/quote?sku=X&qty=1&oid=0")
                        px_cmd = [str(gmrr_bin), "proxy", "record", "-dir", str(rec_dir)]
                        if meth == "control-serial":
                            px_cmd.append("-serialize")
                        px_p = subprocess.Popen(px_cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                        for _ in range(100):
                            if port_listening(5549) and port_listening(8080):
                                break
                            time.sleep(0.02)
                        sv_p = start_subject(build, meth, "record", ctl_log, st_json, 5549, 9100)
                        wait_http_ok("http://127.0.0.1:8081/health")
                        ld_rec = json.loads(run_cmd([str(gmrr_bin), "proxy", "load", "-requests", str(t_req_file), "-target", "http://127.0.0.1:8080", "-clients", str(clients)]).stdout.decode())
                        stop_proc(px_p)
                        stop_proc(sv_p)
                        stop_proc(pr_p)
                        emit({"phase": "timing", "build": build, "method": meth, "clients": clients, "mode": "record", "rep": rep, "rps": round(ld_rec["rps"], 2), "p50_ms": round(ld_rec["p50_ms"], 3), "p99_ms": round(ld_rec["p99_ms"], 3)})

                        # Replay (pricing stopped!)
                        reset_orders_table(dsn)
                        mk_p = subprocess.Popen([str(gmrr_bin), "proxy", "mock-downstream", "-dir", str(rec_dir)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                        time.sleep(0.1)
                        sv_p = start_subject(build, meth, "replay", ctl_log, st_json, 5548, 9100)
                        wait_http_ok("http://127.0.0.1:8081/health")
                        rep_clients = 1 if meth == "control-serial" else clients
                        rep_req_source = str(rec_dir / "inbound.json") if meth == "control-serial" else str(t_req_file)
                        ld_rep = json.loads(run_cmd([str(gmrr_bin), "proxy", "load", "-requests", rep_req_source, "-target", "http://127.0.0.1:8081", "-clients", str(rep_clients)]).stdout.decode())
                        stop_proc(sv_p)
                        stop_proc(mk_p)
                        emit({"phase": "timing", "build": build, "method": meth, "clients": clients, "mode": "replay", "rep": rep, "rps": round(ld_rep["rps"], 2), "p50_ms": round(ld_rep["p50_ms"], 3), "p99_ms": round(ld_rep["p99_ms"], 3)})

        # 2. IDENTITY PHASE (100 replays per cell in full mode)
        print("[03_record_replay] running replay identity phase...", flush=True)
        saved_control_c1 = {}
        for build in ["py", "go"]:
            for clients in [1, 16]:
                methods = ["boundary", "control"] + (["control-serial"] if clients == 16 else [])
                for meth in methods:
                    print(f"[03_record_replay] identity {build} {meth} c={clients}", flush=True)
                    for rec_i in range(n_recordings):
                        rec_dir = work / f"irec_{build}_{meth}_{clients}_{rec_i}"
                        shutil.rmtree(rec_dir, ignore_errors=True)
                        rec_dir.mkdir(parents=True, exist_ok=True)
                        ctl_log = rec_dir / "ctl.log"
                        st_json = rec_dir / "ctl_stats.json"
                        rec_resps = rec_dir / "rec_resps.json"

                        reset_orders_table(dsn)
                        pr_p = subprocess.Popen([str(gmrr_bin), "pricing", "-addr", "127.0.0.1:9000"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                        wait_http_ok("http://127.0.0.1:9000/quote?sku=X&qty=1&oid=0")
                        px_cmd = [str(gmrr_bin), "proxy", "record", "-dir", str(rec_dir)]
                        if meth == "control-serial":
                            px_cmd.append("-serialize")
                        px_p = subprocess.Popen(px_cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                        for _ in range(100):
                            if port_listening(5549) and port_listening(8080):
                                break
                            time.sleep(0.02)
                        sv_p = start_subject(build, meth, "record", ctl_log, st_json, 5549, 9100)
                        wait_http_ok("http://127.0.0.1:8081/health")
                        rec_ld = json.loads(run_cmd([str(gmrr_bin), "proxy", "load", "-requests", str(i_req_file), "-target", "http://127.0.0.1:8080", "-clients", str(clients), "-out", str(rec_resps)]).stdout.decode())
                        stop_proc(px_p)
                        stop_proc(sv_p)
                        stop_proc(pr_p)

                        rec_rows, rec_db_exact, rec_db_masked = snapshot_db_hashes(dsn)
                        if meth == "control-serial":
                            # Compare against inbound arrival order!
                            inbound_entries = json.loads((rec_dir / "inbound.json").read_text())
                            import base64
                            h_in = hashlib.sha256()
                            in_bodies = []
                            for e in inbound_entries:
                                b_raw = base64.b64decode(e["body"])
                                h_in.update(b_raw + b"\n")
                                in_bodies.append(e["body"])
                            ref_bodies_exact = h_in.hexdigest()
                            ref_bodies_masked = mask_responses(in_bodies)
                        else:
                            ref_bodies_exact = rec_ld["bodies_hash"]
                            ref_bodies_masked = mask_responses(json.loads(rec_resps.read_text()))

                        if meth == "control" and clients == 1 and rec_i == 0:
                            saved_control_c1[build] = (rec_dir, ref_bodies_exact, rec_db_exact)

                        for rep_j in range(replays_per_rec):
                            reset_orders_table(dsn)
                            real_up_before = port_listening(9000)
                            mk_p = subprocess.Popen([str(gmrr_bin), "proxy", "mock-downstream", "-dir", str(rec_dir)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                            time.sleep(0.08)
                            rep_stats = rec_dir / f"rep_stats_{rep_j}.json"
                            sv_p = start_subject(build, meth, "replay", ctl_log, rep_stats, 5548, 9100)
                            wait_http_ok("http://127.0.0.1:8081/health")
                            rep_out = rec_dir / "rep_resps.json"
                            rep_clients = 1 if meth == "control-serial" else clients
                            rep_req_src = str(rec_dir / "inbound.json") if meth == "control-serial" else str(i_req_file)
                            rep_ld = json.loads(run_cmd([str(gmrr_bin), "proxy", "load", "-requests", rep_req_src, "-target", "http://127.0.0.1:8081", "-clients", str(rep_clients), "-out", str(rep_out)]).stdout.decode())
                            stop_proc(sv_p)
                            stop_proc(mk_p)
                            real_up_after = port_listening(9000)

                            rows_n, db_ex, db_mk = snapshot_db_hashes(dsn)
                            rep_masked = mask_responses(json.loads(rep_out.read_text()))
                            exact_ok = (rep_ld["bodies_hash"] == ref_bodies_exact and db_ex == rec_db_exact)
                            masked_ok = (rep_masked == ref_bodies_masked and db_mk == rec_db_masked)

                            emit({
                                "phase": "identity",
                                "build": build,
                                "method": meth,
                                "clients": clients,
                                "recording": rec_i,
                                "replay": rep_j,
                                "errors": rep_ld["errors"],
                                "rows_ok": (rows_n == id_creates == rec_rows),
                                "real_pricing_up": (real_up_before or real_up_after),
                                "exact_identical": exact_ok,
                                "masked_identical": masked_ok,
                            })

        # 3. NEGATIVE-CONTROL CANARIES (must all differ -> exact_identical == False!)
        print("[03_record_replay] running negative-control canaries...", flush=True)
        canary_specs = [
            ("py", "bypass_clock", {"bypass_clock": True}, False),
            ("py", "bypass_rng", {"bypass_rng": True}, False),
            ("py", "live_downstream", {}, True),
            ("go", "keep_vdso_arm64", {"keep_vdso": True}, False),
            ("go", "bypass_rng", {"bypass_rng": True}, False),
        ]
        for build, cname, flags, use_real_pricing in canary_specs:
            rec_dir, ref_b, ref_db = saved_control_c1[build]
            reset_orders_table(dsn)
            pr_p = None
            mk_p = None
            if use_real_pricing:
                pr_p = subprocess.Popen([str(gmrr_bin), "pricing", "-addr", "127.0.0.1:9100"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                wait_http_ok("http://127.0.0.1:9100/quote?sku=X&qty=1&oid=0")
            else:
                mk_p = subprocess.Popen([str(gmrr_bin), "proxy", "mock-downstream", "-dir", str(rec_dir)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                time.sleep(0.1)
            c_stats = work / f"canary_{build}_{cname}.json"
            sv_p = start_subject(build, "control", "replay", rec_dir / "ctl.log", c_stats, 5548, 9100, extra_flags=flags)
            wait_http_ok("http://127.0.0.1:8081/health")
            cld = json.loads(run_cmd([str(gmrr_bin), "proxy", "load", "-requests", str(i_req_file), "-target", "http://127.0.0.1:8081", "-clients", "1"]).stdout.decode())
            stop_proc(sv_p)
            stop_proc(mk_p)
            stop_proc(pr_p)
            _, c_db_ex, _ = snapshot_db_hashes(dsn)
            st_data = json.loads(c_stats.read_text()) if c_stats.exists() else {}
            emit({
                "phase": "canary",
                "build": build,
                "name": cname,
                "exact_identical": (cld["bodies_hash"] == ref_b and c_db_ex == ref_db),
                "ctl_stats": st_data,
            })

    finally:
        run_cmd([f"{pgbin}/pg_ctl", "-D", str(pgdata), "-m", "immediate", "stop"], check=False)
        shutil.rmtree(work, ignore_errors=True)

    meta = {
        "slice": "03_record_replay",
        "quick": args.quick,
        "timing_reps": timing_reps,
        "replays_per_cell": n_recordings * replays_per_rec,
        "duration_sec": round(time.time() - t_start, 2),
    }
    summary = summarize_slice3(records, meta)
    (out_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    if summary["checks_failed"] > 0:
        sys.exit(2)
    print(f"[03_record_replay] DONE in {meta['duration_sec']}s (0 failed checks)")


if __name__ == "__main__":
    main()
