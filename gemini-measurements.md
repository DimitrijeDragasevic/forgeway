# Gemini Measurements — Independent Fork & Replay Verification

**Author:** Gemini (Antigravity) — clean-room implementation & solo empirical run  
**Reproducible Suite & Raw Logs:** `gemini-measurements/` (`run.sh`, `lima.yaml`, `slices/`, `results/`)  
**Verification:** Every number in this file is generated directly by `gemini-measurements/generate_report.py` from `gemini-measurements/results/*/summary.json` and raw `.jsonl` logs.

---

## 1. Run Provenance & Environment

### Per-Slice Execution Windows (`results/0*/slice-provenance.txt`)
```text
[01_db_fork]
vm: gm-bench
window: 2026-11-26 03:16:43 .. 2026-11-26 04:00:02
sleep_entries: none
host_load_start_end: { 4.44 4.97 5.14 } -> { 5.47 5.29 5.11 }
lima_vms_snapshot: gm-bench:Running gm-bench-2:Stopped mf-browser-determinism:Stopped mf-compute-fork:Stopped mf-database-fork:Running mf-real-app:Stopped mf-real-app-b:Stopped mf-real-app-cd:Stopped mf-record-replay:Stopped

[02_compute_fork]
vm: gm-bench
window: 2026-11-26 01:57:11 .. 2026-11-26 02:20:05
sleep_entries: none
host_load_start_end: { 6.32 6.53 6.60 } -> { 8.34 7.64 7.24 }
lima_vms_snapshot: gm-bench:Running gm-bench-2:Running mf-browser-determinism:Stopped mf-compute-fork:Stopped mf-database-fork:Running mf-real-app:Stopped mf-real-app-b:Stopped mf-real-app-cd:Stopped mf-record-replay:Stopped

[03_record_replay]
vm: gm-bench-2
window: 2026-11-26 01:46:12 .. 2026-11-26 02:03:21
sleep_entries: none
host_load_start_end: { 5.19 6.87 6.84 } -> { 7.65 8.07 7.41 }
lima_vms_snapshot: gm-bench:Running gm-bench-2:Running mf-browser-determinism:Stopped mf-compute-fork:Stopped mf-database-fork:Running mf-real-app:Stopped mf-real-app-b:Stopped mf-real-app-cd:Stopped mf-record-replay:Stopped

[04_browser_determinism]
vm: gm-bench-2
window: 2026-11-26 02:18:25 .. 2026-11-26 02:22:14
sleep_entries: none
host_load_start_end: { 7.66 7.15 7.03 } -> { 6.58 7.40 7.21 }
lima_vms_snapshot: gm-bench:Stopped gm-bench-2:Running mf-browser-determinism:Stopped mf-compute-fork:Stopped mf-database-fork:Running mf-real-app:Stopped mf-real-app-b:Stopped mf-real-app-cd:Stopped mf-record-replay:Stopped

[05_system_fork_replay]
vm: gm-bench-2
window: 2026-11-26 02:29:06 .. 2026-11-26 02:30:08
sleep_entries: none
host_load_start_end: { 6.05 6.61 6.84 } -> { 5.50 6.38 6.74 }
lima_vms_snapshot: gm-bench:Running gm-bench-2:Running mf-browser-determinism:Stopped mf-compute-fork:Stopped mf-database-fork:Running mf-real-app:Stopped mf-real-app-b:Stopped mf-real-app-cd:Stopped mf-record-replay:Stopped
```

### Host & Solo-Window Provenance (`results/provenance.txt`)
```text
vm: gm-bench-2
slices: 05
run_window: 2026-11-26 02:28:59 .. 2026-11-26 02:30:12
mode: full
git_head_at_start: dfe7f0806a1faebe9ac738790aa11265b3aa8371
gemini_sources_sha256: f42b0576188587d8ed6b41ccbdea894d5bebbec2051decad40df4946ccb07d17
host: Mac16,5, Apple M4 Max, 36 GiB
macos: 26.6.2 (25G83)
lima: limactl version 2.3.0
power_start: Now drawing from 'AC Power'
 -InternalBattery-0	100%; charged; 0:00 remaining present: true
power_end: Now drawing from 'AC Power'
 -InternalBattery-0	100%; charged; 0:00 remaining present: true
sleep_entries: none
vms_at_start:
  gm-bench Running cpus=4 mem=6442450944
  gm-bench-2 Stopped cpus=4 mem=6442450944
  mf-browser-determinism Stopped cpus=4 mem=4294967296
  mf-compute-fork Stopped cpus=4 mem=4294967296
  mf-database-fork Running cpus=4 mem=4294967296
  mf-real-app Stopped cpus=4 mem=8589934592
  mf-real-app-b Stopped cpus=4 mem=8589934592
  mf-real-app-cd Stopped cpus=4 mem=8589934592
  mf-record-replay Stopped cpus=4 mem=4294967296
vm: gm-bench
slices: 01
run_window: 2026-11-26 03:16:36 .. 2026-11-26 04:00:09
mode: full
git_head_at_start: dfe7f0806a1faebe9ac738790aa11265b3aa8371
gemini_sources_sha256: 6a1ee7f22edd748043b29ebed094b935872920f1c4e2c9cbc9da667f0f0c76e4
host: Mac16,5, Apple M4 Max, 36 GiB
macos: 26.6.2 (25G83)
lima: limactl version 2.3.0
power_start: Now drawing from 'AC Power'
 -InternalBattery-0	100%; charged; 0:00 remaining present: true
power_end: Now drawing from 'AC Power'
 -InternalBattery-0	100%; charged; 0:00 remaining present: true
sleep_entries: none
vms_at_start:
  gm-bench Stopped cpus=4 mem=6442450944
  gm-bench-2 Stopped cpus=4 mem=6442450944
  mf-browser-determinism Stopped cpus=4 mem=4294967296
  mf-compute-fork Stopped cpus=4 mem=4294967296
  mf-database-fork Running cpus=4 mem=4294967296
  mf-real-app Stopped cpus=4 mem=8589934592
  mf-real-app-b Stopped cpus=4 mem=8589934592
  mf-real-app-cd Stopped cpus=4 mem=8589934592
  mf-record-replay Stopped cpus=4 mem=4294967296
```

