# Benchmarks & Real Limits

Every number on this page comes from real, repeatable test runs saved in [`measurements/`](../measurements/README.md). Nothing is mocked or estimated.

> **Test setup:** All tests ran on an Apple M4 Max running Linux inside a virtual machine with 4 CPUs (**4 GiB RAM** for microbenchmarks, **8 GiB** for `real-app` Stages A/C/D, and **12 GiB** for `real-app` Stage B). Numbers are medians (the middle value across repeated runs) with `[min–max]` ranges. Exact times vary by machine, but the ratios show how the approaches compare.

---

## 1. Copying a Database or Live App

Normally, setting up a test database means running a SQL dump restore (`pg_dump / pg_restore`). Forgeway uses your disk's snapshot feature instead, which shares untouched blocks and only writes what changes.

![How Long It Takes to Copy a Database or Live App](assets/benchmark-fork-latency.svg)

### Key takeaways
- **10 GB database:** Running a `pg_dump / pg_restore` database dump restore takes **60.7 seconds**. A Btrfs disk snapshot takes **33 milliseconds** — faster than blinking (**1,832× faster**).
- **While users are actively writing to the database:** Postgres refuses its built-in `CREATE DATABASE ... TEMPLATE` command every time (`5/5` per strategy per subject) when connections are open. Disk snapshots (`0.6–2.0 s`) and Neon branches (`~320–330 ms`) still succeed cleanly.
- **Full live web app (Next.js + Postgres, `real-app` Stage B):** Copying both the running server and its database takes **214 ms** `[191–316]` with CRIU + snapshot (`0.4 MB` extra disk, `201–262 MiB` RAM across container/CRIU methods; `223.1 MiB` on CRIU + snapshot) or **599 ms** `[582–708]` with a fresh process start on a snapshot (`0.4 MB` extra disk), vs. **10.1 seconds** (`1.2 GB` disk) with `pg_dump / pg_restore`. Firecracker + snapshot on the same full app took **803 ms** `[649–1,106]` (`387–408 MiB` PSS+hugetlb at page load / `592 MiB` pool-reserved per live copy, `806–883 MB` disk). Every copy (`195/195`) kept users logged in, and writes in one copy never leaked to another (`65/65`).

---

## 2. How Many Copies Fit on One Machine?

![How Many Copies Fit on One Machine](assets/benchmark-cow-filesystems.svg)

### Disk type comparison (copying a 1 GB database)

| Disk type | Copy time | Extra disk at start | Write speed (copy vs. original) |
| :--- | :--- | :--- | :--- |
| **Btrfs snapshot** | **41 ms** `[35–46]` | `0.6 MiB` | `3,630` vs `5,370` writes/sec |
| **ZFS clone (128 KB blocks)** | **61 ms** `[58–75]` | `1.0 MiB` | `3,785` vs `4,854` writes/sec |
| **ZFS clone (8 KB blocks)** | **66 ms** `[62–71]` | `0.8 MiB` | `4,586` vs `6,184` writes/sec |
| **XFS fast file copy** | **83 ms** `[74–92]` | `1.1 MiB` | `3,511` vs `5,527` writes/sec |
| **Btrfs fast file copy** | **305 ms** `[271–325]` | `1.0 MiB` | `4,009` vs `6,568` writes/sec |

*Good to know:* Writing to a snapshot disk is **22%–39% slower** than writing to a plain disk because shared blocks split on first write. Forgeway always compares old and new code on identical copies so that difference cancels out.

### Memory & startup trade-offs (Microbenchmark vs. Real App)

