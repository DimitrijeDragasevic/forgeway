# Security & Safety Model

Makefast is designed so that **untrusted pull requests, experiments, and AI coding agents can run against realistic copies of your system without risking real customers, secrets, or production infrastructure.**

Every boundary below fails closed: if a required secret, token, sandbox, or proof check is missing, Makefast refuses to proceed rather than silently continuing.

![Makefast Four-Layer Safety Model](assets/security-boundaries.svg)

---

## 1. Fail-Closed Servers & Authentication

Makefast never exposes an unauthenticated network server by default:

- **Web Dashboard (`makefast ui`):** Requires `--token <secret>` (or `MAKEFAST_UI_TOKEN`) at startup unless you explicitly pass `--insecure-no-auth` for local `127.0.0.1` use. Rejects blank tokens and validates exact loopback origins.
- **Team Control Plane (`makefast serve`):** Requires both `--webhook-secret` and `--agent-token` (unless `--insecure-no-auth` is set). Enforces bearer tokens even on loopback read routes, rejects cross-origin `POST` requests across all routes, and requires `--oidc-issuer` and `--oidc-audience` to be paired together.
- **MCP over HTTP (`makefast mcp --http`):** Refuses to start unless `--token` or an HTTPS `--oauth-issuer` (with live OIDC/JWKS discovery) is configured. Local stdio mode (`makefast mcp`) opens no network port.
- **Remote Build Cache (`makefast reapi-cache`):** Supports `--write-token` (`MAKEFAST_REAPI_WRITE_TOKEN`, redacted in debug logs) and `--read-only-untrusted` so untrusted PRs can read cached artifacts without poisoning the cache for `main`.
- **VPC Workers (`makefast worker`):** Dial *out* over TLS 1.3 to the control plane and verify Ed25519-signed job envelopes before running anything. You never open inbound firewall ports into your private network.

---

## 2. Isolated, Private Copies

Every fork created by Makefast is cut off from the outside world:

- **No internet route:** Outbound requests from a copy cannot reach real external APIs, payment processors, or email providers. Calls are answered from saved recordings, and any unrecorded outbound request is blocked with `HTTP 599`.
- **Built-in local AWS simulator:** `makefast aws-emulator` stands in for 9 core AWS services (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`) so cloud-connected apps run completely offline.
- **Automatic PII scrubbing:** Before tests or agents touch a cloned database, Makefast replaces personal user data with deterministic fake values while preserving primary keys and foreign keys (`[fork].mask_pii = true` by default).
- **Secret redaction in plans:** `makefast plan` hides values OpenTofu/Terraform marks sensitive—and also catches unmarked copies of those secrets—across terminal output, JSON output, and GitHub PR comments (see [docs/plan.md](plan.md)).

---

## 3. Sandboxed Agents & Git Guardrails

When Makefast runs automated code exploration (`profile auto`) or remediation (`agent`):

- **OS-level sandboxing:** Commands run inside macOS Seatbelt (`sandbox-exec`) or Linux `bubblewrap` with **network access completely disabled** and tight file-read restrictions (blocking access to host credentials such as `~/.cargo/credentials`, SSH keys, and cloud profiles).
- **Safe Git operations:** Git runs with hooks, `textconv` filters, credential helpers, and system attributes disabled so a malicious repo cannot execute arbitrary scripts during diffs or checkouts.
- **Protected branches:** Agents can only write to isolated branches (`makefast/*`, `fix/*`, `feat/*`) and are hard-blocked from pushing to `main`, `master`, `trunk`, `production`, or `prod`.
- **Command guardrails:** Shell bypasses attempting to run destructive cloud or infrastructure commands directly are intercepted and blocked before spawn.

---

## 4. Evidence-Gated Proofs & Tamper-Proof Receipts

- **No proof, no pass:** The PR merge gate (`makefast prove`) requires real primary verification evidence (traffic replay, browser visual check, or migration lock proof). Without evidence, it enforces a `High` risk floor instead of letting an unverified change slip through.
- **No signed provenance on failure:** Local CI runs (`makefast run-workflow`) fail closed on unknown external `uses:` actions (rather than silently skipping them) and only sign SLSA v1.0 provenance when the run actually passes.
- **Offline verification:** Every passing gate signs an **Ed25519 DSSE (`in-toto` v1)** receipt that anyone can verify offline with `makefast receipt-verify <receipt.json>`.
- **Audit trail:** Operator actions, webhook events, dashboard clicks, and MCP tool calls are written to a tamper-evident Ed25519-signed log (`makefast audit`).

---

## Handling Untrusted Pull Requests

Because running `makefast plan`, building code, or running a repo's test suite executes code controlled by that branch, **always run untrusted fork PRs in an isolated CI runner that holds no production write credentials**, with `--read-only-untrusted` enabled on your build cache.