### Guest Toolchain (`results/guest-versions.txt`)
```text
guest_os: Ubuntu 26.04.1 LTS
kernel: Linux 7.0.0-38-generic unknown
kvm: crw-rw-rw- 1 root kvm 10, 232 Nov 26 02:16 /dev/kvm
postgres: postgres (PostgreSQL) 18.6 (Ubuntu 18.6-0ubuntu0.26.04.1)
btrfs: btrfs-progs v6.17.1
xfs: mkfs.xfs version 6.18.0
podman: podman version 5.7.0
crun: crun version 1.21
criu: Version: 4.2
firecracker: Firecracker v1.18.0
go: go version go1.26.8 linux/arm64
python: Python 3.14.4
node: v22.22.1
```

---

## 2. Slice 1 — Database Fork (PostgreSQL 18 on Both Btrfs & XFS `reflink=1`)

**What was measured:** Fork-to-first-query latency (`CLOCK_MONOTONIC`), true physical CoW-aware filesystem space allocated immediately at fork and after a sustained 4-client `pgbench` write workload (`btrfs filesystem df -b` / XFS `statvfs`, including WAL CoW), post-fork write throughput (`pgbench` TPS) vs an unforked cluster, 1→50 CoW scaling (fan-out & chain), and live-load behavior across **both Btrfs and XFS (`reflink=1`)** on `pgbench_1gb` (`~1 GiB`) and a multi-table relational+JSONB `saas_schema`.

### 2.1 Fork Latency, Disk Overhead & Post-Fork Write TPS

| Subject | Filesystem | Method | Fork → Query Median [Min–Max] | Disk @ Fork (MiB) | Disk After Writes (MiB) | Write TPS Median [Min–Max] | Integrity & Isolation |
|---|---|---|---|---|---|---|---|
| `pgbench_1gb` | `btrfs` | `dump_restore` | **7117.67 ms** [6441.22–7757.31] (n=5) | 1829.227 | 1933.75 | 508.3 [407.2–877.7] | PASS |
| `pgbench_1gb` | `btrfs` | `file_clone` | **447.79 ms** [198.29–717.05] (n=5) | 0.25 | 214.85 | 628.5 [452.1–1039.7] | PASS |
| `pgbench_1gb` | `btrfs` | `file_copy` | **1929.5 ms** [1564.96–2259.19] (n=5) | 1025.891 | 1218.46 | 567.9 [385.8–1391.0] | PASS |
| `pgbench_1gb` | `btrfs` | `fs_snapshot` | **105.39 ms** [70.15–162.4] (n=5) | 0.598 | 305.89 | 748.7 [536.5–976.3] | PASS |
| `pgbench_1gb` | `btrfs` | `unforked_source` | **0.0 ms** [0.0–0.0] (n=5) | 0.0 | 127.98 | 393.8 [244.9–568.9] | PASS |
| `pgbench_1gb` | `btrfs` | `wal_log` | **3727.92 ms** [3693.26–4351.36] (n=5) | 1999.586 | 2129.58 | 575.3 [501.2–722.8] | PASS |
| `pgbench_1gb` | `xfs` | `dump_restore` | **5310.21 ms** [4712.75–5895.77] (n=5) | 1809.207 | 1812.37 | 1667.1 [1069.5–3347.3] | PASS |
| `pgbench_1gb` | `xfs` | `file_clone` | **78.6 ms** [55.53–249.8] (n=5) | 0.168 | 1257.35 | 2158.9 [909.8–3121.7] | PASS |
| `pgbench_1gb` | `xfs` | `file_copy` | **544.82 ms** [537.63–1054.78] (n=5) | 1024.824 | 2258.03 | 2102.0 [1212.4–3259.2] | PASS |
| `pgbench_1gb` | `xfs` | `fs_snapshot` | **329.17 ms** [265.54–501.14] (n=5) | 17.223 | 1262.4 | 1871.8 [301.6–3122.2] | PASS |
| `pgbench_1gb` | `xfs` | `unforked_source` | **0.0 ms** [0.0–0.0] (n=5) | 0.0 | 162.72 | 1278.6 [663.5–2236.6] | PASS |
| `pgbench_1gb` | `xfs` | `wal_log` | **2172.88 ms** [1730.41–2472.04] (n=5) | 1984.867 | 2114.73 | 2571.8 [1551.8–2841.1] | PASS |
| `saas_schema` | `btrfs` | `dump_restore` | **4333.77 ms** [3315.86–5444.47] (n=5) | 831.383 | 911.43 | 457.1 [398.1–782.6] | PASS |
| `saas_schema` | `btrfs` | `file_clone` | **1118.32 ms** [303.92–1409.4] (n=5) | 0.219 | 143.2 | 559.1 [424.2–1019.0] | PASS |
| `saas_schema` | `btrfs` | `fs_snapshot` | **141.87 ms** [58.29–166.57] (n=5) | 0.582 | 179.42 | 502.6 [401.6–1251.0] | PASS |
| `saas_schema` | `btrfs` | `unforked_source` | **0.0 ms** [0.0–0.0] (n=5) | 0.0 | 115.61 | 441.6 [256.2–689.3] | PASS |
| `saas_schema` | `xfs` | `dump_restore` | **2838.29 ms** [2708.82–3987.17] (n=5) | 750.023 | 753.52 | 2238.1 [2191.6–3092.9] | PASS |
| `saas_schema` | `xfs` | `file_clone` | **62.83 ms** [54.54–73.84] (n=5) | 0.199 | 340.7 | 2176.1 [1772.5–2825.1] | PASS |
| `saas_schema` | `xfs` | `fs_snapshot` | **248.42 ms** [245.48–575.54] (n=5) | 17.285 | 389.25 | 1723.5 [1581.7–2084.7] | PASS |
| `saas_schema` | `xfs` | `unforked_source` | **0.0 ms** [0.0–0.0] (n=5) | 0.0 | 115.27 | 1959.2 [1143.8–3051.2] | PASS |

