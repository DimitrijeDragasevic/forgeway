//! Property-based tests for 2-way semantic merge conflict localization in `SpeculativeMergeQueue`.

use mf_protocol::MergeQueueEntryStatus;
use mf_rollout::{PairwiseSemanticConflict, SpeculativeMergeQueue};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn pairwise_merge_bisection_pinpoints_exact_2_way_semantic_conflict_while_merging_healthy_prs(
        batch_len in 3usize..=8usize,
        raw_a in 0usize..8usize,
        raw_b in 0usize..8usize,
    ) {
        let mut idx_a = raw_a % batch_len;
        let mut idx_b = raw_b % batch_len;
        if idx_a == idx_b {
            idx_b = (idx_a + 1) % batch_len;
        }
        if idx_a > idx_b {
            std::mem::swap(&mut idx_a, &mut idx_b);
        }

        let pr_numbers: Vec<u64> = (0..batch_len).map(|i| 200 + (i as u64)).collect();
        let pr_a = pr_numbers[idx_a];
        let pr_b = pr_numbers[idx_b];

        let queue = SpeculativeMergeQueue::open_in_memory().unwrap();
        for &pr in &pr_numbers {
            queue
                .enqueue(pr, &format!("sha-{pr}"), &format!("dev-{pr}"))
                .unwrap();
        }

        // Neither `pr_a` nor `pr_b` fails alone! The batch fails ONLY when BOTH `pr_a` and `pr_b`
        // are present together (classic 2-way semantic merge conflict: e.g. PR A renames a column
        // validation rule while PR B inserts a new caller assuming the old invariant).
        let report = queue
            .evaluate_batch_with_pairwise_bisection_report(|batch| {
                let has_a = batch.iter().any(|i| i.pr_number == pr_a);
                let has_b = batch.iter().any(|i| i.pr_number == pr_b);
                !(has_a && has_b)
            })
            .unwrap();

        // FIFO fairness: earlier PR `pr_a` merges cleanly alongside all other healthy PRs,
        // while later conflicting `pr_b` is evicted with an exact 2-way diagnosis naming `pr_a`!
        prop_assert_eq!(report.evicted_prs, vec![pr_b]);
        prop_assert_eq!(
            report.semantic_conflicts,
            vec![PairwiseSemanticConflict {
                earlier_pr: pr_a,
                evicted_pr: pr_b,
            }]
        );

        let expected_merged: Vec<u64> = pr_numbers
            .into_iter()
            .filter(|&p| p != pr_b)
            .collect();
        prop_assert_eq!(report.merged_prs, expected_merged);

        let evicted_entry = report
            .items
            .iter()
            .find(|i| i.pr_number == pr_b)
            .unwrap();
        prop_assert_eq!(evicted_entry.status, MergeQueueEntryStatus::EvictedRegression);
        let reason = evicted_entry.eviction_reason.as_deref().unwrap_or("");
        prop_assert!(
            reason.contains(&format!("PR #{pr_a}")) && reason.contains(&format!("PR #{pr_b}")),
            "eviction_reason must pinpoint both PR #{pr_a} and PR #{pr_b}, got: {reason}"
        );
    }
}
