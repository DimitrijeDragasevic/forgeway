# Getting Started

Get Makefast running on your project in about 5 minutes.

---

## What You Need

- **Rust `1.88+`** to build the `makefast` binary.
- **Node.js `20+`** *(optional)* — only if you want to edit the web dashboard (`ui/`). A prebuilt copy is already inside the binary.
- **OpenTofu or Terraform** *(optional)* — only for `makefast plan`.
- **Chrome or Chromium** *(optional)* — only for screenshot diffs (`browser-prove`).

---

## 1. Build Makefast

```bash
./scripts/cargo-safe.sh build --release -p mf-cli
```

This creates `./target/release/makefast` while keeping CPU and memory usage reasonable on laptops.

---

## 2. Set Up Your Project

Run `init` on any repo. It looks for Dockerfiles, Compose files, and Terraform/OpenTofu folders, asks a few quick questions, and writes a single `makefast.toml` file:

```bash
makefast --root ./my-service init
```

Need it non-interactive (for scripts or CI)? Add `--no-prompt`:

```bash
makefast --root ./my-service --no-prompt init --cloud aws --compose-file docker-compose.yml
```

### Example `makefast.toml`

`init` only writes what it finds. You can add the optional `[fork]`, `[replay]`, or `[browser]` blocks anytime:

```toml
[project]
name = "shop"
default_branch = "main"
cloud = "aws"                    # aws, gcp, or azure (optional)

[iac]                            # Used by `makefast plan`
engine = "opentofu"              # opentofu or terraform
dir = "infra"                    # Folder with your .tf or .tofu files

[approval]
mode = "ask"                     # ask (wait for human), auto (merge if green), or propose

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

# Optional settings (all have safe defaults):

[fork]
backend = "auto"                 # Picks APFS on Mac, or Btrfs / ZFS / XFS on Linux
compute = "auto"                 # auto, process, criu, or firecracker
mask_pii = true                  # Replace real user info with fake data in copies
max_lock_ms = 250                # Flag SQL migrations that lock tables over 250 ms

[replay]
fail_on_5xx_increase = true      # Fail if new code causes more 500 errors
fail_on_schema_break = true      # Fail if response structure breaks
max_added_queries_per_req = 2    # Catch sudden extra SQL queries per request

[browser]
viewport_width = 1280
viewport_height = 720
max_pixel_diff = 0               # Require exact screenshot matches
routes = ["/"]
```

---

## 3. Run Your First Checks

```bash
# Preview infrastructure changes (secrets are hidden automatically)
makefast --root ./my-service plan

# Compare your current branch against main on two private copies
makefast --root ./my-service profile auto

# See running copies, recent test results, and open alerts
makefast --root ./my-service status
```

You can also spin up and clean up a throwaway copy by hand (or clone an AWS Aurora DB / pull a 1% scrubbed subset — see [docs/aws-aurora.md](aws-aurora.md)):

```bash
makefast --root ./my-service fork create pr-42
makefast --root ./my-service fork list
makefast --root ./my-service fork destroy pr-42
```

---

## 4. Open the Web Dashboard

Makefast won't start an open web server by accident. For local use on your own machine, pass `--insecure-no-auth` (or pass `--token <secret>` if you want a password):

```bash
# Local-only dashboard at http://127.0.0.1:8789
makefast --root ./my-service ui --bind 127.0.0.1:8789 --insecure-no-auth

# Or run the full dev setup (live-reloading UI + API + local AWS simulator)
./scripts/dev-start.sh --root ./my-service --with-emulator
./scripts/dev-stop.sh
```

The dashboard works completely offline and centers around your pull requests:

- **Pull Requests** — Pick a PR or branch to see test results, speed diffs, and changed routes.
- **Replay Traces** — Inspect request timelines (like Chrome DevTools), SQL queries, and hot CPU functions to see exactly why something got slower.
- **Sandboxes** — View or delete running copies of your app and database.
- **Review Queue** — Approve PRs and inspect the signed change history.
- **Cloud & Emulator / Alarms / Metrics / Overview** — Local AWS simulator, service alerts, live metrics, and running jobs.

Prefer staying in the terminal? Run `makefast --root ./my-service tui`.

---

## 5. Connect an AI Coding Assistant

Makefast works with **Claude Code**, **Cursor**, and **Codex** over MCP (so your AI assistant can test its own edits on a real copy before asking you to merge).

Add this to your editor's MCP config file:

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

This gives your assistant **18 tools** for creating/deleting copies (`fork_*`), running checks (`plan_score`, `prove_evaluate`, `receipt_verify`, `policy_eval`), profiling speed (`profile_auto_measure`, `ci_optimize_pipeline`), and inspecting alerts or cloud drift.

---

## 6. Add to GitHub Actions

Drop [`action.yml`](../action.yml) into your workflow (or run `makefast ci init --write` to generate a ready-to-use file):

```yaml
- name: Makefast PR Check
  uses: ./
  with:
    rounds: "5"
    warmup-rounds: "1"
    concurrency: "4"
```

Every run returns a `verdict`:
- `ship_ready` — passed.
- `review_perf` — minor slowdown; worth a quick human look.
- `blocked_regression` — broke a check or got noticeably slower; blocks the merge.

---

## Common Questions

- **Why did `makefast ui` ask for `--token`?** Makefast refuses to open an unauthenticated port by default. Add `--insecure-no-auth` when running strictly on `127.0.0.1` on your own laptop, or pass `--token <secret>`.
- **Does it work on macOS and Linux?** Yes. On Mac it uses Apple's fast file cloning (`APFS`). On Linux it uses `Btrfs`, `ZFS`, or `XFS` fast copies. If a drive doesn't support fast copies, Makefast falls back safely and lets you know.
- **Running from outside the project folder?** Put `--root <path>` before the subcommand: `makefast --root ../api status`.
