# Slice 2 design: fork

Design for row 2 of [product-plan.md §7](product-plan.md#7-build-order), following [slice-2-tasks.md](slice-2-tasks.md#t2-design-proposal) and grounded in the baseline check ([slice-2-check.md](slice-2-check.md)) and the empirical measurements ([measurements/README.md](../../measurements/README.md)).

**Done when:** `makefast fork` gives a working copy of a running system with its database and data, on a laptop and in a cluster, and calls that leave the copy are answered by stand-ins.

## 1. What describes the running system (Decision 3)

`makefast.toml`'s `[app]` section (`[[app.services]]` and `[[app.databases]]`), written by Slice 1's `makefast init`, is the primary specification of the running system:

- Each `[[app.services]]` and `[[app.databases]]` entry points to a `compose_file` and `compose_service`, a `dockerfile`, or an `image`.
- `makefast fork create` reads `[app]` from `makefast.toml`, parses any referenced `compose_file` for ports, environment variables (`DATABASE_URL`, `PORT`, `HOST`, outbound API URLs), `depends_on`, and database engine/image settings, and resolves the live data directory and service entrypoint from `[fork]` (or flags such as `--source`, `--db-port`, `--service-cmd`, `--service-port`).
- `[fork]` in `makefast.toml` holds fork runtime preferences (`backend`, `compute`, `data_dir`, `standin_rules`, `mask_pii`, `max_lock_ms`) and is written only when the user runs `makefast fork` (never by `makefast init`).
- For Kubernetes cluster forks (`--cluster` / `--namespace <ns>`), the live workloads in the source namespace (`Deployment`, `StatefulSet`, `Service`, `ConfigMap`, `Secret`, `PersistentVolumeClaim`) describe the running system, correlated with `[app]` when present.

## 2. Data fork (Decision 2 — data)

### Empirical basis

Measured on Ubuntu 24.04/26.04 arm64 under Lima on an Apple M4 Max:

| Method | Idle first answer (1 GB / 10 GB) | Under `pgbench -c4 -j4` load | Exclusive disk at fork | Reference |
| :--- | :--- | :--- | :--- | :--- |
| `btrfs subvolume snapshot` | `29.1 ms` / `33.1 ms` (`41.4 ms` in FS bench) | `2.03 s` / `1.04 s` (crash-recovery WAL replay) | `401 KiB` data + `213 KiB` meta | [database-fork](../../measurements/database-fork/README.md#results), [fork-filesystems](../../measurements/fork-filesystems/README.md#results) |
| `zfs snapshot` + `zfs clone` (`8K` / `128K`) | `66.4 ms` / `60.5 ms` (1 GB) | Works on live ZFS snapshot; highest fork write TPS (`4,585.5`) | `852 KiB` (`8K`) / `1,068 KiB` (`128K`) | [fork-filesystems](../../measurements/fork-filesystems/README.md#results) |
| `xfs` reflink (`cp --reflink=always -a`) | `83.3 ms` (1 GB) | `2.94 s` / `4.25 s` on live Btrfs reflink (consistent 15/15) | `1.1 MiB` (note: XFS prealloc adds ~300 MiB until `xfs_spaceman -c "prealloc -s"`) | [database-fork](../../measurements/database-fork/README.md#results), [fork-filesystems](../../measurements/fork-filesystems/README.md#results) |
| `apfs` clone (`/bin/cp -cR`) | Sub-second on macOS APFS (`+344 KiB` on ~181 MiB PGDATA in T1) | Non-atomic across files; requires PostgreSQL backup barrier or WAL recovery | `+344 KiB` on ~181 MiB PGDATA | [slice-2-check.md](slice-2-check.md#subcommands-on-each-machine) |
| `Neon` branch | `226.8 ms` / `213.1 ms` | `316.6 ms` / `331.0 ms` (lowest source TPS impact: `0.815–1.034`) | `118 KiB` local layers | [database-fork](../../measurements/database-fork/README.md#results) |
| PostgreSQL `TEMPLATE` (`WAL_LOG` / `FILE_COPY`) | `66.7 ms`–`1.25 s` (1 GB) | **Refused 5/5** (`SQLSTATE 55006`) whenever source has active sessions | `16 KiB` (clone) / full size (copy) | [database-fork](../../measurements/database-fork/README.md#results), [real-app stage B](../../measurements/real-app/README.md#stage-b-real-profile) |
| `pg_dump` / `pg_restore` | `4.65 s` / `60.65 s` (`9.47 s` on real app) | `5.76 s` / `65.15 s`; source TPS drops to `0.164–0.342` | Full DB size (`1.07 GB` / `10.67 GB`) | [database-fork](../../measurements/database-fork/README.md#results), [real-app stage B](../../measurements/real-app/README.md#stage-b-real-profile) |

`TEMPLATE` copies and `pg_dump`/`pg_restore` are rejected as fork backends: `TEMPLATE` fails unconditionally under active connections, and `pg_dump` copies every byte and exhausts disk at 7–8 forks on a 10 GB database.

### Chosen data methods per platform

1. **Linux (laptop, Linux VM, cluster node):**
   - Detect filesystem type and device of `source` and `target_root` (they must reside on the same CoW-capable mount).
   - Preference order for `auto`: `btrfs subvolume snapshot` (when source is a Btrfs subvolume) -> `zfs snapshot` + `zfs clone` (when source is a ZFS dataset mountpoint) -> `cp --reflink=always -a` (XFS `reflink=1` or non-subvolume Btrfs directory).
   - For non-atomic file-by-file reflink copies against a live PostgreSQL server (when `--source-db-url` or source port is known), bracket the copy with a non-exclusive PostgreSQL backup barrier (`SELECT pg_backup_start('makefast-fork', true)` ... `SELECT * FROM pg_backup_stop(false)`), writing `backup_label` and `tablespace_map` into the forked `PGDATA` so PostgreSQL starts cleanly at a consistent point in time even under concurrent `pgbench` write load. Atomic snapshots (`btrfs subvolume snapshot`, `zfs snapshot`) recover directly from WAL without needing a copy barrier.
   - **No silent fallback:** If the filesystem is `ext4`, `tmpfs`, cross-device (`EXDEV`), or lacks CoW support, `makefast fork create` fails with an error naming the detected filesystem/mount mismatch and what CoW filesystem is required. `HardlinkCopy` is removed from `Auto` and refused by `makefast fork create` unless explicitly invoked via internal non-CoW test/runner callers (`StorageBackendPreference::Copy`).
   - **Clean destruction:** `destroy_fork` stops the forked PostgreSQL daemon (`pg_ctl -m fast`, escalating to SIGTERM/SIGKILL) before deleting storage with the matching backend (`btrfs subvolume delete`, `zfs destroy` of both clone dataset and origin snapshot, or `rm -rf`).
   - **Real physical delta accounting:** Report actual filesystem block usage (`btrfs` / `zfs` / `stat` allocated blocks) instead of scanning both trees in 64 KiB chunks, which misreported live-parent mutations as fork delta in T1.
2. **macOS laptop:**
   - Native host mode: `ApfsClone` (`/bin/cp -cR` on same APFS volume) with PostgreSQL backup barrier under write load, supervised by `PostgresForkDaemon` (`pg_ctl` / `postgres`) on an isolated loopback port.
   - Full Linux parity mode (`--vm` / Lima): runs inside a managed Lima Linux VM with a Btrfs data volume so macOS developers get real Btrfs snapshots, Linux namespaces, `nftables` counters, and CRIU/Firecracker.
3. **Cloud / Managed PostgreSQL (optional explicit backend):**
   - `NeonBranchClient` remains available via `makefast fork neon-branch` (and `delete_branch` teardown support) for Neon-hosted PostgreSQL databases.
4. **Kubernetes cluster:**
   - CSI `VolumeSnapshot` (`snapshot.storage.k8s.io/v1`) -> cloned `PersistentVolumeClaim` (`dataSource: VolumeSnapshot`) on CoW-backed storage classes (or direct PVC CoW clone when supported by the CSI driver). If the cluster's storage class supports neither `VolumeSnapshot` nor CoW PVC cloning, fail loudly naming the missing `VolumeSnapshotClass` or CSI capability rather than falling back to `pg_dump`.

## 3. Compute fork (Decision 2 — compute)

### Empirical basis

| Method | Real-app fork -> signed-in page | Isolated Go/Py bench restore | Copy density in 4 GiB VM | PSS per extra copy (reads) | Exclusive disk | Reference |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **CRIU on filesystem snapshot** | **`214 ms (191–316)`** (`51–68 ms` restore, no source pause) | `183 ms` Go / `200 ms` Py | Stopped at `13–14` copies | `202.4 MiB` Go / `209.8 MiB` Py (`223 MiB` real app) | `0.4 MB` | [compute-fork](../../measurements/compute-fork/README.md#results), [real-app stage B](../../measurements/real-app/README.md#stage-b-real-profile) |
| **Firecracker microVM** (2M hugetlbfs + Uffd) | `803 ms (649–1,106)` (`9–17 ms` load; source pause `417–490 ms`) | `192 ms` Go / `241 ms` Py (`11,615 ms` cold) | Reached **`50/50`** copies | `4.3 MiB` Go / `3.6 MiB` Py (`403 MiB` real app, `592 MiB` reserved bound) | `805.7 MB` | [compute-fork](../../measurements/compute-fork/README.md#results), [real-app stage B](../../measurements/real-app/README.md#stage-b-real-profile) |
| **Firecracker + DB inside VM** (`fc_both`) | `2,085 ms (1,808–2,461)` (keeps live DB connections open) | — | Bounded by `1,770 MiB`/copy reservation | `516 MiB` at page, grows to `1,338–1,414 MiB` hugetlb | `3,261.1 MB` | [real-app stage B](../../measurements/real-app/README.md#stage-b-real-profile) |
| **Cold process start on filesystem snapshot** | `599 ms (582–708)` (`39 ms` DB + `557 ms` server) | `163 ms` Go / `179 ms` Py (Podman) | Memory-bounded (~15–18 copies) | `221.0 MiB` real app | `0.4 MB` | [real-app stage B](../../measurements/real-app/README.md#stage-b-real-profile) |

**Unmeasured engines:** Cloud Hypervisor (`product-plan.md §3.5`) and Apple's Virtualization framework used directly for per-fork guest VMs were **not measured** in `measurements/`. All microVM measurements ran Firecracker nested inside a Lima `vz` Linux VM on Apple silicon with 4 KiB host pages (requiring 2 MiB hugetlbfs + patched Uffd handler for ~16–20× speedup over 4 KiB faults; see [real-app 4 KiB diagnostics](../../measurements/real-app/README.md#the-cost-of-4-kib-pages-under-nesting)).

### Chosen compute methods per platform

1. **Linux laptop / Linux VM (`--compute auto|criu|firecracker|process`):**
   - **CRIU checkpoint/restore (`criu`):** Primary fast-restore path for a live local service PID when `criu` is available (`214 ms` median, `0.4 MB` disk, zero source pause with `--leave-running`). Runs inside the fork's sealed network and mount namespace with `CRIU_PMC_OFF=1` (avoiding CRIU 4.2 `pagemap-cache.c:143` guard-page crash), `GODEBUG=multipathtcp=0` (avoiding CRIU `SO_PROTOCOL=262` MPTCP rejection for Go 1.24+ listeners, [restore-network Part 3](../../measurements/restore-network/README.md#results)), and `io_uring_setup` blocked/disabled for Node/libuv processes.
   - **Firecracker microVM (`firecracker`):** High-density / strong-isolation path when `/dev/kvm` and a microVM snapshot exist (`50/50` copies in 4 GiB, `4.3 MiB/copy` read PSS). Uses prepared network namespaces with pinned permanent guest ARP (`nud permanent`), 2 MiB hugepages + on-demand Uffd when nested, and relative reflinked drive paths.
   - **Isolated process spawn (`process`):** Portable baseline when neither CRIU nor a Firecracker snapshot is configured for a compose/Dockerfile service (`599 ms` median on real app, `0.4 MB` disk). Spawns the real service process inside the fork's sealed network namespace pointed at the forked PostgreSQL instance; DB-backed signed-in sessions (such as `demo_visit` in the sample app) work immediately across the fork.
   - `auto` selects `firecracker` when a snapshot bundle is supplied, `criu` when a live `--source-pid` is provided and `criu check` passes, and `process` otherwise. Explicit `--compute criu` or `--compute firecracker` fails loudly if prerequisites (`criu`, `/dev/kvm`, snapshot files) are missing.
2. **macOS laptop:**
   - **Native host mode (`process` under macOS Seatbelt):** Runs the real service process inside `/usr/bin/sandbox-exec` with outbound network denied except loopback, pointed at the APFS-cloned PostgreSQL daemon and local stand-in servers.
   - **Linux VM mode (Lima `vz`):** Delegates to the Linux engine above inside a Lima VM (with Btrfs `/data`, `ip netns`, `nftables`, CRIU, and nested KVM Firecracker) for full Linux kernel isolation and packet-drop verification.
3. **Kubernetes cluster:**
   - Cloned `Deployment` pods running in the fork namespace `mf-fork-<id>`, wired to the fork's cloned PostgreSQL `Service` and in-namespace egress stand-in `Service`, with `runtimeClassName` configurable for GKE Sandbox (`gvisor` / `kata`) or EKS Nitro / Kata Cloud Hypervisor when present on the cluster (`product-plan.md §4`).

## 4. Handling known limits

1. **Held database connections reset in the copy ([restore-network Part 2](../../measurements/restore-network/README.md#results), [real-app Stage B](../../measurements/real-app/README.md#stage-b-real-profile)):**
   - External-DB forks reset held TCP connections on first query (`5/5` in `restore-network` stale arm and `5/5` in `fc+snap`), whereas one client retry succeeded `5/5` without double-applying writes (`remedy_ok`).
   - **Design:**
     - `mf-fork` runs a lightweight **Fork DB Proxy / Forwarder** (`DbForwarder`) inside each fork so restored processes connect to a stable loopback address (`127.0.0.1:<db_port>`) routed to the fork's own PostgreSQL instance, with `probe_postgres_ready_with_retry` proving DB readiness before exposing the fork.
     - `mf-fork` exposes `connect_with_fork_retry` / `connect_with_fork_retry_async` (tightening `is_stale_post_fork_connection_error` to match real socket reset/closed/EOF errors without matching unrelated strings) AND a fork-level HTTP readiness/retry guard that transparently retries a single stale-connection reset (`5xx` / broken pipe / connection reset before response commit) once when a restored service's pooled DB socket is reset after fork.
2. **Go listeners under CRIU ([restore-network Part 3](../../measurements/restore-network/README.md#results)):**
   - Go 1.24+ defaults to MPTCP (`SO_PROTOCOL=262`), causing CRIU 4.2 to fail `5/5` (`inet: Unsupported proto 262`). `prepare_go_criu_env` injects `GODEBUG=multipathtcp=0` whenever launching services managed for CRIU checkpointing.
3. **Copy counts and load ([compute-fork](../../measurements/compute-fork/README.md#results), [restore-load](../../measurements/restore-load/README.md#results)):**
   - CRIU stops around 13–14 copies per 4 GiB (~202 MiB/copy); Firecracker reaches 50 copies (~4.3 MiB/copy read PSS). Under CPU saturation (4/4 vCPUs busy), restore latency rises from `204 ms` to `453 ms`, whereas up to 2/4 vCPUs busy or 80% memory usage keeps latency at `195–208 ms`.
   - `ForkManager` enforces an optional memory/concurrency admission check and cleans up all partial state on restore failure so failed forks never leak memory, PIDs, or mounts.
4. **Cold vs. prepared network setup ([restore-network Part 1](../../measurements/restore-network/README.md#results)):**
   - Cold Linux netns + veth/tap + nftables setup takes `24.79 ms` (`18.96–34.88 ms`); claiming a pre-built kernel netns slot takes `0.01 ms`.
   - `PreparedNetnsPool` is upgraded from in-memory string bookkeeping to optional real kernel netns slot pre-warming (with `ip netns`, `tap0`, permanent guest ARP `nud permanent`, and `nftables` guard pre-loaded), while supporting cold per-fork creation with full cleanup on destroy.

## 5. Isolation and stand-ins (T5)

### Cutting off the outside

1. **Linux (kernel network namespace + `nftables`):**
   - Every fork runs inside a dedicated network namespace `mf-fork-<id>` with `lo` up only (plus `tap0` `172.16.0.1/30` + permanent ARP `172.16.0.2` for Firecracker), zero default route, and zero veth to the host's external interface.
   - Inside that namespace, Makefast installs `table inet mfbguard` (modeled directly on [measurements/real-app/guest/netns-b.sh](../../measurements/real-app/guest/netns-b.sh)):
     - `input`, `output`, and `forward` chains all have `policy drop`.
     - `output` accepts `oif "lo"` (and `oifname "tap0" ip daddr 172.16.0.2` for Firecracker), then counts every blocked packet in named counter `out_dropped` and drops it.
     - `forward` has zero accept rules.
   - Before starting any forked service or setting `ForkHandle::network_sealed = true`, Makefast verifies the loaded `nftables` ruleset and confirms zero non-loopback routes exist. If sealing fails (e.g., missing privileges, missing `ip` or `nft`, or ruleset verification failure), `fork create` aborts and cleans up without starting the fork.
   - After CRIU restore (`--network-lock iptables`), Makefast re-verifies `table inet mfbguard` so CRIU's iptables lock cannot weaken the guard.
   - To prove isolation on real Linux runs, active probes from inside the fork namespace attempt raw TCP (`1.1.1.1:443`), UDP (`8.8.8.8:53`), and DNS (`example.com`) and verify both that every probe fails AND that `nft list counter inet mfbguard out_dropped` (or host-level `mfguard` per-user drop counters) increments, paired with a positive control probe from outside the fork that succeeds.
2. **macOS native laptop mode (Seatbelt `sandbox-exec`):**
   - Forked service processes launch under `/usr/bin/sandbox-exec` with a Seatbelt profile that denies all `network-outbound` except `localhost:*` (`127.0.0.1` / `::1`) and local Unix sockets.
   - Before marking `network_sealed = true`, Makefast runs a verification probe inside the Seatbelt profile confirming a non-loopback connect fails with `EPERM` while loopback succeeds.
3. **Kubernetes cluster (`NetworkPolicy`):**
   - Fork namespace `mf-fork-<id>` gets a default-deny egress `NetworkPolicy` allowing ONLY traffic to pods inside `mf-fork-<id>` (the forked database and the in-namespace stand-in pod) and cluster DNS only if strictly scoped, or zero external egress (with stand-in reachable by ClusterIP/service name).

### Outbound stand-ins in Slice 2

Recordings and deterministic replay arrive in Slice 4; Slice 2 answers outbound calls with two Makefast stand-ins:

1. **Makefast Egress Stand-In Server (`mf-replay::stub_server`, extended for HTTP forward-proxy + JSONL call logging):**
   - Started inside the fork's isolated network scope (loopback inside the fork netns on Linux, `127.0.0.1:<ephemeral>` on macOS, in-namespace Pod/Service in Kubernetes).
   - Accepts both direct HTTP requests (e.g. `OUTBOUND_API_URL=http://127.0.0.1:<port>`) and HTTP/HTTPS proxy requests (`HTTP_PROXY` / `HTTPS_PROXY`, supporting absolute-URI `GET http://host/path` and `CONNECT host:443` with a per-fork local TLS leaf cert signed by a generated fork CA exported via `NODE_EXTRA_CA_CERTS` / `SSL_CERT_FILE` / `REQUESTS_CA_BUNDLE`).
   - Returns either user-configured stand-in rules (`[fork.standins]` / `--standin-rules`) or a deterministic Slice 2 stand-in JSON response (`HTTP 200`, header `x-makefast-standin: true`, body `{"standin":true,"host":"...","method":"...","path":"..."}`), or strict `HTTP 599` when `--strict-egress` is set.
   - Logs every intercepted outbound call to `<fork_dir>/.makefast/egress-log.jsonl`.
2. **Makefast AWS Emulator (`mf-telemetry::AwsEmulatorServer`):**
   - Started automatically when `project.cloud == Some(CloudProvider::Aws)` or `--with-aws-emulator` is passed, injecting `AWS_ENDPOINT_URL`, dummy credentials, and `AWS_EC2_METADATA_DISABLED=true` into forked services so AWS SDK calls (S3, SQS, DynamoDB, KMS, Secrets Manager, SSM, STS, IAM, EventBridge) succeed locally without reaching AWS.

## 6. Fork in a Kubernetes cluster (T7)

- `makefast fork create <id> --cluster [--kube-context <ctx>] [--namespace <src_ns>]`:
  1. Inspects workloads (`Deployment`, `StatefulSet`, `Service`, `ConfigMap`, `Secret`, `PersistentVolumeClaim`) in `<src_ns>` via `kubectl`.
  2. Creates isolated namespace `mf-fork-<id>` with labels `makefast.io/managed=true`, `makefast.io/fork-id=<id>`, `makefast.io/source-namespace=<src_ns>`.
  3. Clones each database PVC using a Kubernetes `VolumeSnapshot` (`snapshot.storage.k8s.io/v1`) and restores a fork PVC from that snapshot (or CSI PVC-to-PVC CoW clone when configured). Fails with an actionable error naming the missing `VolumeSnapshotClass` if snapshot/clone support is absent.
  4. Copies `ConfigMap`s and `Secret`s into `mf-fork-<id>`, deploys the in-namespace Makefast egress stand-in `Deployment` + `Service` (`makefast-standin`), and clones database + application workloads into `mf-fork-<id>` with `HTTP_PROXY` / `HTTPS_PROXY` / `OUTBOUND_API_URL` pointed at `http://makefast-standin:8080` and `DATABASE_URL` pointed at the fork namespace's own database `Service`.
  5. Applies the default-deny egress `NetworkPolicy` allowing only intra-namespace communication (`podSelector: {}` within `mf-fork-<id>`), and waits for the fork's database, stand-in, and app pods to become `Ready`.
  6. Records cluster fork metadata in `ForkManager` so `makefast fork list` shows live pod readiness and `makefast fork destroy <id>` removes the namespace, PVCs, and `VolumeSnapshot`s cleanly.
- **Local verification:** Tested against a real local `k3s` (or `kind`/`k3d`) cluster running inside the Lima Linux VM with real `kube-router` `NetworkPolicy` enforcement and real CSI `VolumeSnapshot` support (hostpath CSI snapshotter on Btrfs).
- **What local k3s/kind cannot prove about EKS and GKE:** Managed cloud CSI volume snapshotters (AWS EBS CSI / GKE PD CSI), cloud workload identity isolation (IRSA / GKE Workload Identity), and cloud microVM pod sandboxes (EKS Nitro Sandboxes / GKE Sandbox gVisor/Kata `RuntimeClass`). Those require a live cluster smoke check (`makefast fork create smoke --cluster` + `kubectl get volumesnapshot,networkpolicy,pods -n mf-fork-smoke` + outbound curl probe + `makefast fork destroy smoke`).

## 7. Code disposition in `crates/mf-fork/`

| File / symbol | Disposition | Reason |
| :--- | :--- | :--- |
| `crates/mf-protocol/src/fork.rs` (new) | **Add** | Holds new Slice 2 fork config, compute mode, runtime state, stand-in, and cluster fork contract types (re-exported from `crates/mf-protocol/src/lib.rs`). |
| `crates/mf-fork/src/storage.rs` | **Change** | Remove silent `HardlinkCopy` fallback from `Auto`; detect filesystem & device; add real physical block/snapshot delta reporting; fix ZFS destroy (`zfs destroy` clone + snapshot); add `btrfs` reflink support and Linux compile-warning fix. |
| `crates/mf-fork/src/postgres.rs` | **Change** | Add `unix_socket_directories` isolation, `standby.signal` cleanup, and live PostgreSQL `pg_backup_start`/`pg_backup_stop` barrier helper for non-atomic reflink/APFS clones under write load. |
| `crates/mf-fork/src/live_db.rs` | **Change** | Wire `PostgresForkDaemon` into real fork lifecycle (`start`, readiness wait via `probe_postgres_ready_with_retry`, `stop` on destroy); tighten `is_stale_post_fork_connection_error`; keep `mask_sqlite_databases_in_fork`, `fork_object_storage_dir`, and `NeonBranchClient` (add CLI destroy wiring or keep as explicit managed-DB helper). |
| `crates/mf-fork/src/isolation.rs` (new) | **Add** | Real Linux `ip netns` + `nftables` (`table inet mfbguard` + `out_dropped` counter) sealing and verification; macOS Seatbelt (`sandbox-exec`) loopback-only sealing and verification; fail-closed gate so `network_sealed` is `true` only after verification succeeds. |
| `crates/mf-fork/src/standin.rs` (new) | **Add** | Fork-scoped HTTP/HTTPS stand-in forward proxy & origin server (with generated local CA for HTTPS `CONNECT`, configurable rules, strict `599` mode, and JSONL call log) plus live lifecycle handle. |
| `crates/mf-fork/src/compute.rs` (new) | **Add** | Unified compute fork runner (`process`, `criu`, `firecracker`) + local `DbForwarder` + single-retry stale-connection HTTP guard + process-group supervision and full rollback on failure. |
| `crates/mf-fork/src/cluster.rs` (new) | **Add** | Real Kubernetes cluster fork driver (`VolumeSnapshot` PVC clone, namespace cloning, in-namespace stand-in deployment, default-deny egress `NetworkPolicy`, live readiness polling, and full destroy). |
| `crates/mf-fork/src/microvm.rs` | **Change** | Keep `FirecrackerDriver`, `CriuCheckpointDriver`, `prepare_go_criu_env`, and `LimaVmDriver`; upgrade `PreparedNetnsPool` to back slots with real kernel netns/TAP/permanent-ARP lifecycle on Linux (or explicitly mark dry-run/test mode); keep `CloudHypervisorDriver` marked experimental/unmeasured. |
| `crates/mf-fork/src/manager.rs` | **Change** | Stop hardcoding `network_sealed: true` and fake `linux_namespaces`; supervise real DB, compute, stand-in, and isolation handles with PID/process-group tracking, live state probing in `list_forks`, rollback on error, and full teardown in `destroy_fork`. |
| `crates/mf-fork/src/masker.rs` | **Keep unchanged** | Per Decision 1, keep current `mask_pii` behaviour without extending it until personal-data policy is settled. |
| `crates/mf-cli/src/fork_cmd.rs` (new) | **Add** | Extract `Commands::Fork` handling out of `crates/mf-cli/src/main.rs` (leaving a one-line call); wire `[app]` + compose parsing, `[fork]` config, laptop & cluster `create`/`list`/`destroy`, and `standin-server` helper. Keep `firecracker-restore` and `neon-branch` as explicit low-level subcommands. |

## 8. Decisions and open questions

1. **Personal data in forks (Decision 1 — still open):** Keep current `mask_pii` behaviour (`true` by default, `--no-mask` opt-out, text/SQLite files only) without extending to live PostgreSQL binary pages until the owner settles production-access-control vs. fork-time masking (`product-plan.md §8`).
2. **Compute & data defaults (Decision 2 — adopted above for Slice 2 implementation):**
   - Data: Btrfs snapshot -> ZFS clone -> XFS/Btrfs reflink (with PostgreSQL backup barrier under load) on Linux; APFS clone (with backup barrier) on macOS; CSI `VolumeSnapshot` in Kubernetes; never silent full copy or hardlinks.
   - Compute: CRIU / Firecracker / isolated process on Linux (and macOS via Lima VM); Seatbelt-sealed process on native macOS; isolated namespace pods with `NetworkPolicy` in Kubernetes.
3. **System description (Decision 3 — adopted above for Slice 2 implementation):** Read `[app]` (`[[app.services]]` + `[[app.databases]]`) and referenced `compose_file`s from `makefast.toml` on laptops, and live namespace workloads in Kubernetes; write `[fork]` only when first needed.