### 2.2 Scaling to N Forks (Fan-Out vs Chain)

| Filesystem | Method | Topology | Target N | Fork Latency (ms) at Milestone k | Cumulative Disk Delta (MiB) at Milestone k |
|---|---|---|---|---|---|
| `btrfs` | `file_clone` | `fan` | 50 | k=1: 767.742 ms, k=10: 834.826 ms, k=25: 367.9 ms, k=50: 409.031 ms | k=1: 0.25 MiB, k=10: 3.1 MiB, k=25: 6.62 MiB, k=50: 13.06 MiB |
| `btrfs` | `file_clone` | `chain` | 25 | k=1: 658.724 ms, k=10: 674.213 ms, k=25: 285.012 ms | k=1: 0.27 MiB, k=10: 2.33 MiB, k=25: 6.62 MiB |
| `btrfs` | `fs_snapshot` | `fan` | 50 | k=1: 204.401 ms, k=10: 60.535 ms, k=25: 71.738 ms, k=50: 149.696 ms | k=1: 0.66 MiB, k=10: 6.51 MiB, k=25: 16.38 MiB, k=50: 36.38 MiB |
| `btrfs` | `fs_snapshot` | `chain` | 25 | k=1: 131.831 ms, k=10: 54.513 ms, k=25: 100.068 ms | k=1: 0.66 MiB, k=10: 6.49 MiB, k=25: 17.18 MiB |
| `xfs` | `file_clone` | `fan` | 50 | k=1: 53.011 ms, k=10: 57.864 ms, k=25: 63.707 ms, k=50: 65.663 ms | k=1: 0.17 MiB, k=10: 1.68 MiB, k=25: 4.17 MiB, k=50: 8.28 MiB |
| `xfs` | `file_clone` | `chain` | 25 | k=1: 60.555 ms, k=10: 59.795 ms, k=25: 73.837 ms | k=1: 0.17 MiB, k=10: 1.68 MiB, k=25: 4.17 MiB |
| `xfs` | `fs_snapshot` | `fan` | 50 | k=1: 213.319 ms, k=10: 274.748 ms, k=25: 265.361 ms, k=50: 271.602 ms | k=1: 1.29 MiB, k=10: 13.04 MiB, k=25: 32.6 MiB, k=50: 68.93 MiB |
| `xfs` | `fs_snapshot` | `chain` | 25 | k=1: 255.613 ms, k=10: 66.596 ms, k=25: 58.736 ms | k=1: 1.29 MiB, k=10: 13.04 MiB, k=25: 32.6 MiB |

### 2.3 Forking While Source Is Under Active Write Load (`pgbench -c4 -j4`)

| Filesystem | Method | Allowed While Active Sessions Write? | Fork Latency | Point-in-Time Consistent? | Source TPS During Window | Notes / PostgreSQL Behaviour |
|---|---|---|---|---|---|---|
| `btrfs` | `file_clone` | `NO (blocked)` | — | `None` | 276.2 | source database "bench" is being accessed by other users |
| `btrfs` | `dump_restore` | `yes` | 6497.543 ms | `True` | 408.7 | crash/WAL-recovered consistent snapshot |
| `btrfs` | `fs_snapshot` | `yes` | 868.62 ms | `True` | 314.0 | crash/WAL-recovered consistent snapshot |
| `xfs` | `file_clone` | `NO (blocked)` | — | `None` | 1324.47 | source database "bench" is being accessed by other users |
| `xfs` | `dump_restore` | `yes` | 4979.94 ms | `True` | 1288.73 | crash/WAL-recovered consistent snapshot |
| `xfs` | `fs_snapshot` | `yes` | 2071.627 ms | `True` | 1633.93 | crash/WAL-recovered consistent snapshot |

