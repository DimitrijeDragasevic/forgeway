# Security & Safety

Forgeway is built so you can test pull requests, experiments, and AI-written code on realistic copies of your app—without putting real customers, passwords, or production servers at risk.

If a required token, sandbox, or test check is missing, Forgeway stops instead of guessing or skipping it.

![How Forgeway Keeps Your Data and Live App Safe](assets/security-boundaries.svg)

---

## 1. Can Someone Access My Local Server by Accident?

No. Forgeway refuses to start an open network server unless you explicitly configure a password/token or opt into local-only mode:

- **Web Dashboard (`forgeway ui`):** Needs `--token <secret>` unless you explicitly add `--insecure-no-auth` for local `127.0.0.1` use. Requires zero third-party LLM API keys.
- **Team Server (`forgeway platform serve`):** Needs both `--webhook-secret` and `--agent-token` (unless `--insecure-no-auth` is set), checks Bearer/OIDC tokens on every API, mutation, and worker route (with HMAC `X-Hub-Signature-256` on GitHub webhooks, and public metadata endpoints `/healthz`, `/readyz`, `/openapi.json`, `/api/push/vapid-public-key`), and blocks cross-origin browser requests.
- **Verification Oracle MCP Server (`forgeway mcp`):** By default runs locally over stdio with no open network port, confines target paths to the repository workspace, and exposes only the **12 deterministic verification tools** (`fork_create`, `fork_list`, `fork_destroy`, `compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`, `verify_diff_mutations`, `receipt_verify`, `status_snapshot`)—rejecting enterprise ops tools (`alarm_*`, `drift_detect`, `canary_eval`, `policy_eval`, etc.) unless `--platform-tools` is explicitly passed (25 tools total). HTTP mode (`--http`) refuses to start without `--token` or an HTTPS OAuth login provider.
- **Shared Build Cache (`forgeway platform reapi-cache`):** Supports `--write-token` and `--read-only-untrusted` so untrusted PRs can read from the cache without overwriting files used by `main`.
- **Private Cloud Workers (`forgeway platform worker`):** Connect *out* to the team server over TLS and verify signed job instructions before running—no inbound firewall ports needed.

---

## 2. Can Tests Reach Real Customers or Leak User Data?

No. Every copy Forgeway creates is cut off from the outside world:

- **No internet access:** Copies cannot call real payment APIs, email providers, or external websites. Recorded calls are answered from disk; anything unrecorded is blocked (`HTTP 599`).
- **Local AWS simulator:** Built-in `forgeway platform aws-emulator` handles 9 common AWS services locally (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`) so cloud apps run offline.
- **Real user data scrubbed:** Before tests touch a database copy, Forgeway replaces personal info with realistic fake values while keeping table links intact (`mask_pii = true` by default).
- **Secrets hidden in plans:** `forgeway plan` strips sensitive values—and copies of those values—from terminal output, JSON, and PR comments (see [docs/plan.md](plan.md)).

---

## 3. Can an AI Agent Break My Repo or Steal Keys?

Automated and deep verification runs (`compare --mutate`, `[[verify.suites]]`, `profile auto`, and `platform agent`) are boxed in:

- **OS sandbox with no network:** Commands run inside macOS Seatbelt or Linux `bubblewrap` with internet access turned off, symlink-free regular-file confinement inside Copy-on-Write forks, and host credential folders (SSH keys, `~/.cargo/credentials`, cloud profiles) blocked from reading.
- **Safe Git:** Git hooks, custom filters, and credential helpers are disabled, and git refs are validated as commit objects with `--end-of-options` so malicious ref names or repos can't inject flags or run hidden scripts during a diff or checkout.
- **Protected branches:** Agents can only write to temporary branches (`forgeway/*`, `fix/*`, `feat/*`) and are blocked from pushing to `main`, `master`, `trunk`, `production`, or `prod`.
- **Blocked dangerous commands:** Attempts to invoke destructive cloud or infrastructure commands through a shell are blocked before they start.

---

## 4. Can a Broken PR Fake a Passing Check?

- **Real results required:** `forgeway compare` and `forgeway prove` will not approve a change unless real verification checks pass (tests, traffic replay, browser check, or live SQLite/PostgreSQL `pg_locks` migration check). Non-blocking latency warnings (`review_perf`) are surfaced without falsely faking a pass or crash, while any blocking regression (`blocked_regression`) exits `2` in `forgeway compare` (or `1` in `action.yml`) with concrete failure reasons.
- **No stamps on failure:** Local workflow runs (`forgeway platform run-workflow`) stop on unknown third-party actions instead of silently skipping them, and never create a signed build proof when a step fails.
- **Offline verification:** Every comparison or proof run signs a receipt (`Ed25519`) that anyone can verify offline with `forgeway platform receipt-verify <file>`. Operator and MCP tool actions are also written to a signed log (`forgeway platform audit`).

---

## A Note on Untrusted Fork PRs

Building code, running tests, or running `forgeway plan` executes files from that branch. For PRs from outside forks, always run Forgeway inside an isolated CI runner that has no production write credentials.
