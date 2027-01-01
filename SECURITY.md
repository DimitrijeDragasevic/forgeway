# Security Policy

Forgeway is designed around fail-closed isolation and offline verification. For an overview of its security architecture—authentication defaults, network egress sealing, OS sandboxing, secret redaction, and Ed25519 receipts—see [docs/security.md](docs/security.md).

## Supported Versions

| Version | Supported |
| :--- | :--- |
| `1.x` | Yes |
| `< 1.0` | No |

## Reporting a Vulnerability

Please **do not** report security vulnerabilities through public GitHub issues.

Instead, report them privately using **[GitHub Security Advisories](https://github.com/DimitrijeDragasevic/forgeway/security/advisories/new)** ("Report a vulnerability" under the repository's **Security** tab), or contact the maintainer directly via [dimitrije.sh](https://dimitrije.sh).

Please include:
- A clear description of the vulnerability and affected crate/command.
- Minimal steps to reproduce (or a proof-of-concept).
- Any relevant OS, kernel, filesystem, or Forgeway version details (`forgeway --version` and `forgeway --json doctor`).

You can expect an acknowledgment within **72 hours** and coordinated disclosure once a fix is ready.