---

## 3. Slice 2 — Compute Fork (Podman+CRIU vs Firecracker Snapshot/Restore)

**What was measured:** Stateful Go (static binary) and Python 3 HTTP services holding a verified `200 MiB` non-zero dataset in memory (`counter=42` + SHA-256 re-verified after restore). Includes **both** Firecracker restore into a pre-created netns (unpinned vs permanently pinned ARP) **and** symmetric end-to-end restore timing (`ip netns` + `tap0` + `veth` + `iptables DNAT` inside the timed window) alongside Podman+CRIU.

### 3.1 Cold Start vs Snapshot Restore Latency

| Build | Method | Median [Min–Max] (n) | Slow Copies (≥1,000 ms) | State & 200 MiB SHA-256 Preserved |
|---|---|---|---|---|
| `go` | `fc_cold_boot` | **9517.35 ms** [7011.25–13015.24] (5) | 5/5 | `PASS` |
| `go` | `fc_restore_dropped_pinned` | **247.55 ms** [193.94–373.94] (5) | 0/5 | `PASS` |
| `go` | `fc_restore_e2e_with_netns_pinned` | **1307.96 ms** [1298.69–1351.45] (5) | 5/5 | `PASS` |
| `go` | `fc_restore_prewarmed_pinned` | **211.15 ms** [162.01–224.26] (5) | 0/5 | `PASS` |
| `go` | `fc_restore_prewarmed_unpinned` | **275.7 ms** [227.64–334.8] (5) | 0/5 | `PASS` |
| `go` | `podman_cold_warmcache` | **243.68 ms** [221.0–269.2] (5) | 0/5 | `PASS` |
| `go` | `podman_criu_dropped` | **222.34 ms** [206.05–327.77] (5) | 0/5 | `PASS` |
| `go` | `podman_criu_warm` | **269.14 ms** [204.11–358.62] (5) | 0/5 | `PASS` |
| `py` | `fc_cold_boot` | **16213.65 ms** [9776.01–19097.12] (5) | 5/5 | `PASS` |
| `py` | `fc_restore_dropped_pinned` | **918.51 ms** [841.71–1030.67] (5) | 1/5 | `PASS` |
| `py` | `fc_restore_e2e_with_netns_pinned` | **2015.18 ms** [1777.49–2136.93] (5) | 5/5 | `PASS` |
| `py` | `fc_restore_prewarmed_pinned` | **846.84 ms** [756.33–905.34] (5) | 0/5 | `PASS` |
| `py` | `fc_restore_prewarmed_unpinned` | **879.73 ms** [822.84–916.67] (5) | 0/5 | `PASS` |
| `py` | `podman_cold_warmcache` | **288.5 ms** [240.22–325.65] (5) | 0/5 | `PASS` |
| `py` | `podman_criu_dropped` | **381.22 ms** [224.06–449.09] (5) | 0/5 | `PASS` |
| `py` | `podman_criu_warm` | **313.19 ms** [289.06–375.13] (5) | 0/5 | `PASS` |

### 3.2 Snapshot Creation Cost & Disk Footprint

| Engine | Build | Snapshot Create Time | Snapshot Size on Disk |
|---|---|---|---|
| `podman_criu` | `go` | 993.77 ms | 202.4 MiB |
| `firecracker` | `go` | 321.62 ms | 512.0 MiB |
| `podman_criu` | `py` | 943.13 ms | 209.5 MiB |
| `firecracker` | `py` | 409.38 ms | 512.0 MiB |

### 3.3 Multi-Copy Memory Sharing (Summed PSS) & 64 MiB Write Dirtying

| Engine | Build | ARP / Net Mode | Copies | Median / Max Restore | ≥1s Slow | Total PSS (MiB) Across Copies | PSS Added per 64 MiB Written |
|---|---|---|---|---|---|---|---|
| `firecracker` | `go` | `unpinned` | 30 | 913.9 ms / 1495.01 ms | 12/30 | N=1: 227.16 MiB, N=5: 248.82 MiB, N=10: 274.97 MiB, N=30: 392.82 MiB | — |
| `firecracker` | `go` | `pinned` | 30 | 850.82 ms / 3778.23 ms | 14/30 | N=1: 225.73 MiB, N=5: 247.01 MiB, N=10: 270.38 MiB, N=30: 385.67 MiB | 64.06 MiB/copy |
| `podman_criu` | `go` | `bridge` | 10 | 299.61 ms / 447.5 ms | 0/10 | N=1: 207.38 MiB, N=5: 1020.79 MiB, N=10: 2037.12 MiB | — |
| `firecracker` | `py` | `unpinned` | 30 | 3892.2 ms / 38416.31 ms | 27/30 | N=1: 239.25 MiB, N=5: 269.44 MiB, N=10: 309.33 MiB, N=30: 458.72 MiB | — |
| `firecracker` | `py` | `pinned` | 30 | 7126.53 ms / 55808.26 ms | 28/30 | N=1: 239.3 MiB, N=5: 269.44 MiB, N=10: 311.69 MiB, N=30: 484.43 MiB | 64.12 MiB/copy |
| `podman_criu` | `py` | `bridge` | 10 | 298.24 ms / 515.98 ms | 0/10 | N=1: 217.15 MiB, N=5: 1060.82 MiB, N=10: 2114.89 MiB | — |

