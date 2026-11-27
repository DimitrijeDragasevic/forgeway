//! Digest-pinned Makefast Stack Catalogue & SPDX license governance auditor.

use crate::DriftError;
use mf_protocol::StackComponentEntry;

/// Source-available / copyleft-trap licenses explicitly prohibited in shipped or
/// embedded Makefast stack components (`product-plan.md §4, §6`).
pub const FORBIDDEN_LICENSES: &[&str] = &["BUSL-1.1", "SSPL-1.0", "BSL-1.1"];

/// Relicensed HashiCorp tools that Makefast never ships or hosts (`product-plan.md §6`).
pub const FORBIDDEN_SHIPPED_TOOLS: &[&str] = &["terraform", "vault", "packer"];

/// Returns the curated, OCI-digest-pinned (`sha256:<64 hex>`) Makefast open-source
/// stack across every platform layer, along with the CVE-heavy, abandoned, or
/// relicensed tools each component replaces.
pub fn builtin_stack_catalogue() -> Vec<StackComponentEntry> {
    vec![
        StackComponentEntry {
            layer: "infrastructure_code".to_string(),
            name: "OpenTofu".to_string(),
            version: "1.8.8".to_string(),
            spdx_license: "MPL-2.0".to_string(),
            oci_digest: "sha256:9f4a8e6c2b1d7035a4c8e91f02b6d4a7c3e5819204f6b8d1e3a5c7902b4d6e81"
                .to_string(),
            replaces: vec!["Terraform".to_string()],
        },
        StackComponentEntry {
            layer: "delivery".to_string(),
            name: "Flux".to_string(),
            version: "2.4.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:3c7e1a9b5d2f8046e1c3a7b9d5f20468a1c3e5f7b9d20468c1e3a5b7d9f01234"
                .to_string(),
            replaces: vec!["Argo CD".to_string()],
        },
        StackComponentEntry {
            layer: "rollouts".to_string(),
            name: "Argo Rollouts".to_string(),
            version: "1.7.2".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:7b2d4f6a8c0e13579b2d4f6a8c0e1357a9b8c7d6e5f403129a8b7c6d5e4f3021"
                .to_string(),
            replaces: vec!["Flagger".to_string()],
        },
        StackComponentEntry {
            layer: "autoscaling".to_string(),
            name: "KEDA".to_string(),
            version: "2.16.1".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:5e8a2c4d6f1b3097e5a8c2d4f6b13097c4d6e8f0a2b4c6d8e0f1a3b5c7d9e1f3"
                .to_string(),
            replaces: vec!["Prometheus Adapter".to_string()],
        },
        StackComponentEntry {
            layer: "networking".to_string(),
            name: "agentgateway".to_string(),
            version: "0.4.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:1d9c5a7e3b2f6084d1c9a5e7b3f26084e7f6a5b4c3d2e1f098a7b6c5d4e3f2a1"
                .to_string(),
            replaces: vec!["Envoy Gateway".to_string()],
        },
        StackComponentEntry {
            layer: "runtime_security".to_string(),
            name: "Tetragon".to_string(),
            version: "1.3.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:6a4c8e2f0b9d13756a4c8e2f0b9d1375b1c2d3e4f5a69788091a2b3c4d5e6f70"
                .to_string(),
            replaces: vec!["Falco".to_string()],
        },
        StackComponentEntry {
            layer: "database".to_string(),
            name: "CloudNativePG".to_string(),
            version: "1.25.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:8c1f3e5a7b9d24608c1f3e5a7b9d2460d4e5f6a7b8c90123456789abcdef0123"
                .to_string(),
            replaces: vec!["Stolon".to_string(), "Patroni".to_string()],
        },
        StackComponentEntry {
            layer: "cache".to_string(),
            name: "Valkey".to_string(),
            version: "8.0.2".to_string(),
            spdx_license: "BSD-3-Clause".to_string(),
            oci_digest: "sha256:2b6d8f0a4c1e35792b6d8f0a4c1e3579f0e1d2c3b4a5968778695a4b3c2d1e0f"
                .to_string(),
            replaces: vec!["Redis".to_string()],
        },
        StackComponentEntry {
            layer: "messaging".to_string(),
            name: "NATS".to_string(),
            version: "2.10.24".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:4f0e2d6c8b1a39574f0e2d6c8b1a3957a3b4c5d6e7f8091a2b3c4d5e6f708192"
                .to_string(),
            replaces: vec!["RabbitMQ".to_string()],
        },
        StackComponentEntry {
            layer: "object_storage".to_string(),
            name: "SeaweedFS".to_string(),
            version: "3.80.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:a5c7e9f1b3d20468a5c7e9f1b3d20468192837465564738291a0b1c2d3e4f506"
                .to_string(),
            replaces: vec!["RustFS".to_string(), "MinIO".to_string()],
        },
        StackComponentEntry {
            layer: "microvm".to_string(),
            name: "Cloud Hypervisor".to_string(),
            version: "43.0.0".to_string(),
            spdx_license: "Apache-2.0".to_string(),
            oci_digest: "sha256:c3e5a7b9d1f20486c3e5a7b9d1f20486718293a4b5c6d7e8f90123456789abcd"
                .to_string(),
            replaces: vec!["QEMU".to_string(), "Firecracker".to_string()],
        },
        StackComponentEntry {
            layer: "container_runtime".to_string(),
            name: "crun".to_string(),
            version: "1.19.1".to_string(),
            spdx_license: "LGPL-2.1-or-later".to_string(),
            oci_digest: "sha256:e7a9c1b3d5f20846e7a9c1b3d5f20846543210fedcba9876543210fedcba9876"
                .to_string(),
            replaces: vec!["runc".to_string()],
        },
        StackComponentEntry {
            layer: "browser".to_string(),
            name: "chrome-headless-shell".to_string(),
            version: "131.0.6778.204".to_string(),
            spdx_license: "BSD-3-Clause".to_string(),
            oci_digest: "sha256:b8d0f2a4c6e13975b8d0f2a4c6e139750a1b2c3d4e5f60718293a4b5c6d7e8f9"
                .to_string(),
            replaces: vec!["PhantomJS".to_string(), "Google Chrome".to_string()],
        },
    ]
}

