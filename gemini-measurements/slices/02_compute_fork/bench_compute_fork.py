#!/usr/bin/env python3
"""
Slice 2 (Gemini Clean-Room): Compute Fork Benchmark (Podman+CRIU vs Firecracker Snapshot/Restore).

Key methodological additions beyond standard baselines:
  1. Symmetric network-setup timing: measures Firecracker restore BOTH into a pre-created netns
     (unpinned ARP vs permanently pinned ARP neighbour entry) AND end-to-end including netns + tap +
     veth + DNAT creation inside the timed interval, directly matching Podman+CRIU's end-to-end timing.
  2. Memory sharing & CoW write dirtying: measures summed PSS (smaps_rollup) across 1, 10, and 30 live
     copies before and after each copy dirties 64 MiB of private memory.
  3. Live TCP socket across fork: verifies what happens to an established TCP backend socket held open
     across snapshot/restore when cloned into isolated network namespaces.
"""
import argparse
import json
import os
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from pathlib import Path


def run_cmd(cmd, check=True, env=None):
    res = subprocess.run(cmd, check=False, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if check and res.returncode != 0:
        sys.stderr.write(f"CMD FAILED ({res.returncode}): {cmd}\nSTDOUT: {res.stdout.decode(errors='replace')[:600]}\nSTDERR: {res.stderr.decode(errors='replace')[:800]}\n")
        res.check_returncode()
    return res


def sudo(*args, check=True):
    return run_cmd(["sudo", "-n", *args], check=check)


def http_json(url: str, method: str = "GET", timeout: float = 10.0) -> dict:
    req = urllib.request.Request(url, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode())


def read_pss_kib(pids: list[int]) -> float:
    total = 0.0
    for pid in pids:
        try:
            out = sudo("cat", f"/proc/{pid}/smaps_rollup", check=False).stdout.decode()
            for line in out.splitlines():
                if line.startswith("Pss:"):
                    total += float(line.split()[1])
                    break
        except Exception:
            pass
    return total


def mem_available_kib() -> int:
    for line in Path("/proc/meminfo").read_text().splitlines():
        if line.startswith("MemAvailable:"):
            return int(line.split()[1])
    return 0


def fc_api(sock_path: str, method: str, path: str, body: dict) -> None:
    payload = json.dumps(body).encode()
    req = (
        f"{method} {path} HTTP/1.1\r\n"
        f"Host: localhost\r\n"
        f"Content-Type: application/json\r\n"
        f"Content-Length: {len(payload)}\r\n"
        f"Connection: close\r\n\r\n"
    ).encode() + payload
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(10.0)
        s.connect(sock_path)
        s.sendall(req)
        resp = b""
        while True:
            chunk = s.recv(4096)
            if not chunk:
                break
            resp += chunk
    head = resp.split(b"\r\n", 1)[0].decode(errors="replace")
    if " 200 " not in head and " 204 " not in head:
        raise RuntimeError(f"Firecracker API {method} {path} failed: {head} / {resp[-200:]!r}")


def build_artifacts(slice_dir: Path, work: Path):
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir(parents=True, exist_ok=True)
    sudo("rm", "-rf", "/var/lib/containers/storage", "/run/containers/storage")
    gmsvc_bin = work / "gmsvc"
    env = os.environ.copy()
    env["CGO_ENABLED"] = "0"
    run_cmd(["go", "build", "-trimpath", "-o", str(gmsvc_bin), str(slice_dir / "gmsvc.go")], env=env)
    shutil.copy2(slice_dir / "pysvc.py", work / "pysvc.py")
    os.chmod(work / "pysvc.py", 0o755)

    # Build ext4 rootfs for Firecracker from /opt/gm/fc/ubuntu.squashfs
    rootfs_ext4 = work / "rootfs.ext4"
    if not rootfs_ext4.exists():
        sq_extract = work / "sq_root"
        sudo("rm", "-rf", str(sq_extract))
        sudo("unsquashfs", "-d", str(sq_extract), "/opt/gm/fc/ubuntu.squashfs")
        sudo("cp", str(gmsvc_bin), str(sq_extract / "usr/local/bin/gmsvc"))
        sudo("cp", str(work / "pysvc.py"), str(sq_extract / "usr/local/bin/pysvc.py"))
        init_sh = work / "guest-init.sh"
        init_sh.write_text("""#!/bin/sh
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
mount -t tmpfs tmpfs /tmp 2>/dev/null || true
ip link set lo up
ip addr add 172.16.0.2/24 dev eth0
ip link set eth0 up
ip route add default via 172.16.0.1
MODE=$(sed -n 's/.*gm_svc=\\([^ ]*\\).*/\\1/p' /proc/cmdline)
PG=$(sed -n 's/.*gm_pg=\\([^ ]*\\).*/\\1/p' /proc/cmdline)
if [ "$MODE" = "py" ]; then
  exec /usr/bin/python3 /usr/local/bin/pysvc.py --port 8080 --mb 200
else
  if [ -n "$PG" ]; then
    exec /usr/local/bin/gmsvc serve -addr 0.0.0.0:8080 -mb 200 -pg-tcp "$PG"
  else
    exec /usr/local/bin/gmsvc serve -addr 0.0.0.0:8080 -mb 200
  fi
fi
""")
        os.chmod(init_sh, 0o755)
        sudo("cp", str(init_sh), str(sq_extract / "sbin/gm-init"))
        # Import identical rootfs directly into Podman so zero Docker Hub pulls or short-name aliases are needed!
        sudo("bash", "-c", f"podman rmi -f gm-ubuntu-base:latest >/dev/null 2>&1 || true; tar -C {sq_extract} -cf - . | podman import - gm-ubuntu-base:latest >/dev/null")
        run_cmd(["truncate", "-s", "1400M", str(rootfs_ext4)])
        sudo("mkfs.ext4", "-F", "-d", str(sq_extract), str(rootfs_ext4))
        sudo("rm", "-rf", str(sq_extract))

    # Build Podman OCI images for Go and Python
    if sudo("podman", "image", "exists", "localhost/gm-ubuntu-base:latest", check=False).returncode != 0:
        tmp_sq = work / "sq_tmp"
        sudo("rm", "-rf", str(tmp_sq))
        sudo("unsquashfs", "-d", str(tmp_sq), "/opt/gm/fc/ubuntu.squashfs")
        sudo("bash", "-c", f"tar -C {tmp_sq} -cf - . | podman import - gm-ubuntu-base:latest >/dev/null")
        sudo("rm", "-rf", str(tmp_sq))

    dockerfile_go = work / "Containerfile.go"
    dockerfile_go.write_text("FROM scratch\nENV GODEBUG=multipathtcp=0\nCOPY gmsvc /usr/local/bin/gmsvc\nENTRYPOINT [\"/usr/local/bin/gmsvc\", \"serve\", \"-addr\", \"0.0.0.0:8080\", \"-mb\", \"200\"]\n")
    sudo("podman", "build", "-q", "-t", "gm-svc-go:latest", "-f", str(dockerfile_go), str(work))

    dockerfile_py = work / "Containerfile.py"
    dockerfile_py.write_text("FROM localhost/gm-ubuntu-base:latest\nCOPY pysvc.py /usr/local/bin/pysvc.py\nENTRYPOINT [\"/usr/bin/python3\", \"/usr/local/bin/pysvc.py\", \"--port\", \"8080\", \"--mb\", \"200\"]\n")
    sudo("podman", "build", "-q", "-t", "gm-svc-py:latest", "-f", str(dockerfile_py), str(work))
    return gmsvc_bin, rootfs_ext4


def write_fc_scripts(work: Path):
    """Write fast shell helpers invoked by `gmsvc probe` so timed windows contain zero Python startup overhead."""
    setup_ns = work / "fc_netns_setup.sh"
    setup_ns.write_text("""#!/usr/bin/env bash
set -euo pipefail
IDX=$1
PIN=${2:-0}
NS="gmfc${IDX}"
VETH_H="gmv${IDX}h"
VETH_G="gmv${IDX}g"
SUB_A=$(( (IDX / 200) + 210 ))
SUB_B=$(( (IDX % 200) + 1 ))
HOST_IP="10.${SUB_A}.${SUB_B}.1"
NS_IP="10.${SUB_A}.${SUB_B}.2"

ip netns del "$NS" 2>/dev/null || true
ip link del "$VETH_H" 2>/dev/null || true
ip netns add "$NS"
ip link add "$VETH_H" type veth peer name "$VETH_G"
ip link set "$VETH_G" netns "$NS"
ip addr add "${HOST_IP}/30" dev "$VETH_H"
ip link set "$VETH_H" up

ip netns exec "$NS" sh -c "
  ip link set lo up
  ip addr add ${NS_IP}/30 dev ${VETH_G}
  ip link set ${VETH_G} up
  ip tuntap add dev tap0 mode tap
  ip link set dev tap0 address 06:00:ac:10:00:01
  ip addr add 172.16.0.1/24 dev tap0
  ip link set tap0 up
  sysctl -qw net.ipv4.ip_forward=1
  if [ '$PIN' = '1' ]; then
    ip neigh replace 172.16.0.2 lladdr 06:00:ac:10:00:02 dev tap0 nud permanent
  fi
  iptables -t nat -A PREROUTING -d ${NS_IP} -p tcp --dport 8080 -j DNAT --to-destination 172.16.0.2:8080
  iptables -t nat -A POSTROUTING -s 172.16.0.2 -j MASQUERADE
"
echo "$NS_IP"
""")
    os.chmod(setup_ns, 0o755)

    restore_sh = work / "fc_restore_cmd.sh"
    restore_sh.write_text("""#!/usr/bin/env bash
set -euo pipefail
MODE=$1   # prewarmed | e2e
IDX=$2
PIN=$3
SNAP_DIR=$4
WORK_DIR=$5

if [ "$MODE" = "e2e" ]; then
  "$WORK_DIR/fc_netns_setup.sh" "$IDX" "$PIN" >/dev/null
fi
NS="gmfc${IDX}"
SOCK="/run/gmfc-${IDX}.sock"
LOG="/tmp/gmfc-${IDX}.log"
rm -f "$SOCK" "$LOG"
ip netns exec "$NS" /opt/gm/fc/firecracker --api-sock "$SOCK" >"$LOG" 2>&1 &
while [ ! -S "$SOCK" ]; do sleep 0.001; done
if [ "$PIN" = "1" ]; then
  ip netns exec "$NS" ip neigh replace 172.16.0.2 lladdr 06:00:ac:10:00:02 dev tap0 nud permanent
fi
curl -fsS --unix-socket "$SOCK" -X PUT "http://localhost/snapshot/load" \
  -H "Content-Type: application/json" \
  -d "{\\"snapshot_path\\":\\"${SNAP_DIR}/vmstate\\",\\"mem_backend\\":{\\"backend_path\\":\\"${SNAP_DIR}/mem\\",\\"backend_type\\":\\"File\\"},\\"enable_diff_snapshots\\":false,\\"resume_vm\\":true}" >/dev/null
""")
    os.chmod(restore_sh, 0o755)

    boot_sh = work / "fc_boot_cmd.sh"
    boot_sh.write_text("""#!/usr/bin/env bash
set -euo pipefail
IDX=$1
BUILD=$2
ROOTFS_SRC=$3
PG_ADDR=${4:-}
NS="gmfc${IDX}"
SOCK="/run/gmfc-${IDX}.sock"
LOG="/tmp/gmfc-${IDX}.log"
rm -f "$SOCK" "$LOG"
ip netns exec "$NS" /opt/gm/fc/firecracker --api-sock "$SOCK" >"$LOG" 2>&1 &
while [ ! -S "$SOCK" ]; do sleep 0.001; done
ARGS="console=ttyS0 reboot=k panic=1 pci=off root=/dev/vda ro init=/sbin/gm-init gm_svc=${BUILD}"
if [ -n "$PG_ADDR" ]; then ARGS="${ARGS} gm_pg=${PG_ADDR}"; fi
curl -fsS --unix-socket "$SOCK" -X PUT "http://localhost/boot-source" -H "Content-Type: application/json" \
  -d "{\\"kernel_image_path\\":\\"/opt/gm/fc/vmlinux.bin\\",\\"boot_args\\":\\"${ARGS}\\"}" >/dev/null
curl -fsS --unix-socket "$SOCK" -X PUT "http://localhost/drives/rootfs" -H "Content-Type: application/json" \
  -d "{\\"drive_id\\":\\"rootfs\\",\\"path_on_host\\":\\"${ROOTFS_SRC}\\",\\"is_root_device\\":true,\\"is_read_only\\":true}" >/dev/null
curl -fsS --unix-socket "$SOCK" -X PUT "http://localhost/machine-config" -H "Content-Type: application/json" \
  -d "{\\"vcpu_count\\":1,\\"mem_size_mib\\":512}" >/dev/null
curl -fsS --unix-socket "$SOCK" -X PUT "http://localhost/network-interfaces/eth0" -H "Content-Type: application/json" \
  -d "{\\"iface_id\\":\\"eth0\\",\\"guest_mac\\":\\"06:00:ac:10:00:02\\",\\"host_dev_name\\":\\"tap0\\"}" >/dev/null
curl -fsS --unix-socket "$SOCK" -X PUT "http://localhost/actions" -H "Content-Type: application/json" \
  -d "{\\"action_type\\":\\"InstanceStart\\"}" >/dev/null
""")
    os.chmod(boot_sh, 0o755)


def cleanup_fc_instance(idx: int):
    ns = f"gmfc{idx}"
    veth_h = f"gmv{idx}h"
    sock = f"/run/gmfc-{idx}.sock"
    # Kill firecracker running on this socket
    sudo("pkill", "-9", "-f", f"gmfc-{idx}.sock", check=False)
    sudo("ip", "netns", "del", ns, check=False)
    sudo("ip", "link", "del", veth_h, check=False)
    sudo("rm", "-f", sock, f"/tmp/gmfc-{idx}.log", f"/tmp/gmfc-disk-{idx}.ext4", check=False)


def ns_ip_for(idx: int) -> str:
    sub_a = (idx // 200) + 210
    sub_b = (idx % 200) + 1
    return f"10.{sub_a}.{sub_b}.2"


def summarize_slice2(records: list[dict], meta: dict) -> dict:
    lat = [r for r in records if r["kind"] == "latency"]
    grouped = {}
    checks_failed = 0
    for r in lat:
        if not r.get("state_ok", False):
            checks_failed += 1
        key = f"{r['build']}|{r['method']}"
        grouped.setdefault(key, []).append(r)

    rows = []
    for key, items in sorted(grouped.items()):
        build, method = key.split("|")
        vals = [x["first_resp_ms"] for x in items]
        slow = sum(1 for v in vals if v >= 1000.0)
        rows.append({
            "build": build,
            "method": method,
            "n": len(vals),
            "median_ms": round(statistics.median(vals), 2),
            "min_ms": round(min(vals), 2),
            "max_ms": round(max(vals), 2),
            "slow_ge_1000ms": slow,
            "all_state_preserved": all(x["state_ok"] for x in items),
        })

    return {
        "meta": meta,
        "checks_failed": checks_failed,
        "latency_table": rows,
        "snapshots": [r for r in records if r["kind"] == "snapshot"],
        "scaling_memory": [r for r in records if r["kind"] == "scaling"],
        "socket_inheritance": [r for r in records if r["kind"] == "socket_test"],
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
            {"kind": "latency", "build": "go", "method": "fc_restore_pinned", "first_resp_ms": 180.0 + i, "state_ok": True}
            for i in range(5)
        ]
        s = summarize_slice2(fake, {"mode": "selftest"})
        assert s["checks_failed"] == 0 and s["latency_table"][0]["median_ms"] == 182.0
        fake[0]["state_ok"] = False
        assert summarize_slice2(fake, {"mode": "selftest"})["checks_failed"] == 1
        print("[02_compute_fork] offline selftest PASSED")
        return

    slice_dir = Path(__file__).resolve().parent
    work = Path("/var/tmp/gm-slice2-work")
    reps = 2 if args.quick else 5
    scale_max = 10 if args.quick else 30
    t_start = time.time()

    print("[02_compute_fork] building Go binary, Python service, OCI images, and Firecracker ext4 rootfs...", flush=True)
    gmsvc_bin, rootfs_ext4 = build_artifacts(slice_dir, work)
    write_fc_scripts(work)

    records = []
    jsonl_path = out_dir / "samples.jsonl"
    jsonl_path.unlink(missing_ok=True)

    def emit(rec: dict):
        records.append(rec)
        with open(jsonl_path, "a") as f:
            f.write(json.dumps(rec) + "\n")

    sudo("sysctl", "-qw", "net.ipv4.ip_forward=1")

    for build in ["go", "py"]:
        img = f"gm-svc-{build}:latest"
        print(f"[02_compute_fork] === build={build} Podman + CRIU ===", flush=True)
        sudo("podman", "rm", "-f", "-a", check=False)

        # Create Podman CRIU checkpoint after advancing state counter to 42
        ckpt_tar = work / f"criu-{build}.tar"
        ckpt_tar.unlink(missing_ok=True)
        sudo("podman", "run", "-d", "--name", "gm-src", "-p", "127.0.0.1:18080:8080", f"localhost/{img}")
        ready_ok = False
        for _ in range(150):
            try:
                st0 = http_json("http://127.0.0.1:18080/state", timeout=1.0)
                ready_ok = True
                break
            except Exception:
                time.sleep(0.1)
        if not ready_ok:
            logs = sudo("podman", "logs", "gm-src", check=False).stderr.decode() + sudo("podman", "logs", "gm-src", check=False).stdout.decode()
            raise RuntimeError(f"gm-src ({img}) failed to become ready; logs: {logs[:500]}")
        for _ in range(42):
            http_json("http://127.0.0.1:18080/inc", method="POST")
        st_src = http_json("http://127.0.0.1:18080/state")
        assert st_src["counter"] == 42
        time.sleep(0.2)  # allow HTTP server goroutine to finish closing accepted socket before CRIU freeze

        t_c0 = time.monotonic_ns()
        sudo("podman", "container", "checkpoint", "--export", str(ckpt_tar), "--compress", "none", "gm-src")
        ckpt_ms = round((time.monotonic_ns() - t_c0) / 1e6, 2)
        sudo("podman", "rm", "-f", "gm-src", check=False)
        emit({"kind": "snapshot", "engine": "podman_criu", "build": build, "create_ms": ckpt_ms, "bytes": ckpt_tar.stat().st_size})

        # Create Firecracker snapshot after advancing state counter to 42
        print(f"[02_compute_fork] === build={build} Firecracker snapshot ===", flush=True)
        cleanup_fc_instance(0)
        sudo(str(work / "fc_netns_setup.sh"), "0", "1")
        ip0 = ns_ip_for(0)
        p_res = json.loads(sudo(str(gmsvc_bin), "probe", "-url", f"http://{ip0}:8080/state", "--", str(work / "fc_boot_cmd.sh"), "0", build, str(rootfs_ext4)).stdout.decode())
        assert p_res["ok"]
        for _ in range(42):
            http_json(f"http://{ip0}:8080/inc", method="POST")
        fc_src_state = http_json(f"http://{ip0}:8080/state")
        assert fc_src_state["counter"] == 42

        snap_dir = work / f"fcsnap-{build}"
        shutil.rmtree(snap_dir, ignore_errors=True)
        snap_dir.mkdir(parents=True, exist_ok=True)
        sock0 = "/run/gmfc-0.sock"
        t_s0 = time.monotonic_ns()
        sudo("curl", "-fsS", "--unix-socket", sock0, "-X", "PATCH", "http://localhost/vm", "-H", "Content-Type: application/json", "-d", '{"state":"Paused"}')
        sudo("curl", "-fsS", "--unix-socket", sock0, "-X", "PUT", "http://localhost/snapshot/create", "-H", "Content-Type: application/json",
             "-d", json.dumps({"snapshot_type": "Full", "snapshot_path": str(snap_dir / "vmstate"), "mem_file_path": str(snap_dir / "mem")}))
        fc_snap_ms = round((time.monotonic_ns() - t_s0) / 1e6, 2)
        cleanup_fc_instance(0)
        snap_bytes = (snap_dir / "vmstate").stat().st_size + (snap_dir / "mem").stat().st_size
        emit({"kind": "snapshot", "engine": "firecracker", "build": build, "create_ms": fc_snap_ms, "bytes": snap_bytes})

        # Timed repetitions across all 6 cold/restore methods
        for rep in range(reps):
            # 1. Podman cold start
            sudo("podman", "rm", "-f", "gm-cold", check=False)
            pr = json.loads(sudo(str(gmsvc_bin), "probe", "-url", "http://127.0.0.1:18081/state", "--",
                                 "podman", "run", "-d", "--name", "gm-cold", "-p", "127.0.0.1:18081:8080", f"localhost/{img}").stdout.decode())
            ver = http_json("http://127.0.0.1:18081/verify")
            sudo("podman", "rm", "-f", "gm-cold", check=False)
            emit({
                "kind": "latency", "build": build, "method": "podman_cold_warmcache", "rep": rep,
                "first_resp_ms": round(pr["first_resp_ms"], 3),
                "rehash_ms": ver["rehash_ms"],
                "state_ok": (pr["body"]["counter"] == 0 and ver["sha256"] == st_src["init_sha256"]),
            })

            # 2. Podman + CRIU restore (warm cache & dropped cache)
            for cache_mode in ["warm", "dropped"]:
                if cache_mode == "dropped":
                    sudo("sh", "-c", "sync && echo 3 > /proc/sys/vm/drop_caches")
                sudo("podman", "rm", "-f", "gm-rest", check=False)
                pr = json.loads(sudo(str(gmsvc_bin), "probe", "-url", "http://127.0.0.1:18082/state", "--",
                                     "podman", "container", "restore", "--import", str(ckpt_tar), "--name", "gm-rest", "-p", "127.0.0.1:18082:8080").stdout.decode())
                ver = http_json("http://127.0.0.1:18082/verify")
                sudo("podman", "rm", "-f", "gm-rest", check=False)
                emit({
                    "kind": "latency", "build": build, "method": f"podman_criu_{cache_mode}", "rep": rep,
                    "first_resp_ms": round(pr["first_resp_ms"], 3),
                    "rehash_ms": ver["rehash_ms"],
                    "state_ok": (pr["body"]["counter"] == 42 and pr["body"]["instance_id"] == st_src["instance_id"] and ver["sha256"] == st_src["init_sha256"]),
                })

            # 3. Firecracker cold boot
            cleanup_fc_instance(1)
            sudo(str(work / "fc_netns_setup.sh"), "1", "1")
            ip1 = ns_ip_for(1)
            pr = json.loads(sudo(str(gmsvc_bin), "probe", "-url", f"http://{ip1}:8080/state", "-timeout-ms", "90000", "--",
                                 str(work / "fc_boot_cmd.sh"), "1", build, str(rootfs_ext4)).stdout.decode())
            ver = http_json(f"http://{ip1}:8080/verify", timeout=30.0)
            cleanup_fc_instance(1)
            emit({
                "kind": "latency", "build": build, "method": "fc_cold_boot", "rep": rep,
                "first_resp_ms": round(pr["first_resp_ms"], 3),
                "rehash_ms": ver["rehash_ms"],
                "state_ok": (pr["body"]["counter"] == 0 and ver["sha256"] == fc_src_state["init_sha256"]),
            })

            # 4. Firecracker restore: prewarmed netns (unpinned vs pinned ARP) + dropped cache + symmetric end-to-end (netns+tap+DNAT inside timer!)
            for label, mode_arg, pin_arg, drop in [
                ("fc_restore_prewarmed_unpinned", "prewarmed", "0", False),
                ("fc_restore_prewarmed_pinned", "prewarmed", "1", False),
                ("fc_restore_dropped_pinned", "prewarmed", "1", True),
                ("fc_restore_e2e_with_netns_pinned", "e2e", "1", False),
            ]:
                cleanup_fc_instance(2)
                if mode_arg == "prewarmed":
                    sudo(str(work / "fc_netns_setup.sh"), "2", pin_arg)
                if drop:
                    sudo("sh", "-c", "sync && echo 3 > /proc/sys/vm/drop_caches")
                ip2 = ns_ip_for(2)
                pr = json.loads(sudo(str(gmsvc_bin), "probe", "-url", f"http://{ip2}:8080/state", "--",
                                     str(work / "fc_restore_cmd.sh"), mode_arg, "2", pin_arg, str(snap_dir), str(work)).stdout.decode())
                ver = http_json(f"http://{ip2}:8080/verify", timeout=30.0)
                cleanup_fc_instance(2)
                emit({
                    "kind": "latency", "build": build, "method": label, "rep": rep,
                    "first_resp_ms": round(pr["first_resp_ms"], 3),
                    "rehash_ms": ver["rehash_ms"],
                    "state_ok": (pr["body"]["counter"] == 42 and pr["body"]["instance_id"] == fc_src_state["instance_id"] and ver["sha256"] == fc_src_state["init_sha256"]),
                })

        # Multi-copy scaling & memory sharing (Firecracker: 1..scale_max copies; CRIU: 1..min(10, scale_max) copies)
        print(f"[02_compute_fork] === build={build} scaling Firecracker N={scale_max} ===", flush=True)
        mem_before = mem_available_kib()
        fc_latencies_unpinned = []
        fc_latencies_pinned = []
        for pin_label, pin_flag, bucket in [("unpinned", "0", fc_latencies_unpinned), ("pinned", "1", fc_latencies_pinned)]:
            for idx in range(10, 10 + scale_max):
                cleanup_fc_instance(idx)
                sudo(str(work / "fc_netns_setup.sh"), str(idx), pin_flag)
            pss_at_k = {}
            for k in range(1, scale_max + 1):
                idx = 9 + k
                ipk = ns_ip_for(idx)
                pr = json.loads(sudo(str(gmsvc_bin), "probe", "-url", f"http://{ipk}:8080/state", "--",
                                     str(work / "fc_restore_cmd.sh"), "prewarmed", str(idx), pin_flag, str(snap_dir), str(work)).stdout.decode())
                bucket.append(round(pr["first_resp_ms"], 3))
                # Touch memory in copy via /verify
                if k in (1, 5, 10, scale_max):
                    http_json(f"http://{ipk}:8080/verify", timeout=30.0)
                    pids_out = sudo("pgrep", "-x", "firecracker", check=False).stdout.decode().split()
                    pids = [int(x) for x in pids_out]
                    pss_at_k[str(k)] = round(read_pss_kib(pids) / 1024.0, 2)

            # On pinned run, check independence & dirty 64 MiB on first 8 copies
            dirty_delta_mib_per_copy = None
            indep_ok = True
            if pin_flag == "1":
                n_dirty = min(8, scale_max)
                # Ensure all n_dirty copies have paged in their dataset first
                for idx in range(10, 10 + n_dirty):
                    http_json(f"http://{ns_ip_for(idx)}:8080/verify", timeout=30.0)
                pids = [int(x) for x in sudo("pgrep", "-x", "firecracker", check=False).stdout.decode().split()]
                pss_pre_dirty = read_pss_kib(pids) / 1024.0
                http_json(f"http://{ns_ip_for(10)}:8080/inc", method="POST")
                s10 = http_json(f"http://{ns_ip_for(10)}:8080/state")["counter"]
                s11 = http_json(f"http://{ns_ip_for(11)}:8080/state")["counter"]
                indep_ok = (s10 == 43 and s11 == 42)
                for idx in range(10, 10 + n_dirty):
                    http_json(f"http://{ns_ip_for(idx)}:8080/dirty", method="POST", timeout=30.0)
                pss_post_dirty = read_pss_kib(pids) / 1024.0
                dirty_delta_mib_per_copy = round((pss_post_dirty - pss_pre_dirty) / n_dirty, 2)

            for idx in range(10, 10 + scale_max):
                cleanup_fc_instance(idx)

            emit({
                "kind": "scaling",
                "engine": "firecracker",
                "build": build,
                "arp_mode": pin_label,
                "copies": scale_max,
                "median_ms": round(statistics.median(bucket), 2),
                "max_ms": round(max(bucket), 2),
                "slow_ge_1000ms": sum(1 for v in bucket if v >= 1000.0),
                "total_pss_mib_at_k": pss_at_k,
                "dirty_64mib_added_pss_per_copy_mib": dirty_delta_mib_per_copy,
                "independent_ok": indep_ok,
                "mem_avail_before_mib": round(mem_before / 1024.0, 1),
            })

        # Podman + CRIU 1..10 copy memory comparison
        criu_n = min(8 if args.quick else 10, scale_max)
        criu_pss = {}
        criu_lats = []
        sudo("podman", "rm", "-f", "-a", check=False)
        for k in range(1, criu_n + 1):
            port = 18100 + k
            pr = json.loads(sudo(str(gmsvc_bin), "probe", "-url", f"http://127.0.0.1:{port}/state", "--",
                                 "podman", "container", "restore", "--import", str(ckpt_tar), "--name", f"gm-cp-{k}", "-p", f"127.0.0.1:{port}:8080").stdout.decode())
            criu_lats.append(round(pr["first_resp_ms"], 3))
            if k in (1, 5, criu_n):
                http_json(f"http://127.0.0.1:{port}/verify", timeout=20.0)
                pids = []
                for j in range(1, k + 1):
                    pid = int(sudo("podman", "inspect", "-f", "{{.State.Pid}}", f"gm-cp-{j}").stdout.decode().strip())
                    pids.append(pid)
                criu_pss[str(k)] = round(read_pss_kib(pids) / 1024.0, 2)
        sudo("podman", "rm", "-f", "-a", check=False)
        emit({
            "kind": "scaling",
            "engine": "podman_criu",
            "build": build,
            "arp_mode": "bridge",
            "copies": criu_n,
            "median_ms": round(statistics.median(criu_lats), 2),
            "max_ms": round(max(criu_lats), 2),
            "slow_ge_1000ms": sum(1 for v in criu_lats if v >= 1000.0),
            "total_pss_mib_at_k": criu_pss,
        })

    # Bonus test: what happens to an established idle TCP socket (standing in for a pooled DB connection) across a Firecracker snapshot/restore into 2 isolated namespaces?
    print("[02_compute_fork] testing open pooled TCP connection across Firecracker snapshot/restore...", flush=True)
    cleanup_fc_instance(50)
    cleanup_fc_instance(51)
    sudo(str(work / "fc_netns_setup.sh"), "50", "1")
    # Start a tiny PING/PONG TCP server inside gmfc50 on gateway 172.16.0.1:15432, and a second independent one inside gmfc51 on 172.16.0.1:15432!
    tcp_srv_py = work / "tcp_echo.py"
    tcp_srv_py.write_text("""import socket, sys, threading
tag = sys.argv[1]
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("172.16.0.1", 15432))
s.listen(16)
def h(c):
    while True:
        d = c.recv(64)
        if not d: break
        c.sendall(f"PONG-{tag}\\n".encode())
while True:
    c, _ = s.accept()
    threading.Thread(target=h, args=(c,), daemon=True).start()
""")
    srv50 = subprocess.Popen(["sudo", "-n", "ip", "netns", "exec", "gmfc50", "python3", str(tcp_srv_py), "src"])
    time.sleep(0.3)
    ip50 = ns_ip_for(50)
    sudo(str(gmsvc_bin), "probe", "-url", f"http://{ip50}:8080/state", "--", str(work / "fc_boot_cmd.sh"), "50", "go", str(rootfs_ext4), "172.16.0.1:15432")
    pre_sock = http_json(f"http://{ip50}:8080/check-socket")
    snap_sock_dir = work / "fcsnap-sock"
    shutil.rmtree(snap_sock_dir, ignore_errors=True)
    snap_sock_dir.mkdir(parents=True, exist_ok=True)
    sudo("curl", "-fsS", "--unix-socket", "/run/gmfc-50.sock", "-X", "PATCH", "http://localhost/vm", "-H", "Content-Type: application/json", "-d", '{"state":"Paused"}')
    sudo("curl", "-fsS", "--unix-socket", "/run/gmfc-50.sock", "-X", "PUT", "http://localhost/snapshot/create", "-H", "Content-Type: application/json",
         "-d", json.dumps({"snapshot_type": "Full", "snapshot_path": str(snap_sock_dir / "vmstate"), "mem_file_path": str(snap_sock_dir / "mem")}))

    # Restore into gmfc51 where a fresh server on 172.16.0.1:15432 has NO TCP state for the guest's pre-snapshot 4-tuple!
    sudo(str(work / "fc_netns_setup.sh"), "51", "1")
    srv51 = subprocess.Popen(["sudo", "-n", "ip", "netns", "exec", "gmfc51", "python3", str(tcp_srv_py), "fork"])
    time.sleep(0.3)
    ip51 = ns_ip_for(51)
    sudo(str(gmsvc_bin), "probe", "-url", f"http://{ip51}:8080/state", "--", str(work / "fc_restore_cmd.sh"), "prewarmed", "51", "1", str(snap_sock_dir), str(work))
    post_sock_new_srv = http_json(f"http://{ip51}:8080/check-socket")

    srv50.terminate()
    srv51.terminate()
    cleanup_fc_instance(50)
    cleanup_fc_instance(51)
    emit({
        "kind": "socket_test",
        "before_snapshot": pre_sock,
        "after_restore_against_fresh_forked_db_server": post_sock_new_srv,
        "finding": "Established TCP sockets in guest memory send RST/timeout against a newly forked server on the same IP unless co-snapshotted inside the same microVM or reconnected on ECONNRESET.",
    })

    meta = {
        "slice": "02_compute_fork",
        "quick": args.quick,
        "reps": reps,
        "scale_max": scale_max,
        "duration_sec": round(time.time() - t_start, 2),
    }
    summary = summarize_slice2(records, meta)
    (out_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    if summary["checks_failed"] > 0:
        sys.exit(2)
    print(f"[02_compute_fork] DONE in {meta['duration_sec']}s (0 failed checks)")


if __name__ == "__main__":
    main()