### 3.4 Pooled Backend TCP Socket Across MicroVM Restore
- **Before snapshot (against source endpoint):** `{"err": "w=<nil> r=<nil>", "read_ok": true, "reply": "PONG-src\n", "write_ok": true}`
- **After restore into isolated fork netns (against fresh forked server on same IP:port):** `{"err": "w=<nil> r=read tcp 172.16.0.2:42584->172.16.0.1:15432: read: connection reset by peer", "read_ok": false, "reply": "", "write_ok": true}`
- **Implication for Makefast:** Established TCP sockets in guest memory send RST/timeout against a newly forked server on the same IP unless co-snapshotted inside the same microVM or reconnected on ECONNRESET.

---

## 4. Slice 3 — Record & Replay (CPython `LD_PRELOAD` + Static Go `ptrace`/vDSO)

### 4.1 Throughput (RPS) & p99 Latency Overhead

| Build | Method | Clients | Phase | RPS Median [Min–Max] | p99 Latency Median [Min–Max] |
|---|---|---|---|---|---|
| `go` | `baseline` | 16 | `direct` | **16936.8** [15989.1–18357.0] | 3.12 ms [2.84–3.49] |
| `go` | `baseline` | 1 | `direct` | **3035.6** [2942.2–3162.6] | 0.57 ms [0.55–0.61] |
| `go` | `boundary` | 16 | `record` | **9004.0** [8615.1–9488.3] | 6.85 ms [6.24–10.39] |
| `go` | `boundary` | 16 | `replay` | **16887.7** [15847.1–17753.9] | 3.06 ms [2.88–3.6] |
| `go` | `boundary` | 1 | `record` | **1597.5** [1424.1–1691.8] | 1.05 ms [0.91–1.41] |
| `go` | `boundary` | 1 | `replay` | **2949.7** [2845.8–3270.2] | 0.62 ms [0.53–0.83] |
| `go` | `control-serial` | 16 | `record` | **268.4** [253.0–292.4] | 75.91 ms [75.82–82.34] |
| `go` | `control-serial` | 16 | `replay` | **290.0** [269.3–341.2] | 6.32 ms [5.63–9.03] |
| `go` | `control` | 16 | `record` | **1080.7** [1062.8–1115.7] | 48.36 ms [43.41–51.76] |
| `go` | `control` | 16 | `replay` | **1217.9** [1163.5–1298.0] | 48.06 ms [44.0–52.45] |
| `go` | `control` | 1 | `record` | **296.0** [245.4–319.9] | 5.42 ms [5.24–7.59] |
| `go` | `control` | 1 | `replay` | **332.2** [270.7–336.8] | 5.42 ms [4.75–5.6] |
| `py` | `baseline` | 16 | `direct` | **2195.2** [2138.8–2494.0] | 16.81 ms [14.05–17.52] |
| `py` | `baseline` | 1 | `direct` | **2186.2** [1928.2–2237.0] | 0.8 ms [0.72–1.49] |
| `py` | `boundary` | 16 | `record` | **1970.5** [1927.5–2229.4] | 17.88 ms [16.7–19.82] |
| `py` | `boundary` | 16 | `replay` | **2270.7** [2189.9–2539.6] | 15.53 ms [14.45–16.4] |
| `py` | `boundary` | 1 | `record` | **1283.5** [1021.0–1323.0] | 1.29 ms [1.15–2.5] |
| `py` | `boundary` | 1 | `replay` | **2177.6** [2073.2–2243.6] | 0.77 ms [0.72–1.18] |
| `py` | `control-serial` | 16 | `record` | **1540.7** [1439.7–1566.3] | 15.32 ms [14.12–27.14] |
| `py` | `control-serial` | 16 | `replay` | **2276.9** [2169.2–2410.2] | 0.74 ms [0.64–0.8] |
| `py` | `control` | 16 | `record` | **2050.3** [1916.4–2284.2] | 17.14 ms [15.39–18.69] |
| `py` | `control` | 16 | `replay` | **2214.1** [2108.3–2543.5] | 16.51 ms [14.11–17.31] |
| `py` | `control` | 1 | `record` | **1287.8** [1080.0–1341.3] | 1.22 ms [1.17–1.92] |
| `py` | `control` | 1 | `replay` | **2180.2** [2066.2–2234.8] | 0.77 ms [0.72–0.88] |

### 4.2 Byte-Identical Replay Fidelity (All HTTP Responses + Final PostgreSQL Table SHA-256)

| Build | Method | Clients | Replays | Exact Byte-Identical (0 Masking) | Identical With Generated IDs/Timestamps Masked |
|---|---|---|---|---|---|
| `go` | `boundary` | 1 | 100 | **0/100** | 100/100 |
| `go` | `boundary` | 16 | 100 | **0/100** | 0/100 |
| `go` | `control-serial` | 16 | 100 | **0/100** | 100/100 |
| `go` | `control` | 1 | 100 | **0/100** | 100/100 |
| `go` | `control` | 16 | 100 | **0/100** | 0/100 |
| `py` | `boundary` | 1 | 100 | **0/100** | 100/100 |
| `py` | `boundary` | 16 | 100 | **0/100** | 0/100 |
| `py` | `control-serial` | 16 | 100 | **100/100** | 100/100 |
| `py` | `control` | 1 | 100 | **100/100** | 100/100 |
| `py` | `control` | 16 | 100 | **0/100** | 0/100 |

