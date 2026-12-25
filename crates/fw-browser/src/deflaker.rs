//! Twin-Fork `DeFlaker` triage engine and multi-session WebSocket orchestrator.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use fw_protocol::{BrowserPolicyConfig, BrowserProofReport, BrowserRouteProof, FlakeVerdict};

use crate::cdp::{CdpClient, RouteCapture};
use crate::pixel::diff_captures;
use crate::png_codec::{decode_png_to_rgba, PNG_SIGNATURE};
use crate::BrowserError;

/// Counts pixels that were stable across `Base-1` and `Base-2` (`b1_px == b2_px`)
/// yet diverged in `Candidate` (`cand_px != b1_px`).
///
/// Pixels where `Base-1 != Base-2` are masked out as pre-existing base flakes; every pixel
/// where `Base-1 == Base-2` belongs to the stable region and must match in `Candidate`.
pub fn diff_stable_region_rgba(
    base_1_rgba: &[u8],
    base_2_rgba: &[u8],
    cand_rgba: &[u8],
) -> Result<u64, BrowserError> {
    if base_1_rgba.len() != base_2_rgba.len() {
        return Err(BrowserError::BufferSizeMismatch {
            base_len: base_1_rgba.len(),
            candidate_len: base_2_rgba.len(),
        });
    }
    if base_1_rgba.len() != cand_rgba.len() {
        return Err(BrowserError::BufferSizeMismatch {
            base_len: base_1_rgba.len(),
            candidate_len: cand_rgba.len(),
        });
    }
    if !base_1_rgba.len().is_multiple_of(4) {
        return Err(BrowserError::UnalignedRgbaBuffer {
            len: base_1_rgba.len(),
        });
    }

    let stable_diffs = base_1_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(base_2_rgba.as_chunks::<4>().0.iter())
        .zip(cand_rgba.as_chunks::<4>().0.iter())
        .filter(|((b1_px, b2_px), cand_px)| b1_px == b2_px && cand_px != b1_px)
        .count() as u64;

    Ok(stable_diffs)
}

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
            let candidate_errors_outside_base_union = count_console_errors_outside_union(
                &base_1.console_errors,
                &base_2.console_errors,
                &cand.console_errors,
            );
            let candidate_diverged_on_stable_pixels =
                candidate_diverges_on_stable_pixels(policy, base_1, base_2, cand, diff_pixels)?;
            let candidate_added_new_violation = unmatched_network_requests > base_max_unmatched
                || candidate_errors_outside_base_union > 0
                || candidate_diverged_on_stable_pixels;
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

fn count_console_errors_outside_union(
    base_1_errors: &[String],
    base_2_errors: &[String],
    cand_errors: &[String],
) -> usize {
    let base_union: HashSet<&str> = base_1_errors
        .iter()
        .chain(base_2_errors.iter())
        .map(String::as_str)
        .collect();
    cand_errors
        .iter()
        .filter(|err| !base_union.contains(err.as_str()))
        .count()
}

fn resolve_rgba_for_mask(capture: &RouteCapture) -> Result<Option<Cow<'_, [u8]>>, BrowserError> {
    if let Some(rgba) = &capture.rgba_pixels {
        return Ok(Some(Cow::Borrowed(rgba.as_slice())));
    }
    if capture.screenshot_bytes.starts_with(&PNG_SIGNATURE) {
        let decoded = decode_png_to_rgba(&capture.screenshot_bytes)?;
        return Ok(Some(Cow::Owned(decoded.rgba)));
    }
    Ok(None)
}