| Workload | Method | Resume / copy latency | Memory per copy | Disk / density notes |
| :--- | :--- | :--- | :--- | :--- |
| **Microbenchmark (`compute-fork`)**<br>200 MiB Go service, nested KVM, 4 GiB VM | **Firecracker resume** | **192 ms** `[161–283]` *(vs. `11.6 s` fresh boot; `241 ms` in Python)* | **`4.3 MiB`** read-only PSS *(writes privatize pages: writing 64 MiB adds `68.4 MiB` PSS/copy)* | **50 copies** fit in 4 GiB VM (measured series cap) |
| **Microbenchmark (`compute-fork`)**<br>200 MiB Go service, 4 GiB VM | **CRIU container resume** | **183 ms** `[174–192]` *(`200 ms` in Python)* | **`202 MiB`** PSS | Caps at **13–14 copies** in 4 GiB VM |
| **Real App (`real-app` Stage B)**<br>Next.js + Postgres, 12 GiB VM | **CRIU + Btrfs snapshot** | **214 ms** `[191–316]` | **`201–262 MiB`** RAM across container/CRIU methods (`223.1 MiB` on CRIU + snap) | **`0.4 MB`** extra disk per copy |
| **Real App (`real-app` Stage B)**<br>Next.js + Postgres, 12 GiB VM | **Firecracker + snapshot** | **803 ms** `[649–1,106]` | **`387–408 MiB`** PSS+hugetlb at page load / **`592 MiB`** pool-reserved | **`806–883 MB`** exclusive disk (`805.7 MB` on snap/reflink, `883.1 MB` on Neon) |

- **Ready-made private networks:** Creating a brand-new isolated network takes **24.8 ms**. Grabbing a pre-built one from Forgeway's ready pool takes **0.013 ms** (**1,957× faster**).
- **Under heavy CPU load:** Microbenchmark VM resume stays around **200 ms** up to 2 busy CPUs, rises to **245 ms** at 3 busy CPUs, and reaches **453 ms** when all 4 VM CPUs are 100% busy ([raw report](../measurements/restore-load/README.md)).

---

## 3. How Repeatable Are Replayed Tests?

![Test Repeatability: What Matches 100% of the Time](assets/benchmark-determinism.svg)

### What matches 100% of the time
- **Browser screenshots (`100/100`):** In normal Chrome, real web pages only produce identical screenshots **7%–23%** of the time. With Forgeway's frozen clock, fixed randomness, and `chrome-headless-shell --deterministic-mode`, screenshots, page HTML, request order, and console logs match **100%** across all `16/16` real-app tests (`100/100` repeated microbenchmark runs).
- **One-at-a-time API replay in Python (`100/100`):** Replaying recorded requests one by one against the Python service produces byte-for-byte identical responses and database rows every time. *(In the multi-threaded Go service, goroutine scheduling still varies unmasked fields—`0/100` unmasked, `100/100` once service-generated timestamps/IDs are masked.)*
- **Real user sessions:** Replaying a 6-step Next.js login-and-browse session against a fresh database copy with a frozen clock matched **50/60** responses with **0** unexplained diffs. Without a frozen clock—or without a real database copy—matches dropped to **0/60**.

### Honest limits (where results still vary)
- **Many users at once:** When 16 users hit an app simultaneously, requests finish in slightly different orders (`0/100` byte-identical). For parallel tests, Forgeway checks that the **final database rows match** instead of expecting identical ordering.
- **Recording slows apps down:** Recording traffic cuts throughput by about **41%** (`2,602 → 1,531 req/s` in 1-client Python; `17.4k → 10.2k req/s` in 16-client Go). That is why Forgeway runs speed benchmarks separately with recording off.
- **Open database connections:** When resuming a live Firecracker VM snapshot with held TCP sockets to an external database, the first attempt resets (`5/5` in `fc + snap`; `0/5` in `criu + snap`) and succeeds on one retry (handled automatically in Forgeway's fork readiness/HTTP/DB helpers).

---

## Raw Measurement Files

Every script, log, and CSV behind these charts lives in `measurements/`:

- [Database copies (`pg_dump / pg_restore`, template, snapshot, Neon)](../measurements/database-fork/README.md)
- [Disk types (Btrfs, ZFS, XFS)](../measurements/fork-filesystems/README.md)
- [App resume vs. fresh boot (CRIU & Firecracker microbenchmark)](../measurements/compute-fork/README.md)
- [Network pooling & open database connections](../measurements/restore-network/README.md)
- [Resume speed under heavy CPU/RAM load](../measurements/restore-load/README.md)
- [Traffic recording, replay & parallel load limits](../measurements/record-replay/README.md) · [concurrency report](../measurements/replay-concurrency/README.md)
- [Browser & animation repeatability](../measurements/browser-determinism/README.md) · [animations](../measurements/browser-animation/README.md)
- [Full real-world Next.js + Postgres app (Stages A–D)](../measurements/real-app/README.md)