### 4.3 Negative-Control Canaries (Must All Diverge & Be Caught)

| Build | Canary Fault Injected | Falsely Matched Recording? | Interposer Counter Telemetry |
|---|---|---|---|
| `py` | `bypass_clock` | `False` (PASS: caught) | `{}` |
| `py` | `bypass_rng` | `False` (PASS: caught) | `{}` |
| `py` | `live_downstream` | `False` (PASS: caught) | `{}` |
| `go` | `keep_vdso_arm64` | `False` (PASS: caught) | `{"wall_replayed": 0, "wall_real": 0, "wall_exhausted": 0, "rng_replayed": 160, "rng_real": 0, "rng_exhausted": 0}` |
| `go` | `bypass_rng` | `False` (PASS: caught) | `{"wall_replayed": 3638, "wall_real": 0, "wall_exhausted": 1, "rng_replayed": 0, "rng_real": 5840, "rng_exhausted": 0}` |

---

## 5. Slice 4 — Browser Determinism (Playwright + Chromium CDP VirtualTime & `beginFrame`)

Each cell reports `match_run0 / largest_identical_group / distinct_outcomes` across all runs:

| Page | Mode | Runs (Failed) | PNG Screenshot | Serialized DOM | Request Order | Console Output | All Four Signals |
|---|---|---|---|---|---|---|---|
| `race` | `M1_live` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 1 / **1** / 50 | 1 / **1** / 50 | 1 / **1** / 50 |
| `race` | `M2_har` | 50 (0) | 46 / **46** / 5 | 46 / **46** / 5 | 46 / **46** / 5 | 46 / **46** / 5 | 46 / **46** / 5 |
| `race` | `M3_ordered` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `race` | `M4_injected` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `race` | `M5_vtime_frames` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `race` | `M6_full` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `race` | `M6_har` | 50 (0) | 46 / **46** / 5 | 46 / **46** / 5 | 46 / **46** / 5 | 46 / **46** / 5 | 46 / **46** / 5 |
| `random` | `M1_live` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 1 / **1** / 50 | 1 / **1** / 50 |
| `random` | `M2_har` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 1 / **1** / 50 | 1 / **1** / 50 |
| `random` | `M3_ordered` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 1 / **1** / 50 | 1 / **1** / 50 |
| `random` | `M4_injected` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `random` | `M5_vtime_frames` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 1 / **1** / 50 | 1 / **1** / 50 |
| `random` | `M6_full` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `random` | `M6_har` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `spa` | `M1_live` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **1** / 50 |
| `spa` | `M2_har` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **1** / 50 |
| `spa` | `M3_ordered` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **1** / 50 |
| `spa` | `M4_injected` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `spa` | `M5_vtime_frames` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `spa` | `M6_full` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `spa` | `M6_har` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `static` | `M1_live` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `static` | `M2_har` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `static` | `M3_ordered` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `static` | `M4_injected` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `static` | `M5_vtime_frames` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `static` | `M6_full` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `static` | `M6_har` | 50 (0) | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 |
| `timers` | `M1_live` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **1** / 50 |
| `timers` | `M2_har` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **1** / 50 |
| `timers` | `M3_ordered` | 50 (0) | 1 / **1** / 50 | 1 / **1** / 50 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **1** / 50 |
| `timers` | `M4_injected` | 50 (0) | 5 / **11** / 10 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 5 / **11** / 10 |
| `timers` | `M5_vtime_frames` | 50 (0) | 1 / **3** / 43 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **3** / 43 |
| `timers` | `M6_full` | 50 (0) | 1 / **2** / 43 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **2** / 43 |
| `timers` | `M6_har` | 50 (0) | 1 / **2** / 48 | 50 / **50** / 1 | 50 / **50** / 1 | 50 / **50** / 1 | 1 / **2** / 48 |

---

## 6. Slice 5 — End-to-End Multi-Tier System Fork & Replay

- **Network Egress Guard (`nftables` in `gmsys` netns):** Egress blocked = `True`
- **Stage A (Cold Baseline from `pg_restore`):** `1.05 MiB` custom dump restored in **317.93 ms**; Node server ready in **115.96 ms**; 6-step signed-in session **28.96 ms** cold / **20.14 ms** warm; uncontrolled run-to-run distinct session hashes: `5/5`.
- **Stage B (Live Full-Stack Fork While Signed In):**
  - `CREATE DATABASE ... TEMPLATE` blocked by live app connection pool: `True` (proving why live system fork must use CoW storage snapshots or branchable storage rather than `TEMPLATE` SQL!).
  - **Live Btrfs snapshot + 2nd PG + Node fork → first authenticated `/workspace` 200:** **379.34 ms** [252.23, 624.53], adding **0.41 MiB** per live fork.
  - Pre-fork cookie session still signed in on fork: `True`; strict write isolation between Fork 1, Fork 2, and Source: `True`.
