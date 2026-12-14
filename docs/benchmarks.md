# Benchmarks & Empirical Metrics

Every number on this page comes directly from reproducible benchmark runs in [`measurements/`](../measurements/README.md). No numbers are extrapolated or mocked.

> **Test Environment:** All runs executed on a single Apple M4 Max host inside a Lima Linux arm64 VM (`vz`, 4 vCPUs, 4 GiB RAM for microVM/DB slices; Firecracker running nested inside Lima). Timings are medians `[min–max]` for this hardware under the stated conditions, not universal constants.

---

## 1. Database & Full-App Fork Latency

Forking via Copy-on-Write storage and process snapshots replaces multi-second database restores with sub-second forks that use almost no extra disk space.

![Fork Latency: Database and Full Running App](assets/benchmark-fork-latency.svg)

### Key Takeaways
- **10 GB PostgreSQL (idle):** A Btrfs snapshot answers its first query in **33.1 ms** `[31.8–41.2]` vs. **60.65 s** `[59.39–61.36]` for `pg_dump | pg_restore` (**1,832× faster**).
- **Under write load:** PostgreSQL refuses `CREATE DATABASE ... TEMPLATE` every time (`5/5`) when active sessions exist. Btrfs snapshots (`0.62–2.03 s`) and Neon branches (`317–331 ms`) succeed under load and stay point-in-time consistent.
- **Full Running App (Next.js + Postgres 16):** Forking a live, signed-in app takes **214 ms** `[191–316]` with `snap + CRIU` and **599 ms** `[582–708]` with `snap + cold start`, compared to **10,112 ms** `[9,921–10,468]` from a dump (**47× faster**). Every copy (`195/195`) preserved its signed-in session and every write test (`65/65`) stayed isolated inside its fork.
- **Exclusive disk per copy:** `0.4 MB` on snapshot/reflink vs. `78 MB` on Neon and `1.2 GB` on dump.

---

## 2. CoW Filesystems, Compute Density & Network Pooling

![CoW Filesystems, Compute Density and Network Pooling](assets/benchmark-cow-filesystems.svg)

### Storage Backends (1 GB PostgreSQL Fork)

| Backend | First Query (median) | Disk at Fork | Write TPS (fork vs. source) |
| :--- | :--- | :--- | :--- |
| **Btrfs snapshot** | **41.4 ms** `[34.8–46.0]` | `0.6 MiB` | `3,630` vs `5,370` |
| **ZFS clone (`128k`)** | **60.5 ms** `[58.4–75.4]` | `1.0 MiB` | `3,785` vs `4,854` |
| **ZFS clone (`8k`)** | **66.4 ms** `[61.8–70.5]` | `0.8 MiB` | `4,586` vs `6,184` |
| **XFS reflink** | **83.3 ms** `[74.4–91.9]` | `1.1 MiB` | `3,511` vs `5,527` |
| **Btrfs reflink** | **304.9 ms** `[271.1–325.0]` | `1.0 MiB` | `4,009` vs `6,568` |

*Note:* Copy-on-Write storage reduces raw write TPS by **22%–39%** on every backend because modified blocks allocate new extents. Running paired `A-B-B-A` benchmarks on identical CoW topologies cancels this overhead out.

### Compute & Network Trade-Offs
- **CRIU vs. Firecracker:** CRIU restores a single app fastest (`214 ms`), but each extra copy adds **202.4 MiB** and caps out at **13–14 copies** in a 4 GiB VM. Firecracker restores in **192 ms** (vs. **11,615 ms** cold boot), adds only **4.3 MiB** per extra copy, and scales to **50+ copies** in the same VM.
- **Pre-warmed network namespaces:** Creating a fresh `netns` + `tap` + `veth` + `DNAT` rule takes **24.79 ms**; claiming a pre-warmed entry from `PreparedNetnsPool` takes **0.01 ms**.
- **Host load resilience:** Firecracker restore latency stays flat (`195–208 ms`) up to 2/4 busy vCPUs or 80% memory load, rising to **453 ms** when all 4 vCPUs are saturated ([`restore-load`](../measurements/restore-load/README.md)).

---

## 3. Replay & Browser Determinism

![Replay and Browser Determinism Scorecard](assets/benchmark-determinism.svg)

### What Repeats 100% Identically
- **Browser rendering (`100/100`):** Without controls (Mode 1), real Next.js pages only produce identical screenshots in **7–23 of 100** runs. With CDP virtual time, frame control, and injected RNG (Modes 4 & 5), stock headless Chromium produces **100/100** identical screenshots, DOM trees, request orders, and console logs across all `16/16` real-app cells (zero stalls).
- **Single-client backend replay (`100/100`):** Replaying Python traffic with 1 request in flight (`c=1`) produces **100/100** byte-identical HTTP responses and database states.
- **Real Next.js session replay:** Replaying against a fresh fork with clock control yields **50/60** exact responses (and **0** unexplained diffs; the remaining 10 are declared headers/parts on step A). Without clock control or without a real database fork, exact matches drop to **0/60**.

### Honest Limits (Why Makefast Uses Split-Plane)
- **Concurrency:** Multi-client (`c=16`) and Go replays scored **0/100** byte-identical ordering due to goroutine/scheduler interleaving. Makefast therefore validates concurrent runs using **canonical response comparison and multiset DB table equivalence**, not raw byte equality.
- **Recording overhead:** Intercepting traffic reduces throughput (`2,602 → 1,531 rps` on Python `c=1`; `17,385 → 10,168 rps` on Go `c=16`). That is why performance profiling runs on Plane 2 with no recording proxy in the path.
- **Held connections across snapshots:** An open TCP connection to an external database resets inside a restored fork; one automatic retry (or co-snapshotting the DB inside the VM) resolves it cleanly.
- **Go + CRIU:** Checkpoint/restore on Go services requires plain TCP listeners (`GODEBUG=multipathtcp=0`).

---

## Raw Measurement Slices

Every figure above is backed by committed scripts, checks, and raw CSV/JSONL outputs:

| Slice | Raw Report |
| :--- | :--- |
| Database forks (`pg_dump`, `TEMPLATE`, Btrfs, Neon) | [`measurements/database-fork/README.md`](../measurements/database-fork/README.md) |
| CoW filesystems (Btrfs, ZFS, XFS) | [`measurements/fork-filesystems/README.md`](../measurements/fork-filesystems/README.md) |
| Compute restore (Podman + CRIU vs. Firecracker) | [`measurements/compute-fork/README.md`](../measurements/compute-fork/README.md) |
| Network namespace pooling & held DB connections | [`measurements/restore-network/README.md`](../measurements/restore-network/README.md) |
| Restore latency under CPU & memory contention | [`measurements/restore-load/README.md`](../measurements/restore-load/README.md) |
| HTTP record & replay + concurrency limits | [`measurements/record-replay/README.md`](../measurements/record-replay/README.md) · [`replay-concurrency`](../measurements/replay-concurrency/README.md) |
| Browser & animation determinism | [`measurements/browser-determinism/README.md`](../measurements/browser-determinism/README.md) · [`browser-animation`](../measurements/browser-animation/README.md) |
| Full Next.js + Postgres 16 end-to-end (Stages A–D) | [`measurements/real-app/README.md`](../measurements/real-app/README.md) |
