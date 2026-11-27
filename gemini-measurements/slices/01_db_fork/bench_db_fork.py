#!/usr/bin/env python3
"""
Slice 1 (Gemini Clean-Room): Database Fork Benchmark (PostgreSQL 18 on BOTH Btrfs & XFS reflink=1).

Questions answered:
  1. Time from fork initiation until a fresh connection answers a query (CLOCK_MONOTONIC).
  2. Disk space consumed immediately after fork AND after sustained pgbench writes (comparing Btrfs vs XFS CoW block reclamation & amplification).
  3. Write throughput (pgbench TPS) on a fresh fork vs an unforked source on each filesystem.
  4. Scaling across 1, 10, and 50 forks (fan-out from 1 source and chained forks-of-forks).
  5. Live-load behavior: what happens when the source is actively written to during fork (session blocking, point-in-time consistency, source TPS impact).
"""
import argparse
import glob
import hashlib
import json
import os
import shutil
import statistics
import subprocess
import sys
import threading
import time
from pathlib import Path

try:
    import psycopg
except ImportError:
    psycopg = None


def find_pg_bin() -> str:
    candidates = sorted(glob.glob("/usr/lib/postgresql/*/bin"), key=lambda p: int(p.split("/")[4]) if p.split("/")[4].isdigit() else 0, reverse=True)
    if not candidates:
        raise RuntimeError("PostgreSQL binaries not found under /usr/lib/postgresql/*/bin")
    return candidates[0]