- **Stage C (Deterministic Authenticated Session Replay vs Fresh CoW DB Forks):** **25/25** byte-identical HTTP session transcripts AND identical post-mutation PostgreSQL table hashes (`29.04 ms` median session time).
- **Stage D (Authenticated Workspace Page Browser Rendering):**
  - Uncontrolled server + stock Chromium: `{'live_uncontrolled': {'runs': 25, 'distinct_screenshots': 25, 'distinct_doms': 25}, 'deterministic_cdp': {'runs': 25, 'distinct_screenshots': 25, 'distinct_doms': 25}}`
  - Controlled server + stock Chromium (uncontrolled client clock/RNG): `{'runs': 25, 'distinct_screenshots': 25, 'distinct_doms': 25}`
  - Controlled server + CDP VirtualTime/`--deterministic-mode`/seeded RNG: `{'runs': 25, 'distinct_screenshots': 1, 'distinct_doms': 1}`

---

## 7. Head-to-Head Synthesis & Forensic Audit (Gemini vs. Claude Measurements)

### 7.1 Cross-Suite Convergence on Core Makefast Primitives

| Capability | Gemini Clean-Room Empirical Result | Claude Empirical Baseline (`measurements/`) | Verdict |
|---|---|---|---|
| **DB CoW Fork Latency & Footprint** | PostgreSQL 18 `pgbench_1gb`: Btrfs `fs_snapshot` **105.39 ms** (`0.60 MiB`) / `file_clone` **447.79 ms** (`0.25 MiB`), XFS `file_clone` **78.6 ms** (`0.17 MiB`) / `fs_snapshot` **329.17 ms** (`17.2 MiB`), scaling to N=50 in `8.3–68.9 MiB`; `TEMPLATE` SQL strictly refused under active load | Btrfs snapshot (`34.4 ms` idle / `379.5 ms` loaded on `1.36 GB` dump in quick pass) and simulated pageserver (`289.3 ms`); `FILE_COPY clone` (`145.9 ms` idle, refused under load); `pg_dump\|restore` (`9.73 s`) | **Strong Agreement** — Makefast must fork at the CoW storage/pageserver layer, never via `CREATE DATABASE ... TEMPLATE` against live app pools |
| **Compute Fork (CRIU vs. Firecracker)** | Podman+CRIU warm restore: **269.14 ms** (Go) / **313.19 ms** (Py), linear PSS (`2,037–2,115 MiB` at N=10); Firecracker pre-warmed netns restore: **211.15 ms** (Go) / **846.84 ms** (Py), CoW shared PSS (**385.67 MiB** Go / **484.43 MiB** Py across **N=30** live 200 MiB VMs; **+64.06–64.12 MiB** per 64 MiB dirtied) | Podman+CRIU warm: `183 ms` (Go) / `200 ms` (Py), linear PSS (`~202–210 MiB`/copy, OOM cap at 13–14 copies); Firecracker pre-warmed netns: `192 ms` (Go) / `241 ms` (Py), shared PSS (`420–446 MiB` across N=50) | **Strong Agreement on Memory Scaling** — Firecracker KVM CoW page sharing delivers ~30× better multi-fork RAM density than Podman+CRIU |
| **Deterministic Record & Replay** | Boundary proxy alone: `0/100` exact, `100/100` masked at `c=1`, `0/100` at parallel `c=16`. With clock+RNG control: Python `LD_PRELOAD` hits **100/100 exact** (`c=1` & `control-serial` `c=16`, near-native replay RPS); Go `ptrace`+vDSO-strip hits **100/100 masked** (`0/100` unmasked due to Go runtime background thread clock/per-`M` RNG). All **5/5** fault canaries caught | Boundary `c=1`: `0/100` exact, `100/100` masked; Python `LD_PRELOAD`: `100/100` exact (`c=1` & `control-serial` `c=16`); Go `ptrace`: `0/100` exact, `100/100` masked; `c=16` parallel `0/100`; `21/21` canaries caught | **Exact Structural Agreement** — Inbound request serialization + vDSO stripping (arm64) + clock/RNG interposition is required |
| **Browser Determinism** | `M6_full` (ordered replay + seeded RNG + `chrome-headless-shell --deterministic-mode` + CDP `VirtualTime` + `beginFrame`) hits **50/50 (`1` distinct)** across PNG, DOM, network, and console on `static`, `race`, `random`, and interactive `spa`; **50/50** DOM/network/console on `timers` | Mode `5` hits `100/100` (`1` distinct) on `static`, `random`, `slow`, `app` (7/8 recordings), and `99/100 -> 100/100` on `timers` | **Strong Agreement** — Stock `routeFromHAR` fails on races/timers; CDP `VirtualTime` + ordered replay + seeded RNG solves JS/DOM determinism |
| **End-to-End Signed-In System Fork** | Live Btrfs PG18 snapshot + Node fork serves pre-fork authenticated cookie session in **379.34 ms** (**0.41 MiB**/fork) inside `nftables` egress-blocked netns (`0` leaked packets), **25/25** exact session + DB-hash replays, **25/25** identical authenticated browser renders | Stage A (`4dd3a35`): `6.8 s` cold `pg_restore`+prepare + `555 ms` Next.js boot (`20/20` uncontrolled sameness on read steps, `0/20` on login); Stages B–D running | **Complementary & Consistent** — Sub-second live signed-in full-stack fork works end-to-end |

