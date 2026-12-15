# Getting Started (5-Minute Walkthrough)

This guide takes you from zero to running Makefast on your own repo, opening the local web dashboard, connecting your AI coding assistant, and wiring up GitHub Actions.

---

## Prerequisites

- **Rust `1.88+`** to build the `makefast` binary.
- **Node.js `20+`** *(optional)* — only needed if you want to edit or rebuild the React web dashboard (`ui/`). The prebuilt dashboard is already bundled inside the binary.
- **OpenTofu or Terraform** *(optional)* — only needed for `makefast plan`.
- **Chrome or Chromium** *(optional)* — only needed for browser screenshot comparisons (`browser-prove`).

---

## Step 1: Build the Binary

Use `./scripts/cargo-safe.sh` so compilation stays gentle on your laptop's RAM and CPU:

```bash
./scripts/cargo-safe.sh build --release -p mf-cli
```

Your binary is now at `./target/release/makefast`. (You can symlink or copy it onto your `PATH`, or call it directly.)

---

## Step 2: Initialize Your Repository

Point Makefast at any project directory. It scans for Dockerfiles, Compose files, and Terraform/OpenTofu folders, asks a few quick questions, and writes a single `makefast.toml` file (nothing else):

```bash
makefast --root ./my-service init
```

In CI or scripts where you don't want prompts, pass `--no-prompt`:

```bash
makefast --root ./my-service --no-prompt init --cloud aws --compose-file docker-compose.yml
```

### What `makefast.toml` Looks Like

`makefast init` writes only the sections it finds. You can also add optional `[fork]`, `[replay]`, or `[browser]` settings later:

```toml
[project]
name = "shop"
default_branch = "main"
cloud = "aws"                    # aws, gcp, or azure (optional)

[iac]                            # Used by `makefast plan`
engine = "opentofu"              # opentofu or terraform
dir = "infra"                    # Folder containing your .tf / .tofu files

[approval]
mode = "ask"                     # ask (wait for human), auto (merge if checks pass), or propose

[[app.services]]
name = "web"
dockerfile = "Dockerfile"
compose_file = "docker-compose.yml"
compose_service = "web"

[[app.databases]]
name = "postgres"
engine = "postgres"
image = "postgres:16-alpine"
compose_file = "docker-compose.yml"
compose_service = "postgres"

# Optional sections below (all have sensible defaults):

[fork]
backend = "auto"                 # auto detects APFS (macOS), Btrfs, ZFS, or XFS
compute = "auto"                 # auto, process, criu, or firecracker
mask_pii = true                  # Scrub personal user data inside every copy
max_lock_ms = 250                # Flag SQL migrations that lock tables longer than 250 ms

[replay]
fail_on_5xx_increase = true      # Fail if new code returns more server errors
fail_on_schema_break = true      # Fail if response shape breaks
max_added_queries_per_req = 2    # Catch N+1 query regressions

[browser]
viewport_width = 1280
viewport_height = 720
max_pixel_diff = 0               # Require exact screenshot matches
routes = ["/"]
```

For every detection edge case and flag, see [docs/init.md](init.md).

---

## Step 3: Run Your First Checks

```bash
# 1. Preview infrastructure changes (secrets are automatically hidden)
makefast --root ./my-service plan

# 2. Compare your current Git branch against main on two isolated copies
makefast --root ./my-service profile auto

# 3. Check your active copies, recent verdicts, and open alerts
makefast --root ./my-service status
```

Want to manually clone a database or app into a throwaway copy?

```bash
# Create an isolated copy (private data scrubbed, internet cut off)
makefast --root ./my-service fork create pr-42

# See running copies and clean up when finished
makefast --root ./my-service fork list
makefast --root ./my-service fork destroy pr-42
```

---

## Step 4: Open the Built-In Web Dashboard

Makefast refuses to open an unauthenticated web server by accident. For local development on your own machine, either pass a token or explicitly opt into local loopback mode (`--insecure-no-auth`):