def run_cmd(cmd, check=True, env=None, input_bytes=None):
    return subprocess.run(cmd, check=check, env=env, input=input_bytes, stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def sudo(*args, check=True):
    return run_cmd(["sudo", "-n", *args], check=check)


def fs_used_bytes(mount_point: str, fs_type: str) -> int:
    """Force filesystem sync and return allocated bytes on the loopback filesystem."""
    subprocess.run(["sync"], check=False)
    if fs_type == "btrfs":
        sudo("btrfs", "subvolume", "sync", mount_point, check=False)
        sudo("btrfs", "filesystem", "sync", mount_point, check=False)
        out = sudo("btrfs", "filesystem", "df", "-b", mount_point).stdout.decode()
        total_used = 0
        for line in out.splitlines():
            # e.g.: Data, single: total=..., used=123456
            if "used=" in line:
                part = line.split("used=")[1].split()[0].rstrip(",")
                total_used += int(part)
        return total_used
    else:
        st = os.statvfs(mount_point)
        return (st.f_blocks - st.f_bfree) * st.f_frsize


def dir_wal_bytes(pgdata_dirs) -> int:
    total = 0
    for d in pgdata_dirs:
        wal = Path(d) / "pg_wal"
        if wal.exists():
            out = sudo("du", "-sb", str(wal)).stdout.decode().split()[0]
            total += int(out)
    return total


class LoopMount:
    pass


def setup_loop_fs(img_path: str, mount_point: str, fs_type: str, size_gib: int):
    sudo("umount", "-f", mount_point, check=False)
    Path(img_path).unlink(missing_ok=True)
    Path(img_path).parent.mkdir(parents=True, exist_ok=True)
    sudo("mkdir", "-p", mount_point)
    run_cmd(["truncate", "-s", f"{size_gib}G", img_path])
    if fs_type == "btrfs":
        run_cmd(["mkfs.btrfs", "-f", "-m", "single", "-d", "single", img_path])
        sudo("mount", "-o", "loop,noatime,max_inline=0", img_path, mount_point)
    elif fs_type == "xfs":
        run_cmd(["mkfs.xfs", "-f", "-m", "reflink=1,crc=1", img_path])
        sudo("mount", "-o", "loop,noatime", img_path, mount_point)
    else:
        raise ValueError(fs_type)
    sudo("chown", f"{os.getuid()}:{os.getgid()}", mount_point)


def teardown_loop_fs(img_path: str, mount_point: str):
    sudo("umount", "-f", mount_point, check=False)
    Path(img_path).unlink(missing_ok=True)


class PGCluster:
    def __init__(self, pgbin: str, datadir: str, port: int, sockdir: str, logfile: str):
        self.pgbin = pgbin
        self.datadir = datadir
        self.port = port
        self.sockdir = sockdir
        self.logfile = logfile

    def initdb(self):
        Path(self.sockdir).mkdir(parents=True, exist_ok=True)
        Path(self.logfile).parent.mkdir(parents=True, exist_ok=True)
        run_cmd([f"{self.pgbin}/initdb", "-D", self.datadir, "-U", "postgres", "--auth=trust", "--no-sync", "--encoding=UTF8", "--locale=C"])
        conf = Path(self.datadir) / "postgresql.conf"
        with open(conf, "a") as f:
            f.write(
                f"\nlisten_addresses = '127.0.0.1'\n"
                f"port = {self.port}\n"
                f"unix_socket_directories = '{self.sockdir}'\n"
                f"shared_buffers = '256MB'\n"
                f"max_wal_size = '2GB'\n"
                f"checkpoint_timeout = '15min'\n"
                f"full_page_writes = on\n"
                f"max_connections = 200\n"
                f"logging_collector = off\n"
            )

    def set_port(self, port: int):
        self.port = port
        conf = Path(self.datadir) / "postgresql.conf"
        lines = [l for l in conf.read_text().splitlines() if not l.startswith("port =")]
        lines.append(f"port = {self.port}")
        conf.write_text("\n".join(lines) + "\n")
        pidf = Path(self.datadir) / "postmaster.pid"
        if pidf.exists():
            pidf.unlink()

    def start(self):
        Path(self.sockdir).mkdir(parents=True, exist_ok=True)
        Path(self.logfile).parent.mkdir(parents=True, exist_ok=True)
        run_cmd([f"{self.pgbin}/pg_ctl", "-D", self.datadir, "-l", self.logfile, "-w", "-t", "60", "start"])

    def stop(self, mode="fast"):
        if (Path(self.datadir) / "postmaster.pid").exists():
            run_cmd([f"{self.pgbin}/pg_ctl", "-D", self.datadir, "-m", mode, "-w", "-t", "60", "stop"], check=False)

    def dsn(self, dbname="postgres") -> str:
        return f"host=127.0.0.1 port={self.port} user=postgres dbname={dbname}"

    def checkpoint(self):
        with psycopg.connect(self.dsn("postgres"), autocommit=True) as conn:
            conn.execute("CHECKPOINT")


def populate_saas_schema(dsn: str, scale_rows: int):
    """Populate a realistic multi-table SaaS application schema alongside pgbench tables."""
    with psycopg.connect(dsn, autocommit=True) as conn:
        conn.execute("""
            CREATE EXTENSION IF NOT EXISTS pg_trgm;
            CREATE TABLE orgs (
                id BIGSERIAL PRIMARY KEY,
                slug TEXT NOT NULL UNIQUE,
                plan TEXT NOT NULL,
                settings JSONB NOT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT now()
            );
            CREATE TABLE users (
                id BIGSERIAL PRIMARY KEY,
                org_id BIGINT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
                email TEXT NOT NULL UNIQUE,
                role TEXT NOT NULL,
                profile JSONB NOT NULL,
                updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
            );
            CREATE TABLE projects (
                id BIGSERIAL PRIMARY KEY,
                org_id BIGINT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
                owner_id BIGINT NOT NULL REFERENCES users(id),
                name TEXT NOT NULL,
                status TEXT NOT NULL,
                meta JSONB NOT NULL,
                updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
            );
            CREATE TABLE audit_events (
                id BIGSERIAL PRIMARY KEY,
                org_id BIGINT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
                actor_id BIGINT REFERENCES users(id),
                action TEXT NOT NULL,
                payload JSONB NOT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT now()
            );
            CREATE OR REPLACE FUNCTION bump_updated_at() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN NEW.updated_at := now(); RETURN NEW; END $$;
            CREATE TRIGGER trg_projects_updated BEFORE UPDATE ON projects
                FOR EACH ROW EXECUTE FUNCTION bump_updated_at();
        """)
        n_orgs = max(50, scale_rows // 500)
        n_users = max(500, scale_rows // 25)
        n_projects = max(1000, scale_rows // 10)
        conn.execute(f"""
            INSERT INTO orgs (slug, plan, settings)
            SELECT 'org-' || g, CASE WHEN g % 3 = 0 THEN 'enterprise' ELSE 'pro' END,
                   jsonb_build_object('region', CASE WHEN g % 2 = 0 THEN 'eu' ELSE 'us' END, 'seats', (g % 50) + 5, 'blob', repeat(md5(g::text), 4))
            FROM generate_series(1, {n_orgs}) g;

            INSERT INTO users (org_id, email, role, profile)
            SELECT ((g - 1) % {n_orgs}) + 1, 'user' || g || '@example.internal',
                   CASE WHEN g % 10 = 0 THEN 'admin' ELSE 'member' END,
                   jsonb_build_object('tz', 'UTC', 'bio', repeat(md5((g*7)::text), 6))
            FROM generate_series(1, {n_users}) g;

            INSERT INTO projects (org_id, owner_id, name, status, meta)
            SELECT ((g - 1) % {n_orgs}) + 1, ((g - 1) % {n_users}) + 1,
                   'Project ' || g || ' ' || substr(md5(g::text), 1, 8),
                   CASE WHEN g % 4 = 0 THEN 'archived' ELSE 'active' END,
                   jsonb_build_object('tags', jsonb_build_array('infra', 'ci', 'tier-' || (g % 5)), 'notes', repeat(md5((g*13)::text), 8))
            FROM generate_series(1, {n_projects}) g;

            INSERT INTO audit_events (org_id, actor_id, action, payload)
            SELECT ((g - 1) % {n_orgs}) + 1, ((g - 1) % {n_users}) + 1,
                   'deploy.completed.' || (g % 12),
                   jsonb_build_object('commit', md5(g::text), 'duration_ms', (g * 17) % 4000, 'detail', repeat(md5((g*31)::text), 12))
            FROM generate_series(1, {scale_rows}) g;

            CREATE INDEX idx_users_org_role ON users(org_id, role);
            CREATE INDEX idx_projects_org_status ON projects(org_id, status);
            CREATE INDEX idx_projects_name_trgm ON projects USING gin (name gin_trgm_ops);
            CREATE INDEX idx_events_org_created ON audit_events(org_id, created_at DESC);
            CREATE INDEX idx_events_payload_gin ON audit_events USING gin (payload);
        """)
        conn.execute("VACUUM ANALYZE")


def wait_until_query_ok(port: int, dbname: str) -> int:
    dsn = f"host=127.0.0.1 port={port} user=postgres dbname={dbname} connect_timeout=2"
    while True:
        try:
            with psycopg.connect(dsn) as conn:
                row = conn.execute("SELECT aid, abalance FROM pgbench_accounts WHERE aid = 1").fetchone()
                if row is not None and row[0] == 1:
                    return time.monotonic_ns()
        except Exception:
            time.sleep(0.001)


def verify_fork_integrity_and_isolation(parent_dsn: str, fork_dsn: str) -> dict:
    with psycopg.connect(parent_dsn, autocommit=True) as pconn, psycopg.connect(fork_dsn, autocommit=True) as fconn:
        p_cnt = pconn.execute("SELECT count(*), sum(abalance) FROM pgbench_accounts").fetchone()
        f_cnt = fconn.execute("SELECT count(*), sum(abalance) FROM pgbench_accounts").fetchone()
        row_match = (p_cnt == f_cnt)
        # Mutate fork and ensure parent is untouched
        orig_bal = pconn.execute("SELECT abalance FROM pgbench_accounts WHERE aid = 1").fetchone()[0]
        fconn.execute("UPDATE pgbench_accounts SET abalance = abalance + 777777 WHERE aid = 1")
        parent_after = pconn.execute("SELECT abalance FROM pgbench_accounts WHERE aid = 1").fetchone()[0]
        fconn.execute("UPDATE pgbench_accounts SET abalance = abalance - 777777 WHERE aid = 1")
        isolated = (parent_after == orig_bal)
        return {"rows_equal": row_match, "isolated": isolated, "account_rows": p_cnt[0]}


def run_pgbench_tps(pgbin: str, port: int, dbname: str, seconds: int) -> float:
    res = run_cmd([f"{pgbin}/pgbench", "-n", "-h", "127.0.0.1", "-p", str(port), "-U", "postgres", "-c", "4", "-j", "4", f"-T{seconds}", dbname])
    out = res.stdout.decode()
    for line in out.splitlines():
        if "tps =" in line and ("without initial connection time" in line or "including connections" in line):
            return float(line.split("tps =")[1].split()[0])
    for line in out.splitlines():
        if line.strip().startswith("tps ="):
            return float(line.split("tps =")[1].split()[0])
    raise RuntimeError(f"Could not parse pgbench output:\n{out}")


def prepare_golden(pgbin: str, mount_point: str, fs_type: str, subject: str, quick: bool, logroot: Path) -> tuple[str, int]:
    golden_dir = f"{mount_point}/golden"
    if Path(golden_dir).exists():
        if fs_type == "btrfs":
            sudo("btrfs", "subvolume", "delete", golden_dir, check=False)
        shutil.rmtree(golden_dir, ignore_errors=True)
    if fs_type == "btrfs":
        run_cmd(["btrfs", "subvolume", "create", golden_dir])
    else:
        Path(golden_dir).mkdir(parents=True, exist_ok=True)

    cl = PGCluster(pgbin, golden_dir, 5540, "/tmp/gm-pg-sock", str(logroot / f"golden-{fs_type}-{subject}.log"))
    cl.initdb()
    cl.start()
    with psycopg.connect(cl.dsn("postgres"), autocommit=True) as conn:
        conn.execute("CREATE DATABASE bench")
    if subject == "pgbench_1gb":
        scale = 12 if quick else 68
        run_cmd([f"{pgbin}/pgbench", "-i", "-s", str(scale), "-q", "-h", "127.0.0.1", "-p", "5540", "-U", "postgres", "bench"])
    elif subject == "saas_schema":
        scale_rows = 40_000 if quick else 250_000
        pgb_scale = 5 if quick else 15
        run_cmd([f"{pgbin}/pgbench", "-i", "-s", str(pgb_scale), "-q", "-h", "127.0.0.1", "-p", "5540", "-U", "postgres", "bench"])
        populate_saas_schema(cl.dsn("bench"), scale_rows)
    else:
        raise ValueError(subject)

    with psycopg.connect(cl.dsn("bench"), autocommit=True) as conn:
        conn.execute("VACUUM ANALYZE")
        conn.execute("ALTER SYSTEM SET min_wal_size = '32MB'")
        conn.execute("ALTER SYSTEM SET max_wal_size = '64MB'")
        conn.execute("SELECT pg_reload_conf()")
        db_bytes = conn.execute("SELECT pg_database_size('bench')").fetchone()[0]
    cl.checkpoint()
    cl.checkpoint()
    cl.stop()
    (Path(golden_dir) / "postgresql.auto.conf").unlink(missing_ok=True)
    return golden_dir, db_bytes


def make_isolated_source(pgbin: str, mount_point: str, fs_type: str, golden_dir: str, work_name: str, logroot: Path) -> PGCluster:
    """Create a fresh unshared copy (reflink=never) of golden so every trial starts from identical physical layout."""
    src_dir = f"{mount_point}/{work_name}"
    if Path(src_dir).exists():
        if fs_type == "btrfs":
            sudo("btrfs", "subvolume", "delete", src_dir, check=False)
        shutil.rmtree(src_dir, ignore_errors=True)
    if fs_type == "btrfs":
        run_cmd(["btrfs", "subvolume", "create", src_dir])
        run_cmd(["bash", "-c", f"cp -a --reflink=never {golden_dir}/. {src_dir}/"])
    else:
        Path(src_dir).mkdir(parents=True, exist_ok=True)
        run_cmd(["bash", "-c", f"cp -a --reflink=never {golden_dir}/. {src_dir}/"])

    cl = PGCluster(pgbin, src_dir, 5541, "/tmp/gm-pg-sock", str(logroot / f"{work_name}.log"))
    cl.set_port(5541)
    sudo("sh", "-c", "sync && echo 3 > /proc/sys/vm/drop_caches")
    cl.start()
    # Warm catalog & scan once then checkpoint, matching realistic running source
    with psycopg.connect(cl.dsn("bench"), autocommit=True) as conn:
        conn.execute("SELECT count(*) FROM pgbench_accounts").fetchone()
    cl.checkpoint()
    return cl


def destroy_cluster_dir(cl: PGCluster, fs_type: str):
    cl.stop()
    if Path(cl.datadir).exists():
        if fs_type == "btrfs":
            sudo("btrfs", "subvolume", "delete", cl.datadir, check=False)
        shutil.rmtree(cl.datadir, ignore_errors=True)


def run_idle_and_write_trial(pgbin: str, mount_point: str, fs_type: str, golden_dir: str, method: str, rep: int, write_sec: int, logroot: Path) -> dict:
    src = make_isolated_source(pgbin, mount_point, fs_type, golden_dir, f"src_{method}_{rep}", logroot)
    fork_cl = None
    fork_dir = f"{mount_point}/fork_{method}_{rep}"
    try:
        src.checkpoint()
        used_before = fs_used_bytes(mount_point, fs_type)

        if method == "unforked_source":
            tps = run_pgbench_tps(pgbin, src.port, "bench", write_sec)
            src.checkpoint()
            used_after_write = fs_used_bytes(mount_point, fs_type)
            return {
                "kind": "idle_write",
                "fs": fs_type,
                "method": method,
                "rep": rep,
                "fork_ms": 0.0,
                "disk_at_fork_bytes": 0,
                "disk_after_write_bytes": used_after_write - used_before,
                "write_tps": tps,
                "rows_equal": True,
                "isolated": True,
            }

        admin_conn = psycopg.connect(src.dsn("postgres"), autocommit=True)
        fork_port = src.port
        fork_db = "bench_fork"

        t0 = time.monotonic_ns()
        if method == "dump_restore":
            admin_conn.execute(f"CREATE DATABASE {fork_db}")
            p1 = subprocess.Popen([f"{pgbin}/pg_dump", "-Fc", "-h", "127.0.0.1", "-p", str(src.port), "-U", "postgres", "bench"], stdout=subprocess.PIPE)
            p2 = subprocess.Popen([f"{pgbin}/pg_restore", "--no-owner", "--no-privileges", "-h", "127.0.0.1", "-p", str(src.port), "-U", "postgres", "-d", fork_db], stdin=p1.stdout, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            p1.stdout.close()
            _, err = p2.communicate()
            if p1.wait() != 0 or p2.returncode != 0:
                raise RuntimeError(f"dump_restore failed: {err.decode()[:300]}")
            t1 = wait_until_query_ok(fork_port, fork_db)
        elif method == "wal_log":
            admin_conn.execute(f"CREATE DATABASE {fork_db} TEMPLATE bench STRATEGY WAL_LOG")
            t1 = wait_until_query_ok(fork_port, fork_db)
        elif method == "file_copy":
            admin_conn.execute("SET file_copy_method = 'copy'")
            admin_conn.execute(f"CREATE DATABASE {fork_db} TEMPLATE bench STRATEGY FILE_COPY")
            t1 = wait_until_query_ok(fork_port, fork_db)
        elif method == "file_clone":
            admin_conn.execute("SET file_copy_method = 'clone'")
            admin_conn.execute(f"CREATE DATABASE {fork_db} TEMPLATE bench STRATEGY FILE_COPY")
            t1 = wait_until_query_ok(fork_port, fork_db)
        elif method == "fs_snapshot":
            fork_port = 5542
            fork_db = "bench"
            if fs_type == "btrfs":
                run_cmd(["btrfs", "subvolume", "snapshot", src.datadir, fork_dir])
            else:
                admin_conn.execute("SELECT pg_backup_start('gm_snap', true)")
                run_cmd(["cp", "-a", "--reflink=always", src.datadir, fork_dir])
                admin_conn.execute("SELECT pg_backup_stop(false)")
                (Path(fork_dir) / "backup_label").unlink(missing_ok=True)
            fork_cl = PGCluster(pgbin, fork_dir, fork_port, "/tmp/gm-pg-sock", str(logroot / f"fork_{method}_{rep}.log"))
            fork_cl.set_port(fork_port)
            subprocess.Popen([f"{pgbin}/pg_ctl", "-D", fork_dir, "-l", fork_cl.logfile, "start"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            t1 = wait_until_query_ok(fork_port, fork_db)
        else:
            raise ValueError(method)

        admin_conn.close()
        fork_ms = (t1 - t0) / 1e6

        src.checkpoint()
        if fork_cl:
            fork_cl.checkpoint()
        used_at_fork = fs_used_bytes(mount_point, fs_type)

        integ = verify_fork_integrity_and_isolation(src.dsn("bench"), f"host=127.0.0.1 port={fork_port} user=postgres dbname={fork_db}")
        tps = run_pgbench_tps(pgbin, fork_port, fork_db, write_sec)

        src.checkpoint()
        if fork_cl:
            fork_cl.checkpoint()
        used_after_write = fs_used_bytes(mount_point, fs_type)

        return {
            "kind": "idle_write",
            "fs": fs_type,
            "method": method,
            "rep": rep,
            "fork_ms": round(fork_ms, 3),
            "disk_at_fork_bytes": used_at_fork - used_before,
            "disk_after_write_bytes": used_after_write - used_before,
            "write_tps": round(tps, 2),
            "rows_equal": integ["rows_equal"],
            "isolated": integ["isolated"],
        }
    finally:
        if fork_cl:
            destroy_cluster_dir(fork_cl, fs_type)
        destroy_cluster_dir(src, fs_type)


def run_scaling_series(pgbin: str, mount_point: str, fs_type: str, golden_dir: str, method: str, mode: str, target_n: int, logroot: Path) -> dict:
    """Measure 1..target_n forks in fan-out (from 1 source) or chain (fork of fork) for CoW methods."""
    src = make_isolated_source(pgbin, mount_point, fs_type, golden_dir, f"series_{fs_type}_{method}_{mode}", logroot)
    fork_clusters = []
    try:
        src.checkpoint()
        used_0 = fs_used_bytes(mount_point, fs_type)
        timings = {}
        disk_deltas = {}
        admin = psycopg.connect(src.dsn("postgres"), autocommit=True)
        if method == "file_clone":
            admin.execute("SET file_copy_method = 'clone'")

        prev_db = "bench"
        prev_dir = src.datadir
        for k in range(1, target_n + 1):
            t0 = time.monotonic_ns()
            if method == "file_clone":
                parent = "bench" if mode == "fan" else prev_db
                fdb = f"fork_{k}"
                admin.execute(f"CREATE DATABASE {fdb} TEMPLATE {parent} STRATEGY FILE_COPY")
                t1 = wait_until_query_ok(src.port, fdb)
                prev_db = fdb
            elif method == "fs_snapshot":
                parent_d = src.datadir if mode == "fan" else prev_dir
                fdir = f"{mount_point}/sfork_{k}"
                fport = 5600 + k
                if fs_type == "btrfs":
                    run_cmd(["btrfs", "subvolume", "snapshot", parent_d, fdir])
                else:
                    run_cmd(["cp", "-a", "--reflink=always", parent_d, fdir])
                fcl = PGCluster(pgbin, fdir, fport, "/tmp/gm-pg-sock", str(logroot / f"sfork_{fs_type}_{mode}_{k}.log"))
                fcl.set_port(fport)
                subprocess.Popen([f"{pgbin}/pg_ctl", "-D", fdir, "-l", fcl.logfile, "start"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                t1 = wait_until_query_ok(fport, "bench")
                # Stop server after verification unless milestone so 6 GiB VM doesn't hit shared_buffers OOM at 50 servers
                fcl.checkpoint()
                fcl.stop()
                fork_clusters.append(fcl)
                prev_dir = fdir
            else:
                raise ValueError(method)

            ms_val = round((t1 - t0) / 1e6, 3)
            if k in (1, 10, 25, 50) or k == target_n:
                timings[str(k)] = ms_val
                src.checkpoint()
                used_k = fs_used_bytes(mount_point, fs_type)
                disk_deltas[str(k)] = used_k - used_0

        admin.close()
        return {
            "kind": "series",
            "fs": fs_type,
            "method": method,
            "mode": mode,
            "target_n": target_n,
            "fork_ms_at_k": timings,
            "disk_bytes_at_k": disk_deltas,
        }
    finally:
        for c in reversed(fork_clusters):
            destroy_cluster_dir(c, fs_type)
        destroy_cluster_dir(src, fs_type)


def run_loaded_source_trial(pgbin: str, mount_point: str, fs_type: str, golden_dir: str, method: str, logroot: Path) -> dict:
    """Test forking while 4 concurrent pgbench clients actively mutate the source DB."""
    src = make_isolated_source(pgbin, mount_point, fs_type, golden_dir, f"loaded_{fs_type}_{method}", logroot)
    fork_cl = None
    fork_dir = f"{mount_point}/lfork_{method}"
    try:
        bg = subprocess.Popen(
            [f"{pgbin}/pgbench", "-n", "-h", "127.0.0.1", "-p", str(src.port), "-U", "postgres", "-c", "4", "-j", "4", "-T", "12", "bench"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        time.sleep(2.5)  # ensure active write sessions are mid-flight
        t0 = time.monotonic_ns()
        allowed = True
        refusal_reason = None
        consistent = None
        fork_ms = None
        try:
            with psycopg.connect(src.dsn("postgres"), autocommit=True) as admin:
                if method == "file_clone":
                    admin.execute("SET lock_timeout = '3s'")
                    admin.execute("SET file_copy_method = 'clone'")
                    admin.execute("CREATE DATABASE bench_live TEMPLATE bench STRATEGY FILE_COPY")
                    t1 = wait_until_query_ok(src.port, "bench_live")
                    fork_ms = round((t1 - t0) / 1e6, 3)
                    with psycopg.connect(src.dsn("bench_live")) as fc:
                        sums = fc.execute("""
                            SELECT (SELECT sum(abalance) FROM pgbench_accounts),
                                   (SELECT sum(bbalance) FROM pgbench_branches),
                                   (SELECT sum(tbalance) FROM pgbench_tellers)
                        """).fetchone()
                        consistent = (sums[0] == sums[1] == sums[2])
                elif method == "dump_restore":
                    admin.execute("CREATE DATABASE bench_live")
                    p1 = subprocess.Popen([f"{pgbin}/pg_dump", "-Fc", "-h", "127.0.0.1", "-p", str(src.port), "-U", "postgres", "bench"], stdout=subprocess.PIPE)
                    p2 = subprocess.Popen([f"{pgbin}/pg_restore", "--no-owner", "--no-privileges", "-h", "127.0.0.1", "-p", str(src.port), "-U", "postgres", "-d", "bench_live"], stdin=p1.stdout, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                    p1.stdout.close()
                    p2.communicate()
                    if p1.wait() != 0 or p2.returncode != 0:
                        raise RuntimeError("dump_restore under load failed")
                    t1 = wait_until_query_ok(src.port, "bench_live")
                    fork_ms = round((t1 - t0) / 1e6, 3)
                    with psycopg.connect(src.dsn("bench_live")) as fc:
                        sums = fc.execute("""
                            SELECT (SELECT sum(abalance) FROM pgbench_accounts),
                                   (SELECT sum(bbalance) FROM pgbench_branches),
                                   (SELECT sum(tbalance) FROM pgbench_tellers)
                        """).fetchone()
                        consistent = (sums[0] == sums[1] == sums[2])
                elif method == "fs_snapshot":
                    if fs_type == "btrfs":
                        run_cmd(["btrfs", "subvolume", "snapshot", src.datadir, fork_dir])
                    else:
                        # Crash-consistent CoW reflink under active writes (recovery replays WAL on startup)
                        run_cmd(["cp", "-a", "--reflink=always", src.datadir, fork_dir])
                    fork_cl = PGCluster(pgbin, fork_dir, 5545, "/tmp/gm-pg-sock", str(logroot / f"lfork_{fs_type}.log"))
                    fork_cl.set_port(5545)
                    subprocess.Popen([f"{pgbin}/pg_ctl", "-D", fork_dir, "-l", fork_cl.logfile, "start"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    t1 = wait_until_query_ok(5545, "bench")
                    fork_ms = round((t1 - t0) / 1e6, 3)
                    with psycopg.connect(fork_cl.dsn("bench")) as fc:
                        sums = fc.execute("""
                            SELECT (SELECT sum(abalance) FROM pgbench_accounts),
                                   (SELECT sum(bbalance) FROM pgbench_branches),
                                   (SELECT sum(tbalance) FROM pgbench_tellers)
                        """).fetchone()
                        consistent = (sums[0] == sums[1] == sums[2])
        except Exception as e:
            allowed = False
            refusal_reason = str(e).splitlines()[0][:180]

        out, _ = bg.communicate(timeout=30)
        src_tps = 0.0
        for line in out.decode().splitlines():
            if "tps =" in line:
                src_tps = float(line.split("tps =")[1].split()[0])
                break

        return {
            "kind": "loaded_source",
            "fs": fs_type,
            "method": method,
            "allowed": allowed,
            "fork_ms": fork_ms,
            "point_in_time_consistent": consistent,
            "source_tps_during_window": round(src_tps, 2),
            "refusal_reason": refusal_reason,
        }
    finally:
        if fork_cl:
            destroy_cluster_dir(fork_cl, fs_type)
        destroy_cluster_dir(src, fs_type)


def summarize_records(records: list[dict], meta: dict) -> dict:
    idle = [r for r in records if r["kind"] == "idle_write"]
    grouped = {}
    for r in idle:
        key = f"{r['subject']}|{r['fs']}|{r['method']}"
        grouped.setdefault(key, []).append(r)

    summary_rows = []
    checks_failed = 0
    for key, rows in sorted(grouped.items()):
        subj, fs_t, meth = key.split("|")
        f_ms = [x["fork_ms"] for x in rows]
        d_fork = [x["disk_at_fork_bytes"] for x in rows]
        d_write = [x["disk_after_write_bytes"] for x in rows]
        tps = [x["write_tps"] for x in rows]
        ok_integ = all(x["rows_equal"] and x["isolated"] for x in rows)
        if not ok_integ or statistics.median(d_fork) < -1048576:
            checks_failed += 1
        summary_rows.append({
            "subject": subj,
            "fs": fs_t,
            "method": meth,
            "n": len(rows),
            "fork_ms_median": round(statistics.median(f_ms), 2),
            "fork_ms_min": round(min(f_ms), 2),
            "fork_ms_max": round(max(f_ms), 2),
            "disk_at_fork_mib_median": round(statistics.median(d_fork) / (1024 * 1024), 3),
            "disk_after_write_mib_median": round(statistics.median(d_write) / (1024 * 1024), 2),
            "write_tps_median": round(statistics.median(tps), 1),
            "write_tps_min": round(min(tps), 1),
            "write_tps_max": round(max(tps), 1),
            "integrity_and_isolation_ok": ok_integ,
        })

    loaded = [r for r in records if r["kind"] == "loaded_source"]
    for r in loaded:
        if r["allowed"] and r["point_in_time_consistent"] is False and r["method"] != "fs_snapshot_xfs_raw":
            checks_failed += 1

    return {
        "meta": meta,
        "checks_failed": checks_failed,
        "idle_and_write": summary_rows,
        "series": [r for r in records if r["kind"] == "series"],
        "loaded_source": loaded,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--selftest", action="store_true", help="Run offline summarization & gate self-tests without root/VM")
    args = ap.parse_args()

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    if args.selftest:
        fake = [
            {"kind": "idle_write", "subject": "pgbench_1gb", "fs": "btrfs", "method": "file_clone", "rep": i,
             "fork_ms": 40.0 + i, "disk_at_fork_bytes": 262144, "disk_after_write_bytes": 52428800,
             "write_tps": 3200.0 + i * 10, "rows_equal": True, "isolated": True}
            for i in range(5)
        ]
        s = summarize_records(fake, {"mode": "selftest"})
        assert s["checks_failed"] == 0 and s["idle_and_write"][0]["fork_ms_median"] == 42.0
        fake[0]["isolated"] = False
        s_bad = summarize_records(fake, {"mode": "selftest"})
        assert s_bad["checks_failed"] == 1
        print("[01_db_fork] offline selftest PASSED")
        return

    pgbin = find_pg_bin()
    reps = 2 if args.quick else 5
    write_sec = 6 if args.quick else 12
    series_n = 10 if args.quick else 50
    loop_gib = 10 if args.quick else 18

    records = []
    logroot = out_dir / "logs"
    logroot.mkdir(parents=True, exist_ok=True)
    jsonl_path = out_dir / "samples.jsonl"
    jsonl_path.unlink(missing_ok=True)

    def emit(rec: dict):
        records.append(rec)
        with open(jsonl_path, "a") as f:
            f.write(json.dumps(rec) + "\n")

    t_start = time.time()
    pg_ver = run_cmd([f"{pgbin}/postgres", "--version"]).stdout.decode().strip()

    # Test BOTH Btrfs and XFS(reflink=1) on pgbench_1gb, plus realistic SaaS schema on Btrfs & XFS CoW methods
    configs = [
        ("btrfs", ["pgbench_1gb", "saas_schema"]),
        ("xfs", ["pgbench_1gb", "saas_schema"]),
    ]

    for fs_type, subjects in configs:
        img = f"/var/tmp/gm-loop-{fs_type}.img"
        mnt = f"/mnt/gm-{fs_type}"
        print(f"[01_db_fork] formatting {fs_type} ({loop_gib} GiB) at {mnt}...", flush=True)
        setup_loop_fs(img, mnt, fs_type, loop_gib)
        try:
            for subject in subjects:
                print(f"[01_db_fork] preparing golden {subject} on {fs_type}...", flush=True)
                golden_dir, db_bytes = prepare_golden(pgbin, mnt, fs_type, subject, args.quick, logroot)
                emit({"kind": "subject_info", "fs": fs_type, "subject": subject, "db_bytes": db_bytes})

                if subject == "pgbench_1gb":
                    methods = ["unforked_source", "dump_restore", "wal_log", "file_copy", "file_clone", "fs_snapshot"]
                else:
                    # On SaaS schema focus on baseline dump_restore vs CoW methods
                    methods = ["unforked_source", "dump_restore", "file_clone", "fs_snapshot"]

                for rep in range(reps):
                    # Rotate method order across reps to avoid positional drift
                    rot = methods[rep % len(methods):] + methods[:rep % len(methods)]
                    for m in rot:
                        print(f"[01_db_fork] {fs_type} {subject} rep={rep+1}/{reps} method={m}", flush=True)
                        r = run_idle_and_write_trial(pgbin, mnt, fs_type, golden_dir, m, rep, write_sec, logroot)
                        r["subject"] = subject
                        emit(r)

                if subject == "pgbench_1gb":
                    for sm in ["file_clone", "fs_snapshot"]:
                        for mode in ["fan", "chain"]:
                            cap_n = series_n if mode == "fan" else min(25, series_n)
                            print(f"[01_db_fork] series {fs_type} {sm} {mode} N={cap_n}", flush=True)
                            sr = run_scaling_series(pgbin, mnt, fs_type, golden_dir, sm, mode, cap_n, logroot)
                            sr["subject"] = subject
                            emit(sr)

                    for lm in ["file_clone", "dump_restore", "fs_snapshot"]:
                        print(f"[01_db_fork] loaded_source {fs_type} {lm}", flush=True)
                        lr = run_loaded_source_trial(pgbin, mnt, fs_type, golden_dir, lm, logroot)
                        lr["subject"] = subject
                        emit(lr)
        finally:
            teardown_loop_fs(img, mnt)

    meta = {
        "slice": "01_db_fork",
        "pg_version": pg_ver,
        "quick": args.quick,
        "reps": reps,
        "write_sec": write_sec,
        "duration_sec": round(time.time() - t_start, 2),
    }
    summary = summarize_records(records, meta)
    (out_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    if summary["checks_failed"] > 0:
        sys.exit(2)
    print(f"[01_db_fork] DONE in {meta['duration_sec']}s (0 failed checks)")


if __name__ == "__main__":
    main()