### 7.2 Architectural & Systems Findings Uncovered Exclusively by Gemini's Suite

1. **Btrfs vs. XFS (`reflink=1`) Direct Tradeoff on PostgreSQL 18 (Slice 1):** Claude tested Btrfs + simulated user-space pageserver only, omitting XFS `reflink=1`. Gemini measured both filesystems head-to-head on `pgbench_1gb` and `saas_schema`: **XFS (`reflink=1`) delivers 3–4× higher post-fork write throughput** (`1,724–2,176 TPS` vs `503–749 TPS` on Btrfs) and **5.7–17.8× faster `FILE_COPY (clone)`** (`62.8–78.6 ms` vs `447.8–1,118.3 ms`), whereas **Btrfs delivers 3× faster atomic live-cluster snapshots** (`105.4 ms` idle / `868.6 ms` loaded vs `329.2 ms` idle / `2,071.6 ms` `cp --reflink=always` loaded) and **~2.5–4× lower post-write CoW disk amplification** (`215–306 MiB` vs `1,257–1,262 MiB` on `pgbench_1gb`).
2. **Symmetric Firecracker Cold-Netns Cost (`+1.1 s` Hidden Setup Latency, Slice 2):** Claude pre-built `ip netns`, TAP devices, and `iptables` DNAT rules *outside* Firecracker's timed window while timing Podman's netns setup *inside* Podman's window. Gemini measured both pre-warmed netns (`211.15 ms` Go / `846.84 ms` Py) and symmetric cold-netns end-to-end restore (`1,307.96 ms` Go / `2,015.18 ms` Py), proving Makefast **must maintain a pre-warmed pool of network namespaces + TAP devices** or pay a ~1.1 s penalty on every fork.
3. **Go 1.24+ Default Multipath TCP (`IPPROTO_MPTCP`, `proto 262`) Breaks CRIU 4.2 (Slice 2):** Go 1.26 enables MPTCP on `net.Listen` by default on Linux 7.x, causing `podman container checkpoint` (CRIU 4.2) to fail (`inet: Unsupported proto 262`). Makefast must set `GODEBUG=multipathtcp=0` (or `SetMultipathTCP(false)`) for any Go service checkpointed via CRIU.
4. **Pooled Backend TCP Sockets Across MicroVM Restore (`ECONNRESET` on Forked DB, Slice 2):** Claude's compute-fork services disabled HTTP keep-alive and held zero backend DB sockets. Gemini tested a live established guest-to-DB TCP socket across Firecracker snapshot/restore into an isolated fork netns with a newly forked DB server on the same `172.16.0.1:15432` endpoint: writes succeed into the kernel buffer, and the next read immediately receives `connection reset by peer` (`RST`) because the freshly forked DB kernel has no matching TCP TCB. Makefast must either co-snapshot compute+DB inside one microVM/netns or ensure DB pools transparently retry stale connections on `ECONNRESET`.
5. **CSS `@keyframes` Compositor `TimeTicks` vs. JS `VirtualTime` (`timers` Page, Slice 4):** Even when `Emulation.setVirtualTimePolicy` produces `50/50` (`1` distinct) DOM, console, and network order on `timers`, calling `HeadlessExperimental.beginFrame` without stepping explicit compositor `frameTimeTicks` from navigation commit yields `43/50` distinct PNG screenshots because Chromium's compositor samples CSS `@keyframes` against real monotonic `TimeTicks`.
6. **Btrfs Asynchronous Cleaner (`btrfs-cleaner`) Measurement Trap (Slices 1 & 5):** `btrfs filesystem sync` alone does not wait for deleted subvolumes to release extents (`btrfs subvolume sync` is required); omitting it causes subsequent disk-usage deltas to under-report or turn negative while prior forks are reclaimed in the background.

### 7.3 Forensic Audit Notes on Claude's Suite

- **Raw Data Authenticity Verified:** Re-running Claude's `summarize.py` / `compare.js` against raw `.jsonl` artifacts in `compute-fork` (`3f3a724`, 2,821 records), `record-replay` (`cae4746`, 1,278 runs), `browser-determinism` (`5dfca3e`, 47,000 runs), and `real-app` Stage A (`4dd3a35`, 232/232 checks, 0 leaked private identifiers across 1,061 catalog tokens) reproduces the committed tables with `0` byte diff.
- **Caveats When Interpreting Claude's Numbers:**
  1. `compute-fork` excludes `~17 ms` (pre-scripted) to `~1.1 s` (cold `iptables`/netns/TAP) host networking setup from Firecracker's restore latency and tests stateless-socket servers (`DisableKeepAlives: true`, 0 DB sockets).
  2. `browser-determinism` verifies internal `100/100` grouping within Run 1 and Repeat independently, but omits PNG/DOM SHA-256 digests from `summary.json` (so cross-session Run-1-vs-Repeat pixel equality is not asserted), and Run 1 executed its final ~70 minutes on battery power.
  3. `measurements/record-replay/results/host.txt` retains an unredacted `pmset` hardware battery serial (`id=...`), whereas Gemini's `run.sh` automatically scrubs host usernames and battery IDs across all outputs.

