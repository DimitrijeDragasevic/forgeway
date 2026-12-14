# Benchmarks & Real Limits

Every number here comes from real, repeatable test runs stored in [`measurements/`](../measurements/README.md). Nothing is simulated or rounded up.

> **How these were measured:** All tests ran on an Apple M4 Max running Linux inside a virtual machine (4 virtual CPUs, 4 GB RAM). Numbers are medians (middle value of repeated runs) with `[min–max]` ranges. Your numbers will vary by machine, but the speedups show how the methods compare.

---

## 1. How Fast Is Cloning a Database or Live App?

Normally, creating a test database means exporting a backup and restoring it (`pg_dump | pg_restore`). Makefast uses your filesystem's built-in snapshot feature instead, which only copies data when something changes.

![How Long It Takes to Clone a Database or Live App](assets/benchmark-fork-latency.svg)

### What this means in practice
- **10 GB database:** Restoring a backup takes **60.7 seconds**. A disk snapshot takes **33 milliseconds** — faster than blinking (**1,832× faster**).
- **While real traffic is hitting the database:** Postgres refuses its built-in `CREATE DATABASE ... TEMPLATE` command every time (`5/5`) when users are connected. Disk snapshots (`0.6–2.0 s`) and Neon branches (`~320 ms`) still work cleanly.
- **Full live web app (Next.js + Postgres):** Cloning both the running server and its database takes **214 ms** (resuming the paused app) or **599 ms** (fresh app start), compared to **10.1 seconds** from a backup.
- **Disk space:** Each copy uses only **0.4 MB** of extra disk instead of **1.2 GB**. Every copy (`195/195`) kept users logged in, and changes in one copy never leaked into another (`65/65`).

---

## 2. How Many Copies Fit on One Machine?

![How Many Copies Fit on One Machine](assets/benchmark-cow-filesystems.svg)

### Comparing disk types (cloning a 1 GB database)

| Disk / Filesystem | Clone time | Extra disk at start | Write speed on clone vs. original |
| :--- | :--- | :--- | :--- |
| **Btrfs snapshot** | **41 ms** `[35–46]` | `0.6 MB` | `3,630` vs `5,370` writes/sec |
| **ZFS clone (128 KB blocks)** | **61 ms** `[58–75]` | `1.0 MB` | `3,785` vs `4,854` writes/sec |
| **ZFS clone (8 KB blocks)** | **66 ms** `[62–71]` | `0.8 MB` | `4,586` vs `6,184` writes/sec |
| **XFS fast file copy** | **83 ms** `[74–92]` | `1.1 MB` | `3,511` vs `5,527` writes/sec |
| **Btrfs fast file copy** | **305 ms** `[271–325]` | `1.0 MB` | `4,009` vs `6,568` writes/sec |

*Good to know:* Because shared disk blocks have to be split when written to, raw write speed on a clone is **22%–39% lower** than on a non-cloned disk. Makefast always compares old vs. new code on identical clones so that difference cancels out.

### Memory & startup trade-offs
- **Pausing a container (`CRIU`) vs. Micro-VMs (`Firecracker`):** Resuming a container is fastest for a single copy (`214 ms`), but each copy uses **202 MB** of RAM, so a 4 GB machine fills up at **13–14 copies**. Resuming a Firecracker micro-VM takes **192 ms** (vs. **11.6 s** cold boot), uses only **4.3 MB** of extra RAM per copy, and fits **50+ copies** on the same machine.
- **Pre-built private networks:** Setting up a fresh isolated network takes **25 ms**. Grabbing a pre-built one from Makefast's ready pool takes **0.01 ms**.
- **Under heavy CPU load:** Micro-VM resume stays around **200 ms** until the machine is completely saturated (all 4 CPUs busy), where it rises to **453 ms** ([raw report](../measurements/restore-load/README.md)).

---

## 3. How Repeatable Are Replayed Tests?

![Test Repeatability: What Matches 100% of the Time](assets/benchmark-determinism.svg)

### What repeats 100% identically
- **Browser screenshots (`100/100`):** In normal Chrome, real web pages only produce identical screenshots **7%–23%** of the time (timers, fonts, animations, and random IDs shift slightly). When Makefast freezes the browser clock and randomness, stock headless Chrome produces **100% identical** screenshots, page HTML, request order, and console output across all `16/16` real-app test groups.
- **Single-user API replay (`100/100`):** Replaying recorded requests one at a time produces byte-for-byte identical API responses and database state every single time.
- **Real multi-step user sessions:** Replaying a 6-step Next.js login-and-browse session against a fresh database copy with a frozen clock matched **50/60** responses with **0** unexplained differences. Without a frozen clock—or without a real database copy—matches dropped to **0/60**.

### Honest limits (where things still vary)
- **Many users at once:** When 16 users hit an app at the exact same time, requests finish in slightly different orders (`0/100` byte-identical). For parallel load tests, Makefast checks that the **final database contents match** instead of expecting identical ordering.
- **Recording slows apps down:** Recording traffic drops throughput by about **41%** (`2,602 → 1,531 req/s` in Python; `17.4k → 10.2k req/s` in Go). That is why Makefast runs speed benchmarks separately with recording turned off.
- **Open database connections:** When you clone a live running app, any already-open connection to an external database drops and needs one automatic retry (which Makefast handles).

---

## Raw Measurement Reports

Want to verify the exact scripts, hardware logs, and CSV data? Every slice is committed in the repo:

- [Database cloning (backup vs. template vs. snapshot vs. Neon)](../measurements/database-fork/README.md)
- [Disk/filesystem comparison (Btrfs, ZFS, XFS)](../measurements/fork-filesystems/README.md)
- [App resume vs. fresh boot (CRIU & Firecracker)](../measurements/compute-fork/README.md)
- [Network pooling & open database connections](../measurements/restore-network/README.md)
- [Resume speed under heavy CPU/memory load](../measurements/restore-load/README.md)
- [Traffic recording, replay & parallel load limits](../measurements/record-replay/README.md) · [concurrency deep dive](../measurements/replay-concurrency/README.md)
- [Browser & animation repeatability](../measurements/browser-determinism/README.md) · [animations](../measurements/browser-animation/README.md)
- [Full real-world Next.js + Postgres app (Stages A–D)](../measurements/real-app/README.md)
