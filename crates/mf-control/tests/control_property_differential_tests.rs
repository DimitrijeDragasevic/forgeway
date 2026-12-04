//! Property-based tests for `mf-control`:
//! - Ed25519 `ClusterJobSigner` envelope tamper detection (bit flips in signature & payload mutations)
//! - `ActionAuditStore` & `SignedActionAuditEntry` tamper detection
//! - `JobQueue` atomic lease uniqueness & retry/reclaim attempt monotonicity

use std::collections::BTreeSet;

use mf_control::{
    verify_action_audit_entry, verify_job_envelope, ActionAuditStore, AuditSurface,
    ClusterJobSigner, ControlError, JobQueue,
};
use mf_gate::ReceiptSigner;
use mf_protocol::{ControlJob, JobKind, JobStatus};
use proptest::prelude::*;
use serde_json::json;

fn arb_job_kind() -> impl Strategy<Value = JobKind> {
    prop_oneof![
        Just(JobKind::PrProof),
        Just(JobKind::MergeGroupProof),
        Just(JobKind::IncidentRepro),
    ]
}

fn arb_audit_surface() -> impl Strategy<Value = AuditSurface> {
    prop_oneof![
        Just(AuditSurface::Cli),
        Just(AuditSurface::Console),
        Just(AuditSurface::ControlPlane),
        Just(AuditSurface::Mcp),
        Just(AuditSurface::Slack),
    ]
}

