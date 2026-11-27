//! Twin-Fork `DeFlaker` triage engine and multi-session WebSocket orchestrator.

use std::collections::BTreeMap;

use mf_protocol::{BrowserPolicyConfig, BrowserProofReport, BrowserRouteProof, FlakeVerdict};

use crate::cdp::{CdpClient, RouteCapture};
use crate::pixel::diff_captures;
use crate::BrowserError;

/// Evaluates `Base-1`, optional `Base-2` (Twin-Fork re-run on `main`), and `Candidate`
/// captures to separate true UI/runtime regressions from pre-existing base-branch flakes.
pub fn evaluate_twin_fork_browser_proof(
    policy: &BrowserPolicyConfig,
    base_run_1: &[RouteCapture],
    base_run_2: Option<&[RouteCapture]>,
    candidate_run: &[RouteCapture],
) -> Result<BrowserProofReport, BrowserError> {
    if base_run_1.len() != candidate_run.len() {
        return Err(BrowserError::RouteCountMismatch {
            base_len: base_run_1.len(),
            other_len: candidate_run.len(),
        });
    }
    if let Some(base_2) = base_run_2 {
        if base_run_1.len() != base_2.len() {
            return Err(BrowserError::RouteCountMismatch {
                base_len: base_run_1.len(),
                other_len: base_2.len(),
            });
        }
    }

    let mut pixel_identical_routes = 0usize;
    let mut true_regressions = 0usize;
    let mut flakes_quarantined = 0usize;
    let mut route_proofs = Vec::with_capacity(base_run_1.len());

    for (idx, (base_1, cand)) in base_run_1.iter().zip(candidate_run.iter()).enumerate() {
        if base_1.route != cand.route {
            return Err(BrowserError::RouteMismatch {
                expected: base_1.route.clone(),
                actual: cand.route.clone(),
            });
        }
        let base_2_opt = if let Some(base_2_slice) = base_run_2 {
            let b2 = &base_2_slice[idx];
            if base_1.route != b2.route {
                return Err(BrowserError::RouteMismatch {
                    expected: base_1.route.clone(),
                    actual: b2.route.clone(),
                });
            }
            Some(b2)
        } else {
            None
        };

        let diff_pixels = diff_captures(base_1, cand);
        if diff_pixels == 0 {
            pixel_identical_routes += 1;
        }

        let console_errors_added =
            count_added_console_errors(&base_1.console_errors, &cand.console_errors);
        let unmatched_network_requests = cand.unmatched_network_requests;

        let candidate_matches_base = diff_pixels <= policy.max_pixel_diff
            && console_errors_added == 0
            && unmatched_network_requests == 0;

        let verdict = if candidate_matches_base {
            FlakeVerdict::DeterministicPass
        } else if let Some(base_2) = base_2_opt {
            let base_diverges = base_1.png_sha256 != base_2.png_sha256
                || base_1.dom_sha256 != base_2.dom_sha256
                || base_1.console_errors != base_2.console_errors;
            let base_max_unmatched = base_1
                .unmatched_network_requests
                .max(base_2.unmatched_network_requests);
            let candidate_added_new_violation = unmatched_network_requests > base_max_unmatched
                || (console_errors_added > 0
                    && base_1.console_errors.is_empty()
                    && base_2.console_errors.is_empty());
            if base_diverges && !candidate_added_new_violation {
                flakes_quarantined += 1;
                FlakeVerdict::PreExistingBaseFlake
            } else {
                true_regressions += 1;
                FlakeVerdict::TrueCandidateRegression
            }
        } else {
            true_regressions += 1;
            FlakeVerdict::TrueCandidateRegression
        };

        route_proofs.push(BrowserRouteProof {
            route: base_1.route.clone(),
            base_dom_sha256: base_1.dom_sha256.clone(),
            candidate_dom_sha256: cand.dom_sha256.clone(),
            base_png_sha256: base_1.png_sha256.clone(),
            candidate_png_sha256: cand.png_sha256.clone(),
            diff_pixels,
            console_errors_added,
            unmatched_network_requests,
            verdict,
        });
    }

    Ok(BrowserProofReport {
        seed: policy.seed,
        viewport: (policy.viewport_width, policy.viewport_height),
        routes_checked: route_proofs.len(),
        pixel_identical_routes,
        true_regressions,
        flakes_quarantined,
        route_proofs,
        passed: true_regressions == 0,
    })
}

/// Connects to `Base-1`, optional `Base-2` (Twin-Fork), and `Candidate` CDP WebSocket
/// sessions concurrently, captures every route in `policy.routes`, and evaluates the
/// Twin-Fork `DeFlaker` proof report.
#[allow(clippy::too_many_arguments)]
pub async fn prove_routes_over_ws(
    policy: &BrowserPolicyConfig,
    base_ws_1: &str,
    base_ws_2: Option<&str>,
    cand_ws: &str,
    base_origin: &str,
    cand_origin: &str,
    stubs: BTreeMap<String, (u16, String)>,
    fixed_epoch_ms: i64,
) -> Result<BrowserProofReport, BrowserError> {
    let base_stubs_1 = stubs.clone();
    let cand_stubs = stubs.clone();

    let capture_base_1 = async {
        let client = CdpClient::connect_with_stubs(base_ws_1, base_stubs_1).await?;
        client
            .capture_all_routes(base_origin, policy, fixed_epoch_ms)
            .await
    };

    let capture_cand = async {
        let client = CdpClient::connect_with_stubs(cand_ws, cand_stubs).await?;
        client
            .capture_all_routes(cand_origin, policy, fixed_epoch_ms)
            .await
    };

    let capture_base_2 = async {
        if let Some(ws_2) = base_ws_2 {
            let client = CdpClient::connect_with_stubs(ws_2, stubs).await?;
            let runs = client
                .capture_all_routes(base_origin, policy, fixed_epoch_ms)
                .await?;
            Ok::<Option<Vec<RouteCapture>>, BrowserError>(Some(runs))
        } else {
            Ok(None)
        }
    };

    let (base_1_runs, base_2_runs, cand_runs) =
        tokio::try_join!(capture_base_1, capture_base_2, capture_cand)?;

    evaluate_twin_fork_browser_proof(policy, &base_1_runs, base_2_runs.as_deref(), &cand_runs)
}

