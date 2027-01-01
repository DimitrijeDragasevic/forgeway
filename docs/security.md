# Security & Safety

Forgeway is built so you can test pull requests, experiments, and AI-written code on realistic copies of your app—without putting real customers, passwords, or production servers at risk.

If a required token, sandbox, or verification check is missing, Forgeway stops instead of guessing or skipping it.

![How Forgeway Keeps Your Data and Live App Safe](assets/security-boundaries.svg)

---

## 1. Can Someone Access My Local Server by Accident?

No. Forgeway refuses to start an open network server unless you explicitly configure a token or opt into local-only loopback mode:

- **Web Dashboard (`forgeway ui`):** Requires `--token <secret>` unless you explicitly add `--insecure-no-auth` for local loopback (`127.0.0.1` / `::1`) use; enforces `Host` DNS-rebinding checks, `Origin` and `Sec-Fetch-Site: cross-site` CSRF guards, and JSON content-type checks on API mutations. Requires zero third-party LLM API keys.
- **MCP Server (`forgeway mcp`):** By default runs locally over `stdio` with zero open network ports, confines target paths to the repository workspace (`canonicalize` check rejecting `..` and escaping symlinks), and exposes only **2 focused coding-agent tools** (`verify_change`, `sandbox`) by default (or **12 Verification Oracle tools** with `--oracle-tools`, **6 foundational tools** with `--core-tools`, plus 5 app-only workbench tools with `--ui-apps`). Streamable HTTP mode (`--http <addr>`) refuses to start without `--token <secret>` and enforces exact-port loopback/same-origin `Origin` and `Sec-Fetch-Site: cross-site` CSRF guards.
- **Pinned-DNS SSRF Protection (`fw-protocol::net_guard`):** Fails closed against cloud metadata IPs, private/loopback/ULA/NAT64/6to4/Teredo/zone-ID/userinfo URLs, and DNS rebinding across outbound HTTP, replay, browser, forge, and telemetry helpers.

---

## 2. Can Tests Reach Real Customers or Leak User Data?

No. Every copy Forgeway creates is cut off from the outside world:

- **No internet access:** Direct internet egress is kernel-blocked (`ip netns` + `nftables` on Linux; Seatbelt `(deny default)` + `(deny network*)` on macOS). Replay runs answer recorded calls from disk and block unrecorded calls (`HTTP 599`); standalone forks (`forgeway fork create`) intercept proxy traffic in a local offline stand-in (returning synthetic stand-in responses by default, or `HTTP 599` with `--strict-egress`).
- **Local AWS simulator:** Built-in hidden `forgeway aws-emulator` handles 9 common AWS services locally (`S3`, `SQS`, `DynamoDB`, `STS`, `KMS`, `SecretsManager`, `SSM`, `IAM`, `EventBridge`) so cloud apps run offline.
- **Real user data scrubbed:** When creating database copies (`forgeway fork create` or `forgeway fork subset`), Forgeway replaces personal info with realistic fake values while keeping table links intact (`mask_pii = true` by default).
- **Aurora prefix & tag guardrails:** `forgeway fork aurora-delete` locally refuses any cluster or member instance identifier lacking the `forgeway-fork-` prefix before signing an AWS request.

---

## 3. Can an AI Agent Break My Repo or Steal Keys?

Automated and deep verification runs (`verify --mutate`, `[[verify.suites]]`, `bench auto`, and `forgeway agent`) are boxed in:

- **OS sandbox with no network:** Test, mutation, and suite commands run inside macOS Seatbelt (`(deny default)` + `(deny network*)`), Linux `bubblewrap` (`--clearenv`, `--cap-drop ALL`, strict `--ro-bind` allowlist), or Lima guest `bwrap --unshare-user` with internet access turned off (local benchmark servers allow loopback only), symlink-free regular-file confinement inside Copy-on-Write forks, and host credential folders (`.ssh`, `.aws`, `.kube`, `.gnupg`, `.docker`, `.netrc`, `.gitconfig`, `.cargo/credentials*`, macOS Keychains, and `.forgeway/signing.seed`) blocked from reading.
- **Safe Git:** Git hooks, custom filters, and credential helpers are disabled, and git refs are validated as commit objects with `--end-of-options` so malicious ref names or repos can't inject flags or run hidden scripts during a diff or checkout.
- **Protected branches:** Agents can only write to temporary branches (`forgeway/*`, `fix/*`, `feat/*`) and are blocked from pushing to `main`, `master`, `trunk`, `production`, `prod`, or `HEAD`.
- **Blocked dangerous commands:** Inside `forgeway agent`, a strict executable allowlist blocks shell/interpreter wrappers (`sh`, `bash`, `python`, `node`, `env`, `git`) and destructive CLIs before they start.
- **Symlink-safe IDE wiring:** `forgeway init --agents --hook` confines every written MCP config and hook strictly inside `--root`, refuses symlinks, and preserves existing user-managed `.git/hooks/pre-push` files unless `--force` is passed.

---

## 4. Can a Broken PR Fake a Passing Check?

- **Real results required:** `forgeway verify` (aliases `compare`, `check`) and `forgeway prove` will not approve a change unless real verification checks pass (tests, traffic replay, browser check, invariants, or live SQLite/PostgreSQL `pg_locks` migration check). Non-blocking latency warnings (`review_perf`) are surfaced without faking a crash, while any blocking regression (`blocked_regression`) exits `2` in `forgeway verify` (or `1` in `action.yml`) with concrete failure reasons.
- **Single-statement SQL probe safety:** Live PostgreSQL migration probes execute over the extended protocol with strict timeouts and block `pg_sleep*` probes.
- **Offline cryptographic verification:** Every verification or proof run signs an Ed25519 DSSE (`in-toto` v1) receipt that anyone can verify offline with `forgeway receipt-verify <file-or-receipt-id>`. Operator and MCP tool actions are also written to a signed log (`forgeway audit list` / `forgeway audit verify <file>`).

---

## A Note on Untrusted Fork PRs

Building code or running tests executes files from that branch. For PRs from outside forks, always run Forgeway inside an isolated CI runner that has no production write credentials.