/// Flips a single bit at `(byte_idx, bit_idx)` inside a hex-encoded byte buffer.
fn flip_bit_in_hex(hex_str: &str, byte_idx: usize, bit_idx: u8) -> String {
    let mut bytes = hex::decode(hex_str).expect("valid hex string");
    let pos = byte_idx % bytes.len();
    bytes[pos] ^= 1u8 << (bit_idx % 8);
    hex::encode(bytes)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn ed25519_cluster_job_envelope_detects_any_signature_or_payload_tampering(
        seed in any::<[u8; 32]>(),
        kind in arb_job_kind(),
        repo in "[a-z]{3,10}/[a-z0-9-]{3,12}",
        pr_number in prop::option::of(1u64..=100_000u64),
        commit_sha in "[0-9a-f]{12,40}",
        payload_tag in "[a-zA-Z0-9_-]{1,24}",
        sig_byte_idx in 0usize..64usize,
        sig_bit_idx in 0u8..8u8,
        payload_field in 0u8..6u8,
    ) {
        let signer = ClusterJobSigner::from_seed_bytes(seed);
        let pubkey_hex = signer.public_key_hex();

        let job = ControlJob {
            job_id: format!("job-{payload_tag}"),
            kind,
            status: JobStatus::Running,
            repo,
            pr_number,
            commit_sha,
            payload_json: json!({ "tag": payload_tag }).to_string(),
            worker_id: Some("vpc-runner-01".to_string()),
            created_at_utc: "2026-11-28T06:00:00Z".to_string(),
            updated_at_utc: "2026-11-28T06:00:01Z".to_string(),
            attempts: 1,
            last_error: None,
        };

        let envelope = signer.sign(job).expect("sign job envelope");
        prop_assert!(verify_job_envelope(&envelope, &pubkey_hex).expect("verify clean envelope"));

        // 1. Flipping ANY single bit in the 64-byte Ed25519 signature MUST fail verification.
        let mut sig_tampered = envelope.clone();
        sig_tampered.signature_hex = flip_bit_in_hex(&envelope.signature_hex, sig_byte_idx, sig_bit_idx);
        prop_assert!(
            !verify_job_envelope(&sig_tampered, &pubkey_hex).expect("verify bit-flipped sig"),
            "signature bit flip at byte {} bit {} was not detected",
            sig_byte_idx,
            sig_bit_idx
        );

        // 2. Mutating ANY bound payload field MUST fail verification.
        let mut payload_tampered = envelope.clone();
        match payload_field {
            0 => payload_tampered.job.payload_json.push(' '),
            1 => payload_tampered.job.commit_sha.push('0'),
            2 => payload_tampered.job.repo.push('x'),
            3 => payload_tampered.job.attempts = payload_tampered.job.attempts.wrapping_add(1),
            4 => payload_tampered.issued_at_utc = "2026-11-28T06:00:09Z".to_string(),
            _ => payload_tampered.job.pr_number = Some(payload_tampered.job.pr_number.unwrap_or(0).wrapping_add(1)),
        }
        prop_assert!(
            !verify_job_envelope(&payload_tampered, &pubkey_hex).expect("verify tampered payload"),
            "payload tampering mode {} was not detected",
            payload_field
        );

        // 3. Verifying with a different keypair MUST fail verification.
        let mut other_seed = seed;
        other_seed[0] ^= 0xFF;
        let other_signer = ClusterJobSigner::from_seed_bytes(other_seed);
        prop_assert!(!verify_job_envelope(&envelope, &other_signer.public_key_hex()).unwrap());
    }

    #[test]
    fn action_audit_store_signed_entries_detect_any_bit_flip_or_payload_mutation(
        seed in any::<[u8; 32]>(),
        surface in arb_audit_surface(),
        actor in "[a-z][a-z0-9@._-]{2,20}",
        action in "[a-z_]{3,18}",
        target in "[a-z0-9/._-]{2,24}",
        allowed in any::<bool>(),
        detail_num in 0u64..=10_000u64,
        sig_byte_idx in 0usize..64usize,
        sig_bit_idx in 0u8..8u8,
        mutate_mode in 0u8..6u8,
    ) {
        let signer = ReceiptSigner::from_seed_bytes(seed);
        let pubkey_hex = signer.public_key_hex();
        let store = ActionAuditStore::open_in_memory().expect("open audit store");

        let recorded = store
            .record_signed_action(
                &signer,
                surface,
                &actor,
                &action,
                &target,
                allowed,
                &json!({ "seq_hint": detail_num }),
            )
            .expect("record signed action");

        // Reloaded entry from SQLite must match and strictly verify.
        let listed = store.list_entries(5).expect("list audit entries");
        prop_assert_eq!(listed.len(), 1);
        prop_assert_eq!(&listed[0], &recorded);
        prop_assert!(verify_action_audit_entry(&listed[0], &pubkey_hex).expect("verify clean audit"));

        // 1. Flipping ANY bit in signature_hex MUST fail verification.
        let mut sig_tampered = listed[0].clone();
        sig_tampered.signature_hex = flip_bit_in_hex(&sig_tampered.signature_hex, sig_byte_idx, sig_bit_idx);
        prop_assert!(!verify_action_audit_entry(&sig_tampered, &pubkey_hex).unwrap());

        // 2. Mutating ANY payload field MUST fail verification.
        let mut payload_tampered = listed[0].clone();
        match mutate_mode {
            0 => payload_tampered.allowed = !payload_tampered.allowed,
            1 => payload_tampered.actor.push('!'),
            2 => payload_tampered.action.push('_'),
            3 => payload_tampered.target.push('x'),
            4 => payload_tampered.detail_json = json!({ "seq_hint": detail_num + 1 }).to_string(),
            _ => payload_tampered.payload_sha256 = flip_bit_in_hex(&payload_tampered.payload_sha256, 0, 0),
        }
        prop_assert!(
            !verify_action_audit_entry(&payload_tampered, &pubkey_hex).unwrap(),
            "audit payload tampering mode {} was not detected",
            mutate_mode
        );
    }

    #[test]
    fn job_queue_atomic_lease_uniqueness_and_retry_attempt_monotonicity(
        job_count in 1usize..=16usize,
        worker_count in 2usize..=5usize,
        max_attempts in 1u32..=5u32,
    ) {
        let queue = JobQueue::open_in_memory().expect("open in-memory job queue");
        let mut enqueued_ids = Vec::with_capacity(job_count);
        for i in 0..job_count {
            let job = queue
                .enqueue(
                    JobKind::PrProof,
                    "acme/payments",
                    Some((i + 1) as u64),
                    &format!("deadbeef{i:04}"),
                    &json!({ "idx": i }).to_string(),
                )
                .expect("enqueue job");
            enqueued_ids.push(job.job_id);
        }

        // Round-robin claims across `worker_count` workers: every job is leased at most once,
        // and the union of leased job_ids equals the exact set of enqueued jobs.
        let mut claimed_ids = BTreeSet::new();
        let mut leases: Vec<(String, String)> = Vec::new();
        for step in 0..(job_count + worker_count) {
            let worker_id = format!("worker-{}", step % worker_count);
            if let Some(leased) = queue.claim_next(&worker_id).expect("claim_next") {
                prop_assert_eq!(leased.status, JobStatus::Running);
                prop_assert_eq!(leased.attempts, 1);
                prop_assert_eq!(leased.worker_id.as_deref(), Some(worker_id.as_str()));
                prop_assert!(
                    claimed_ids.insert(leased.job_id.clone()),
                    "duplicate lease for job {}",
                    leased.job_id
                );
                leases.push((leased.job_id, worker_id));
            }
        }

        let enqueued_set: BTreeSet<String> = enqueued_ids.iter().cloned().collect();
        prop_assert_eq!(&claimed_ids, &enqueued_set);

        // Non-owning worker MUST NOT be able to complete or fail someone else's lease.
        let (first_job_id, first_owner) = &leases[0];
        let intruder = format!("{first_owner}-intruder");
        prop_assert!(!queue.complete(first_job_id, &intruder).expect("intruder complete"));
        prop_assert!(matches!(
            queue.fail(first_job_id, &intruder, "hijack", max_attempts),
            Err(ControlError::Unauthorized(_))
        ));

        // Complete all jobs except the first, then exercise retry attempt monotonicity on the first.
        for (jid, owner) in leases.iter().skip(1) {
            prop_assert!(queue.complete(jid, owner).expect("owner complete"));
        }

        // Retry monotonicity on `first_job_id`: attempts strictly advance 1 -> 2 -> ... -> max_attempts
        // transitioning Pending while attempts < max_attempts, and permanently Failed at max_attempts.
        let mut current_owner = first_owner.clone();
        let mut observed_attempts = 1u32;
        loop {
            let next_status = queue
                .fail(
                    first_job_id,
                    &current_owner,
                    &format!("transient error #{observed_attempts}"),
                    max_attempts,
                )
                .expect("owner fail");
            if observed_attempts < max_attempts {
                prop_assert_eq!(next_status, JobStatus::Pending);
                let reclaimed = queue
                    .claim_next("retry-worker")
                    .expect("claim retry")
                    .expect("pending retry job must be claimable");
                prop_assert_eq!(&reclaimed.job_id, first_job_id);
                prop_assert_eq!(reclaimed.attempts, observed_attempts + 1);
                observed_attempts = reclaimed.attempts;
                current_owner = "retry-worker".to_string();
            } else {
                prop_assert_eq!(next_status, JobStatus::Failed);
                // Exhausted job must never be re-claimed.
                prop_assert!(queue.claim_next("retry-worker").expect("empty claim").is_none());
                break;
            }
        }
        prop_assert_eq!(observed_attempts, max_attempts);
    }
}