fn count_added_console_errors(base_errors: &[String], cand_errors: &[String]) -> usize {
    let mut remaining_base: Vec<&str> = base_errors.iter().map(String::as_str).collect();
    let mut added = 0usize;
    for err in cand_errors {
        if let Some(pos) = remaining_base.iter().position(|b| *b == err.as_str()) {
            remaining_base.swap_remove(pos);
        } else {
            added += 1;
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use mf_protocol::sha256_hex;

    fn make_capture(
        route: &str,
        dom: &str,
        png: &[u8],
        console_errors: Vec<String>,
        unmatched_network_requests: usize,
    ) -> RouteCapture {
        RouteCapture {
            route: route.to_string(),
            dom_html: dom.to_string(),
            dom_sha256: sha256_hex(dom.as_bytes()),
            screenshot_bytes: png.to_vec(),
            png_sha256: sha256_hex(png),
            rgba_pixels: None,
            console_errors,
            unmatched_network_requests,
        }
    }

    #[test]
    fn deterministic_pass_when_candidate_matches_base_1() {
        let policy = BrowserPolicyConfig::default();
        let b1 = vec![make_capture("/", "<html>v1</html>", b"PNG_V1", vec![], 0)];
        let cand = vec![make_capture("/", "<html>v1</html>", b"PNG_V1", vec![], 0)];

        let report = evaluate_twin_fork_browser_proof(&policy, &b1, None, &cand).unwrap();
        assert!(report.passed);
        assert_eq!(report.routes_checked, 1);
        assert_eq!(report.pixel_identical_routes, 1);
        assert_eq!(report.true_regressions, 0);
        assert_eq!(report.flakes_quarantined, 0);
        assert_eq!(
            report.route_proofs[0].verdict,
            FlakeVerdict::DeterministicPass
        );
    }

    #[test]
    fn quarantines_pre_existing_base_flake_without_failing_pr() {
        let policy = BrowserPolicyConfig {
            routes: vec!["/".into(), "/feed".into()],
            ..BrowserPolicyConfig::default()
        };
        let b1 = vec![
            make_capture("/", "<html>home</html>", b"HOME_PNG", vec![], 0),
            make_capture("/feed", "<html>feed_1</html>", b"FEED_PNG_1", vec![], 0),
        ];
        let b2 = vec![
            make_capture("/", "<html>home</html>", b"HOME_PNG", vec![], 0),
            make_capture("/feed", "<html>feed_2</html>", b"FEED_PNG_2", vec![], 0),
        ];
        let cand = vec![
            make_capture("/", "<html>home</html>", b"HOME_PNG", vec![], 0),
            make_capture("/feed", "<html>feed_3</html>", b"FEED_PNG_3", vec![], 0),
        ];

        let report =
            evaluate_twin_fork_browser_proof(&policy, &b1, Some(&b2), &cand).expect("valid report");
        assert!(report.passed, "base flake must be quarantined, not fail PR");
        assert_eq!(report.true_regressions, 0);
        assert_eq!(report.flakes_quarantined, 1);
        assert_eq!(report.pixel_identical_routes, 1);
        assert_eq!(
            report.route_proofs[0].verdict,
            FlakeVerdict::DeterministicPass
        );
        assert_eq!(
            report.route_proofs[1].verdict,
            FlakeVerdict::PreExistingBaseFlake
        );
    }

    #[test]
    fn flags_true_candidate_regression_when_base_is_stable() {
        let policy = BrowserPolicyConfig::default();
        let b1 = vec![make_capture(
            "/",
            "<html>v1</html>",
            b"PNG_STABLE",
            vec![],
            0,
        )];
        let b2 = vec![make_capture(
            "/",
            "<html>v1</html>",
            b"PNG_STABLE",
            vec![],
            0,
        )];
        let cand = vec![make_capture(
            "/",
            "<html>broken</html>",
            b"PNG_BROKEN",
            vec!["TypeError: broken".into()],
            0,
        )];

        let report = evaluate_twin_fork_browser_proof(&policy, &b1, Some(&b2), &cand).unwrap();
        assert!(!report.passed);
        assert_eq!(report.true_regressions, 1);
        assert_eq!(report.flakes_quarantined, 0);
        assert_eq!(report.route_proofs[0].console_errors_added, 1);
        assert_eq!(
            report.route_proofs[0].verdict,
            FlakeVerdict::TrueCandidateRegression
        );
    }
}