fn candidate_diverges_on_stable_pixels(
    policy: &BrowserPolicyConfig,
    base_1: &RouteCapture,
    base_2: &RouteCapture,
    cand: &RouteCapture,
    diff_pixels: u64,
) -> Result<bool, BrowserError> {
    // If Base-1 and Base-2 have identical screenshots, every pixel is in the stable region.
    if base_1.png_sha256 == base_2.png_sha256 {
        return Ok(diff_pixels > policy.max_pixel_diff);
    }

    let b1_rgba = resolve_rgba_for_mask(base_1)?;
    let b2_rgba = resolve_rgba_for_mask(base_2)?;
    let cand_rgba = resolve_rgba_for_mask(cand)?;

    if let (Some(b1), Some(b2), Some(c)) =
        (b1_rgba.as_deref(), b2_rgba.as_deref(), cand_rgba.as_deref())
    {
        if b1.len() == b2.len() {
            if c.len() != b1.len() {
                return Ok(true);
            }
            let stable_diff = diff_stable_region_rgba(b1, b2, c)?;
            return Ok(stable_diff > policy.max_pixel_diff);
        }
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fw_protocol::sha256_hex;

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

    fn make_rgba_capture(
        route: &str,
        dom: &str,
        rgba: Vec<u8>,
        console_errors: Vec<String>,
        unmatched_network_requests: usize,
    ) -> RouteCapture {
        let png = crate::png_codec::encode_rgba_to_png(4, 4, &rgba).expect("encode 4x4 PNG");
        RouteCapture {
            route: route.to_string(),
            dom_html: dom.to_string(),
            dom_sha256: sha256_hex(dom.as_bytes()),
            png_sha256: sha256_hex(&png),
            screenshot_bytes: png,
            rgba_pixels: Some(rgba),
            console_errors,
            unmatched_network_requests,
        }
    }

    #[test]
    fn one_pixel_base_flake_never_masks_blank_white_screen_or_stable_pixel_regression() {
        let policy = BrowserPolicyConfig::default();

        // 4x4 = 16 pixels. Pixel 0 flakes between Base-1 and Base-2; pixels 1..16 are stable.
        let mut base_1_rgba = [15, 23, 42, 255].repeat(16);
        let mut base_2_rgba = base_1_rgba.clone();
        base_1_rgba[0..4].copy_from_slice(&[255, 0, 0, 255]); // red on Base-1
        base_2_rgba[0..4].copy_from_slice(&[0, 0, 255, 255]); // blue on Base-2

        // Case 1: Candidate only differs inside the flaky pixel 0 -> quarantined PreExistingBaseFlake.
        let mut cand_flaky_only = base_1_rgba.clone();
        cand_flaky_only[0..4].copy_from_slice(&[0, 255, 0, 255]);
        assert_eq!(
            diff_stable_region_rgba(&base_1_rgba, &base_2_rgba, &cand_flaky_only).unwrap(),
            0
        );
        let flaky_report = evaluate_twin_fork_browser_proof(
            &policy,
            &[make_rgba_capture(
                "/",
                "<html>ok</html>",
                base_1_rgba.clone(),
                vec![],
                0,
            )],
            Some(&[make_rgba_capture(
                "/",
                "<html>ok</html>",
                base_2_rgba.clone(),
                vec![],
                0,
            )]),
            &[make_rgba_capture(
                "/",
                "<html>ok</html>",
                cand_flaky_only,
                vec![],
                0,
            )],
        )
        .unwrap();
        assert!(flaky_report.passed);
        assert_eq!(flaky_report.flakes_quarantined, 1);
        assert_eq!(
            flaky_report.route_proofs[0].verdict,
            FlakeVerdict::PreExistingBaseFlake
        );

        // Case 2: Candidate renders a blank white screen -> 15 stable pixels diverged -> MUST FAIL!
        let blank_white_rgba = [255, 255, 255, 255].repeat(16);
        assert_eq!(
            diff_stable_region_rgba(&base_1_rgba, &base_2_rgba, &blank_white_rgba).unwrap(),
            15
        );
        let white_screen_report = evaluate_twin_fork_browser_proof(
            &policy,
            &[make_rgba_capture(
                "/",
                "<html>ok</html>",
                base_1_rgba.clone(),
                vec![],
                0,
            )],
            Some(&[make_rgba_capture(
                "/",
                "<html>ok</html>",
                base_2_rgba.clone(),
                vec![],
                0,
            )]),
            &[make_rgba_capture(
                "/",
                "<html></html>",
                blank_white_rgba,
                vec![],
                0,
            )],
        )
        .unwrap();
        assert!(
            !white_screen_report.passed,
            "1-pixel base flake MUST NEVER mask a blank white screen regression"
        );
        assert_eq!(white_screen_report.true_regressions, 1);
        assert_eq!(white_screen_report.flakes_quarantined, 0);
        assert_eq!(
            white_screen_report.route_proofs[0].verdict,
            FlakeVerdict::TrueCandidateRegression
        );

        // Case 3: Candidate regresses a single stable pixel (pixel 8) -> MUST FAIL!
        let mut single_stable_reg = base_1_rgba.clone();
        single_stable_reg[0..4].copy_from_slice(&[0, 255, 0, 255]); // flaky pixel 0
        single_stable_reg[8 * 4..8 * 4 + 4].copy_from_slice(&[239, 68, 68, 255]); // stable pixel 8
        assert_eq!(
            diff_stable_region_rgba(&base_1_rgba, &base_2_rgba, &single_stable_reg).unwrap(),
            1
        );
        let single_reg_report = evaluate_twin_fork_browser_proof(
            &policy,
            &[make_rgba_capture(
                "/",
                "<html>ok</html>",
                base_1_rgba,
                vec![],
                0,
            )],
            Some(&[make_rgba_capture(
                "/",
                "<html>ok</html>",
                base_2_rgba,
                vec![],
                0,
            )]),
            &[make_rgba_capture(
                "/",
                "<html>ok</html>",
                single_stable_reg,
                vec![],
                0,
            )],
        )
        .unwrap();
        assert!(!single_reg_report.passed);
        assert_eq!(
            single_reg_report.route_proofs[0].verdict,
            FlakeVerdict::TrueCandidateRegression
        );
    }

    #[test]
    fn console_errors_checked_against_base1_union_base2_even_when_base1_nonempty() {
        let policy = BrowserPolicyConfig::default();
        let stable_rgba = [15, 23, 42, 255].repeat(16);

        // Base-1 has "ErrA", Base-2 has "ErrB" (base flakes in console errors),
        // Candidate introduces brand-new "ErrC" NOT in Base-1 U Base-2 -> MUST FAIL!
        let b1 = vec![make_rgba_capture(
            "/",
            "<html>v1</html>",
            stable_rgba.clone(),
            vec!["ErrA".into()],
            0,
        )];
        let b2 = vec![make_rgba_capture(
            "/",
            "<html>v1</html>",
            stable_rgba.clone(),
            vec!["ErrB".into()],
            0,
        )];
        let cand_new_err = vec![make_rgba_capture(
            "/",
            "<html>v1</html>",
            stable_rgba.clone(),
            vec!["ErrA".into(), "ErrC".into()],
            0,
        )];

        let fail_report =
            evaluate_twin_fork_browser_proof(&policy, &b1, Some(&b2), &cand_new_err).unwrap();
        assert!(
            !fail_report.passed,
            "new Candidate console error not in Base-1 U Base-2 must fail even when Base-1 had errors"
        );
        assert_eq!(fail_report.true_regressions, 1);
        assert_eq!(
            fail_report.route_proofs[0].verdict,
            FlakeVerdict::TrueCandidateRegression
        );

        // Candidate only emits "ErrB" which IS in Base-1 U Base-2 -> quarantined flake!
        let cand_known_flake = vec![make_rgba_capture(
            "/",
            "<html>v1</html>",
            stable_rgba,
            vec!["ErrB".into()],
            0,
        )];
        let quarantine_report =
            evaluate_twin_fork_browser_proof(&policy, &b1, Some(&b2), &cand_known_flake).unwrap();
        assert!(quarantine_report.passed);
        assert_eq!(quarantine_report.flakes_quarantined, 1);
        assert_eq!(
            quarantine_report.route_proofs[0].verdict,
            FlakeVerdict::PreExistingBaseFlake
        );
    }
}