```bash
# Option A: Quick local-only dashboard (127.0.0.1 only)
makefast --root ./my-service ui --bind 127.0.0.1:8789 --insecure-no-auth

# Option B: Protected with a token
makefast --root ./my-service ui --bind 127.0.0.1:8789 --token "choose-a-local-secret"

# Option C: Full dev stack (hot-reloading React UI + API + local AWS simulator)
./scripts/dev-start.sh --root ./my-service --with-emulator
./scripts/dev-stop.sh
```

Open `http://127.0.0.1:8789` (or `http://127.0.0.1:5173` when using `dev-start.sh`). The dashboard works completely offline and is organized into 8 views:

| Tab | What you see |
| :--- | :--- |
| **Fork** | Live copies of your app & database, disk usage, and isolation status. |
| **Replay** | Recorded traffic replays, response diffs, and browser screenshot comparisons. |
| **Measure** | Before-vs-after speed, memory, build time, and server sizing recommendations. |
| **Cloud & Emulator** | Local 9-service AWS simulator status and live cloud edge probes. |
| **Overview** | Active jobs, recent runs, and signed proof receipts at a glance. |
| **Alarms** | Active service alerts and auto-reproduced production incidents. |
| **Approvals** | Pull request gate decisions, AI review findings, and human sign-off. |
| **Metrics** | Built-in PromQL query explorer and service latency/error charts. |

Prefer staying in the terminal? Run `makefast --root ./my-service tui`.

---

## Step 5: Connect an AI Coding Assistant (MCP)

Makefast includes a built-in **MCP** (Model Context Protocol) server so tools like **Claude Code**, **Cursor**, or **Codex** can create safe copies, run benchmarks, and verify their own edits before asking you to merge.

Add this to your AI editor's MCP configuration (runs locally over stdio, no open ports):

```json
{
  "mcpServers": {
    "makefast": {
      "command": "/absolute/path/to/makefast",
      "args": ["--root", "/absolute/path/to/your-repo", "mcp"]
    }
  }
}
```

This exposes **18 tools** to your assistant:
- **Copies & Status:** `fork_create`, `fork_list`, `fork_destroy`, `status_snapshot`
- **Checks & Proofs:** `plan_score`, `prove_evaluate`, `receipt_verify`, `policy_eval`, `pr_approve`
- **Speed & CI:** `profile_auto_measure`, `ci_optimize_pipeline`
- **Cloud & Ops:** `drift_detect`, `stack_audit`, `canary_eval`, `alarm_list`, `alarm_ack`, `incident_list`, `changelog_list`

> Running MCP over HTTP (`makefast mcp --http 127.0.0.1:8790`) requires `--token <secret>` or `--oauth-issuer https://...` — it will refuse to start unauthenticated.

---

## Step 6: Gate Pull Requests in GitHub Actions

Add Makefast to `.github/workflows/ci.yml` using [`action.yml`](../action.yml) (or generate a complete workflow automatically with `makefast ci init --write`):

```yaml
- name: Makefast PR Proof Gate
  uses: ./
  with:
    rounds: "5"
    warmup-rounds: "1"
    concurrency: "4"
    optimize-ci: "false"
```

The action outputs:
- `verdict` — `ship_ready` (passed), `review_perf` (minor slowdown, human review advised), or `blocked_regression` (fails the check and blocks merge).
- `profile-id` — ID of the before/after comparison report.
- `receipt-id` and `receipt-verified` — Cryptographic proof receipt ID and verification status.

---

## Quick Troubleshooting

- **`makefast ui` or `makefast serve` refuses to start:** This is intentional fail-closed security. Pass `--token <secret>` (or `--webhook-secret` + `--agent-token` for `serve`), or pass `--insecure-no-auth` when running strictly on `127.0.0.1` for local development.
- **How fast are copies on macOS vs. Linux?** On macOS (`APFS`), Makefast uses instant APFS file clones automatically. On Linux, it uses `Btrfs` snapshots, `ZFS` clones, or `XFS` reflinks. If a folder isn't on a Copy-on-Write filesystem, Makefast falls back safely and tells you.
- **Running from a different folder:** Always pass `--root <path-to-repo>` before the subcommand (for example `makefast --root ../api status`).
