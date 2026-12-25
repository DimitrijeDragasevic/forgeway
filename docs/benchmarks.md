# Benchmarks & Real Limits

Every number on this page comes from real, repeatable test runs saved in [`measurements/`](../measurements/README.md). Nothing is mocked or estimated.

> **Test setup:** All tests ran on an Apple M4 Max running Linux inside a virtual machine (4 CPUs, 4 GB RAM). Numbers are medians (the middle value across repeated runs) with `[min–max]` ranges. Exact times vary by machine, but the ratios show how the approaches compare.

---

## 1. Copying a Database or Live App

Normally, setting up a test database means exporting a backup and restoring it (`pg_dump | pg_restore`). Forgeway uses your disk's snapshot feature instead, which shares untouched blocks and only writes what changes.

![How Long It Takes to Copy a Database or Live App](assets/benchmark-fork-latency.svg)

### Key takeaways
- **10 GB database:** Restoring a backup takes **60.7 seconds**. A disk snapshot takes **33 milliseconds** — faster than blinking (**1,832× faster**).
- **While users are actively writing to the database:** Postgres refuses its built-in `CREATE DATABASE ... TEMPLATE` command every time (`5/5`) when connections are open. Disk snapshots (`0.6–2.0 s`) and Neon branches (`~320 ms`) still succeed cleanly.
- **Full live web app (Next.js + Postgres):** Copying both the running server and its database takes **214 ms** (resuming the paused app) or **599 ms** (fresh start), vs. **10.1 seconds** from a backup.
- **Disk space:** Each copy uses just **0.4 MB** of extra disk instead of **1.2 GB**. Every copy (`195/195`) kept users logged in, and writes in one copy never leaked to another (`65/65`).

---

## 2. How Many Copies Fit on One Machine?

![How Many Copies Fit on One Machine](assets/benchmark-cow-filesystems.svg)

### Disk type comparison (copying a 1 GB database)

| Disk type | Copy time | Extra disk at start | Write speed (copy vs. original) |
| :--- | :--- | :--- | :--- |
| **Btrfs snapshot** | **41 ms** `[35–46]` | `0.6 MB` | `3,630` vs `5,370` writes/sec |
| **ZFS clone (128 KB blocks)** | **61 ms** `[58–75]` | `1.0 MB` | `3,785` vs `4,854` writes/sec |
| **ZFS clone (8 KB blocks)** | **66 ms** `[62–71]` | `0.8 MB` | `4,586` vs `6,184` writes/sec |
| **XFS fast file copy** | **83 ms** `[74–92]` | `1.1 MB` | `3,511` vs `5,527` writes/sec |
| **Btrfs fast file copy** | **305 ms** `[271–325]` | `1.0 MB` | `4,009` vs `6,568` writes/sec |

*Good to know:* Writing to a snapshot disk is **22%–39% slower** than writing to a plain disk because shared blocks split on first write. Forgeway always compares old and new code on identical copies so that difference cancels out.

### Memory & startup trade-offs
- **Pausing a container (`CRIU`) vs. Small VMs (`Firecracker`):** Resuming a container is fastest for one copy (`214 ms`), but uses **202 MB** of RAM per copy and caps at **13–14 copies** in a 4 GB VM. Resuming a small Firecracker VM takes **192 ms** (vs. **11.6 s** fresh boot), uses only **4.3 MB** of extra RAM per copy, and fits **50+ copies** on the same machine.
- **Ready-made private networks:** Creating a brand-new isolated network takes **25 ms**. Grabbing a pre-built one from Forgeway's ready pool takes **0.01 ms**.
- **Under heavy CPU load:** VM resume stays around **200 ms** until all 4 CPUs are 100% busy, where it rises to **453 ms** ([raw report](../measurements/restore-load/README.md)).

---

## 3. How Repeatable Are Replayed Tests?

![Test Repeatability: What Matches 100% of the Time](assets/benchmark-determinism.svg)

### What matches 100% of the time
- **Browser screenshots (`100/100`):** In normal Chrome, real web pages only produce identical screenshots **7%–23%** of the time. With Forgeway's frozen clock and fixed randomness, stock headless Chrome produces **100% identical** screenshots, page HTML, request order, and console logs across all `16/16` real-app tests.
- **One-at-a-time API replay (`100/100`):** Replaying recorded requests one by one produces byte-for-byte identical responses and database rows every time.
- **Real user sessions:** Replaying a 6-step Next.js login-and-browse session against a fresh database copy with a frozen clock matched **50/60** responses with **0** unexplained diffs. Without a frozen clock—or without a real database copy—matches dropped to **0/60**.

### Honest limits (where results still vary)
- **Many users at once:** When 16 users hit an app simultaneously, requests finish in slightly different orders (`0/100` byte-identical). For parallel tests, Forgeway checks that the **final database rows match** instead of expecting identical ordering.
- **Recording slows apps down:** Recording traffic cuts throughput by about **41%** (`2,602 → 1,531 req/s` in Python; `17.4k → 10.2k req/s` in Go). That is why Forgeway runs speed benchmarks separately with recording off.
- **Open database connections:** When cloning a live app, any open connection to an external database resets and needs one automatic retry (handled by Forgeway).

---

## Raw Measurement Files

Every script, log, and CSV behind these charts lives in `measurements/`:

- [Database copies (backup, template, snapshot, Neon)](../measurements/database-fork/README.md)
- [Disk types (Btrfs, ZFS, XFS)](../measurements/fork-filesystems/README.md)
- [App resume vs. fresh boot (CRIU & Firecracker)](../measurements/compute-fork/README.md)
- [Network pooling & open database connections](../measurements/restore-network/README.md)
- [Resume speed under heavy CPU/RAM load](../measurements/restore-load/README.md)
- [Traffic recording, replay & parallel load limits](../measurements/record-replay/README.md) · [concurrency report](../measurements/replay-concurrency/README.md)
- [Browser & animation repeatability](../measurements/browser-determinism/README.md) · [animations](../measurements/browser-animation/README.md)
- [Full real-world Next.js + Postgres app (Stages A–D)](../measurements/real-app/README.md)