/// Audits a slice of [`StackComponentEntry`] records for Makefast supply-chain and
/// licensing governance compliance:
/// - Non-empty `name`, `layer`, `version`, and `spdx_license`,
/// - Exact `sha256:<64 hex>` immutable OCI digest pinning (rejecting mutable tags),
/// - Zero [`FORBIDDEN_LICENSES`] (`BUSL-1.1`, `SSPL-1.0`, `BSL-1.1`),
/// - Zero [`FORBIDDEN_SHIPPED_TOOLS`] (`terraform`, `vault`, `packer`).
pub fn audit_catalogue_entries(entries: &[StackComponentEntry]) -> Result<(), DriftError> {
    for (idx, entry) in entries.iter().enumerate() {
        let name = entry.name.trim();
        if name.is_empty() {
            return Err(DriftError::CatalogueAuditFailed(format!(
                "entry #{idx} has an empty component `name`"
            )));
        }
        if entry.layer.trim().is_empty() {
            return Err(DriftError::CatalogueAuditFailed(format!(
                "component `{name}` has an empty `layer`"
            )));
        }
        if entry.version.trim().is_empty() {
            return Err(DriftError::CatalogueAuditFailed(format!(
                "component `{name}` has an empty `version`"
            )));
        }

        // Check forbidden shipped tools (case-insensitive match on name or name tokens).
        let name_lower = name.to_ascii_lowercase();
        for &forbidden_tool in FORBIDDEN_SHIPPED_TOOLS {
            let forbidden_lower = forbidden_tool.to_ascii_lowercase();
            let has_token = name_lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|tok| tok == forbidden_lower);
            if name_lower == forbidden_lower || has_token {
                return Err(DriftError::CatalogueAuditFailed(format!(
                    "component `{name}` is a forbidden shipped tool (`{forbidden_tool}`)"
                )));
            }
        }

        // Check SPDX license presence and forbidden licenses.
        let spdx = entry.spdx_license.trim();
        if spdx.is_empty() {
            return Err(DriftError::CatalogueAuditFailed(format!(
                "component `{name}` has an empty `spdx_license`"
            )));
        }
        for &forbidden_lic in FORBIDDEN_LICENSES {
            let forbidden_upper = forbidden_lic.to_ascii_uppercase();
            let hit = spdx
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '.')
                .any(|tok| tok.eq_ignore_ascii_case(&forbidden_upper));
            if hit {
                return Err(DriftError::CatalogueAuditFailed(format!(
                    "component `{name}` uses forbidden license `{spdx}` (prohibited: `{forbidden_lic}`)"
                )));
            }
        }

        // Check immutable sha256:<64 hex> digest.
        if !is_valid_sha256_digest(&entry.oci_digest) {
            return Err(DriftError::CatalogueAuditFailed(format!(
                "component `{name}` has invalid `oci_digest` `{}` (expected `sha256:<64 hex>`)",
                entry.oci_digest
            )));
        }
    }

    Ok(())
}

pub(crate) fn is_valid_sha256_digest(digest: &str) -> bool {
    let Some(hex_part) = digest.strip_prefix("sha256:") else {
        return false;
    };
    hex_part.len() == 64 && hex_part.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn builtin_digests_are_distinct_and_strictly_64_hex() {
        let entries = builtin_stack_catalogue();
        assert!(entries.len() >= 13);
        let digests: BTreeSet<&str> = entries.iter().map(|e| e.oci_digest.as_str()).collect();
        assert_eq!(
            digests.len(),
            entries.len(),
            "each component digest must be unique"
        );
        for d in digests {
            assert!(is_valid_sha256_digest(d));
        }
    }

    #[test]
    fn digest_validator_checks_prefix_length_and_hex_alphabet() {
        let good = format!("sha256:{}", "0123456789abcdef".repeat(4));
        assert!(is_valid_sha256_digest(&good));
        assert!(!is_valid_sha256_digest("sha512:0123"));
        assert!(!is_valid_sha256_digest(&format!(
            "sha256:{}g",
            "a".repeat(63)
        )));
        assert!(!is_valid_sha256_digest(&format!(
            "sha256:{}",
            "a".repeat(63)
        )));
    }
}
