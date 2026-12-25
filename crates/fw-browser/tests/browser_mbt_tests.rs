//! Stateful Model-Based Testing (MBT) suites for `fw-browser`:
//! 1. `DeFlaker` Multi-Route Twin-Fork Triage State Machine (`DeFlakerOracle`).
//! 2. `CdpClient` WebSocket Command/Event Interleaving State Machine (`CdpProtocolOracle`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use futures_util::stream::FuturesUnordered;
use futures_util::{SinkExt, StreamExt};
use fw_browser::{
    diff_captures, diff_stable_region_rgba, encode_rgba_to_png, evaluate_twin_fork_browser_proof,
    BrowserError, CdpClient, RouteCapture,
};
use fw_protocol::{sha256_hex, BrowserPolicyConfig, BrowserProofReport, FlakeVerdict};
use proptest::prelude::*;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

// ===========================================================================
// 1. DeFlaker Multi-Route Twin-Fork Triage State Machine MBT
// ===========================================================================

const IMG_W: u32 = 4;
const IMG_H: u32 = 4;
const NUM_PIXELS: usize = (IMG_W * IMG_H) as usize;

const ROUTE_POOL: [&str; 5] = ["/", "/pricing", "/checkout", "/feed", "/settings"];

#[derive(Debug, Clone)]
enum DeFlakerAction {
    /// Add a new route with identical `(Base-A, Base-B, Candidate)` buffers.
    AddRoute {
        route_slot: usize,
        base_rgba: [u8; 4],
    },
    /// Mutate a pixel in Base-B (marking it unstable across Base-A vs Base-B)
    /// and optionally mutate Candidate at the same unstable pixel.
    InjectBaseFlakePixel {
        route_slot: usize,
        pixel_idx: usize,
        base_b_delta: u8,
        cand_also_mutates: bool,
        cand_delta: u8,
    },
    /// Mutate Base-B DOM (and optionally Candidate DOM) without altering stable pixels.
    InjectBaseFlakeDom {
        route_slot: usize,
        salt: u16,
        cand_also_changes: bool,
    },
    /// Inject a console error into Base-A or Base-B, optionally also emitting
    /// a known error from `Base-A U Base-B` in Candidate.
    InjectBaseFlakeConsole {
        route_slot: usize,
        in_base_b: bool,
        err_id: u8,
        cand_repeats_from_union: bool,
    },
    /// Mutate a pixel in Candidate. If that pixel is stable (`Base-A == Base-B`),
    /// it contributes to the stable-region regression count.
    InjectCandidatePixelMutation {
        route_slot: usize,
        pixel_idx: usize,
        channel: usize,
        delta: u8,
    },
    /// Inject a brand-new console error into Candidate outside `Base-A U Base-B`.
    InjectCandidateNewConsoleError { route_slot: usize, err_id: u16 },
    /// Inject unmatched external network requests into Candidate (and optionally Base-A/B).
    InjectNetworkViolation {
        route_slot: usize,
        base_a_unmatched: usize,
        base_b_unmatched: usize,
        cand_unmatched: usize,
    },
    /// Reset a route's Base-B and Candidate back to Base-A (clean pass recovery).
    ResetRouteToClean { route_slot: usize },
    /// Dynamically adjust `policy.max_pixel_diff`.
    UpdatePolicyBudget { max_pixel_diff: u64 },
    /// Toggle whether captures carry pre-decoded `rgba_pixels` or force PNG decode fallback.
    TogglePreDecodedRgba,
}

#[derive(Debug, Clone)]
struct RouteTriple {
    route: String,
    base_a_rgba: Vec<u8>,
    base_b_rgba: Vec<u8>,
    cand_rgba: Vec<u8>,
    base_a_dom: String,
    base_b_dom: String,
    cand_dom: String,
    base_a_console: Vec<String>,
    base_b_console: Vec<String>,
    cand_console: Vec<String>,
    base_a_unmatched: usize,
    base_b_unmatched: usize,
    cand_unmatched: usize,
}

impl RouteTriple {
    fn new_clean(route: String, color: [u8; 4]) -> Self {
        let mut rgba = Vec::with_capacity(NUM_PIXELS * 4);
        for _ in 0..NUM_PIXELS {
            rgba.extend_from_slice(&color);
        }
        let dom = format!("<html><body><h1>{route}</h1></body></html>");
        Self {
            route,
            base_a_rgba: rgba.clone(),
            base_b_rgba: rgba.clone(),
            cand_rgba: rgba,
            base_a_dom: dom.clone(),
            base_b_dom: dom.clone(),
            cand_dom: dom,
            base_a_console: Vec::new(),
            base_b_console: Vec::new(),
            cand_console: Vec::new(),
            base_a_unmatched: 0,
            base_b_unmatched: 0,
            cand_unmatched: 0,
        }
    }

    fn build_capture(
        route: &str,
        dom: &str,
        rgba: &[u8],
        console_errors: &[String],
        unmatched_network_requests: usize,
        include_rgba: bool,
    ) -> RouteCapture {
        let png = encode_rgba_to_png(IMG_W, IMG_H, rgba).expect("encode 4x4 PNG");
        RouteCapture {
            route: route.to_string(),
            dom_html: dom.to_string(),
            dom_sha256: sha256_hex(dom.as_bytes()),
            png_sha256: sha256_hex(&png),
            screenshot_bytes: png,
            rgba_pixels: include_rgba.then(|| rgba.to_vec()),
            console_errors: console_errors.to_vec(),
            unmatched_network_requests,
        }
    }

    fn to_captures(&self, include_rgba: bool) -> (RouteCapture, RouteCapture, RouteCapture) {
        (
            Self::build_capture(
                &self.route,
                &self.base_a_dom,
                &self.base_a_rgba,
                &self.base_a_console,
                self.base_a_unmatched,
                include_rgba,
            ),
            Self::build_capture(
                &self.route,
                &self.base_b_dom,
                &self.base_b_rgba,
                &self.base_b_console,
                self.base_b_unmatched,
                include_rgba,
            ),
            Self::build_capture(
                &self.route,
                &self.cand_dom,
                &self.cand_rgba,
                &self.cand_console,
                self.cand_unmatched,
                include_rgba,
            ),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpectedRouteVerdict {
    route: String,
    stable_diff_pixels: u64,
    console_errors_added: usize,
    unmatched_network_requests: usize,
    verdict: FlakeVerdict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpectedReportSummary {
    routes_checked: usize,
    pixel_identical_routes: usize,
    true_regressions: usize,
    flakes_quarantined: usize,
    passed: bool,
    route_verdicts: Vec<ExpectedRouteVerdict>,
}

/// Independent reference oracle for `DeFlaker` Twin-Fork multi-route triage.
struct DeFlakerOracle {
    routes: Vec<RouteTriple>,
    max_pixel_diff: u64,
    include_rgba: bool,
}

impl DeFlakerOracle {
    fn new(max_pixel_diff: u64) -> Self {
        Self {
            routes: vec![RouteTriple::new_clean("/".to_string(), [16, 24, 40, 255])],
            max_pixel_diff,
            include_rgba: true,
        }
    }

    fn route_mut(&mut self, route_slot: usize) -> &mut RouteTriple {
        let idx = route_slot % self.routes.len();
        &mut self.routes[idx]
    }

    fn apply(&mut self, action: &DeFlakerAction) {
        match action {
            DeFlakerAction::AddRoute {
                route_slot,
                base_rgba,
            } => {
                let name = ROUTE_POOL[route_slot % ROUTE_POOL.len()].to_string();
                if !self.routes.iter().any(|r| r.route == name) {
                    self.routes.push(RouteTriple::new_clean(name, *base_rgba));
                }
            }
            DeFlakerAction::InjectBaseFlakePixel {
                route_slot,
                pixel_idx,
                base_b_delta,
                cand_also_mutates,
                cand_delta,
            } => {
                let r = self.route_mut(*route_slot);
                let px = pixel_idx % NUM_PIXELS;
                let step = (*base_b_delta).max(1);
                // Ensure Base-B strictly differs from Base-A at `px`.
                r.base_b_rgba[px * 4] = r.base_a_rgba[px * 4].wrapping_add(step);
                if *cand_also_mutates {
                    let c_step = (*cand_delta).max(1);
                    r.cand_rgba[px * 4 + 1] = r.base_a_rgba[px * 4 + 1].wrapping_add(c_step);
                }
            }
            DeFlakerAction::InjectBaseFlakeDom {
                route_slot,
                salt,
                cand_also_changes,
            } => {
                let r = self.route_mut(*route_slot);
                r.base_b_dom = format!("<html><body>flaky-base-{salt}</body></html>");
                if *cand_also_changes {
                    r.cand_dom = format!("<html><body>flaky-cand-{salt}</body></html>");
                }
            }
            DeFlakerAction::InjectBaseFlakeConsole {
                route_slot,
                in_base_b,
                err_id,
                cand_repeats_from_union,
            } => {
                let r = self.route_mut(*route_slot);
                let msg = format!("BaseFlakeErr-{err_id}");
                if *in_base_b {
                    r.base_b_console.push(msg.clone());
                } else {
                    r.base_a_console.push(msg.clone());
                }
                if *cand_repeats_from_union {
                    r.cand_console.push(msg);
                }
            }
            DeFlakerAction::InjectCandidatePixelMutation {
                route_slot,
                pixel_idx,
                channel,
                delta,
            } => {
                let r = self.route_mut(*route_slot);
                let px = pixel_idx % NUM_PIXELS;
                let ch = channel % 4;
                let step = (*delta).max(1);
                r.cand_rgba[px * 4 + ch] = r.cand_rgba[px * 4 + ch].wrapping_add(step);
            }
            DeFlakerAction::InjectCandidateNewConsoleError { route_slot, err_id } => {
                let r = self.route_mut(*route_slot);
                r.cand_console
                    .push(format!("CandidateRegressionErr-{err_id}"));
            }
            DeFlakerAction::InjectNetworkViolation {
                route_slot,
                base_a_unmatched,
                base_b_unmatched,
                cand_unmatched,
            } => {
                let r = self.route_mut(*route_slot);
                r.base_a_unmatched = *base_a_unmatched;
                r.base_b_unmatched = *base_b_unmatched;
                r.cand_unmatched = *cand_unmatched;
            }
            DeFlakerAction::ResetRouteToClean { route_slot } => {
                let r = self.route_mut(*route_slot);
                r.base_b_rgba = r.base_a_rgba.clone();
                r.cand_rgba = r.base_a_rgba.clone();
                r.base_b_dom = r.base_a_dom.clone();
                r.cand_dom = r.base_a_dom.clone();
                r.base_b_console = r.base_a_console.clone();
                r.cand_console = r.base_a_console.clone();
                r.base_b_unmatched = r.base_a_unmatched;
                r.cand_unmatched = 0;
            }
            DeFlakerAction::UpdatePolicyBudget { max_pixel_diff } => {
                self.max_pixel_diff = *max_pixel_diff;
            }
            DeFlakerAction::TogglePreDecodedRgba => {
                self.include_rgba = !self.include_rgba;
            }
        }
    }

    fn policy(&self) -> BrowserPolicyConfig {
        BrowserPolicyConfig {
            routes: self.routes.iter().map(|r| r.route.clone()).collect(),
            max_pixel_diff: self.max_pixel_diff,
            viewport_width: IMG_W,
            viewport_height: IMG_H,
            ..BrowserPolicyConfig::default()
        }
    }

    fn build_all_captures(&self) -> (Vec<RouteCapture>, Vec<RouteCapture>, Vec<RouteCapture>) {
        let mut b1 = Vec::with_capacity(self.routes.len());
        let mut b2 = Vec::with_capacity(self.routes.len());
        let mut cand = Vec::with_capacity(self.routes.len());
        for r in &self.routes {
            let (c1, c2, cc) = r.to_captures(self.include_rgba);
            b1.push(c1);
            b2.push(c2);
            cand.push(cc);
        }
        (b1, b2, cand)
    }

    fn oracle_multiset_added(base: &[String], cand: &[String]) -> usize {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for e in base {
            *counts.entry(e.as_str()).or_insert(0) += 1;
        }
        let mut added = 0usize;
        for e in cand {
            if let Some(c) = counts.get_mut(e.as_str()) {
                if *c > 0 {
                    *c -= 1;
                    continue;
                }
            }
            added += 1;
        }
        added
    }

    fn oracle_outside_union(b1: &[String], b2: &[String], cand: &[String]) -> usize {
        let union: HashSet<&str> = b1.iter().chain(b2.iter()).map(String::as_str).collect();
        cand.iter().filter(|e| !union.contains(e.as_str())).count()
    }

    fn predict(
        &self,
        b1_caps: &[RouteCapture],
        b2_caps: Option<&[RouteCapture]>,
        cand_caps: &[RouteCapture],
    ) -> ExpectedReportSummary {
        let mut pixel_identical_routes = 0usize;
        let mut true_regressions = 0usize;
        let mut flakes_quarantined = 0usize;
        let mut route_verdicts = Vec::with_capacity(self.routes.len());

        for (idx, triple) in self.routes.iter().enumerate() {
            let diff_pixels = diff_captures(&b1_caps[idx], &cand_caps[idx]);
            if diff_pixels == 0 {
                pixel_identical_routes += 1;
            }

            let stable_diff_pixels = triple
                .base_a_rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(triple.base_b_rgba.as_chunks::<4>().0.iter())
                .zip(triple.cand_rgba.as_chunks::<4>().0.iter())
                .filter(|((a, b), c)| a == b && c != a)
                .count() as u64;

            let console_errors_added =
                Self::oracle_multiset_added(&triple.base_a_console, &triple.cand_console);
            let unmatched_network_requests = triple.cand_unmatched;

            let candidate_matches_base = diff_pixels <= self.max_pixel_diff
                && console_errors_added == 0
                && unmatched_network_requests == 0;

            let verdict = if candidate_matches_base {
                FlakeVerdict::DeterministicPass
            } else if let Some(b2_slice) = b2_caps {
                let base_diverges = b1_caps[idx].png_sha256 != b2_slice[idx].png_sha256
                    || b1_caps[idx].dom_sha256 != b2_slice[idx].dom_sha256
                    || triple.base_a_console != triple.base_b_console;
                let base_max_unmatched = triple.base_a_unmatched.max(triple.base_b_unmatched);
                let outside_union = Self::oracle_outside_union(
                    &triple.base_a_console,
                    &triple.base_b_console,
                    &triple.cand_console,
                );
                let stable_pixel_regression = if b1_caps[idx].png_sha256 == b2_slice[idx].png_sha256
                {
                    diff_pixels > self.max_pixel_diff
                } else {
                    stable_diff_pixels > self.max_pixel_diff
                };
                let new_violation = unmatched_network_requests > base_max_unmatched
                    || outside_union > 0
                    || stable_pixel_regression;

                if base_diverges && !new_violation {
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

            route_verdicts.push(ExpectedRouteVerdict {
                route: triple.route.clone(),
                stable_diff_pixels,
                console_errors_added,
                unmatched_network_requests,
                verdict,
            });
        }

        ExpectedReportSummary {
            routes_checked: route_verdicts.len(),
            pixel_identical_routes,
            true_regressions,
            flakes_quarantined,
            passed: true_regressions == 0,
            route_verdicts,
        }
    }
}

fn assert_report_matches_oracle(report: &BrowserProofReport, expected: &ExpectedReportSummary) {
    assert_eq!(report.routes_checked, expected.routes_checked);
    assert_eq!(
        report.pixel_identical_routes,
        expected.pixel_identical_routes
    );
    assert_eq!(report.true_regressions, expected.true_regressions);
    assert_eq!(report.flakes_quarantined, expected.flakes_quarantined);
    assert_eq!(report.passed, expected.passed);
    assert_eq!(report.route_proofs.len(), expected.route_verdicts.len());

    for (actual, exp) in report.route_proofs.iter().zip(&expected.route_verdicts) {
        assert_eq!(actual.route, exp.route);
        assert_eq!(actual.console_errors_added, exp.console_errors_added);
        assert_eq!(
            actual.unmatched_network_requests,
            exp.unmatched_network_requests
        );
        assert_eq!(
            actual.verdict, exp.verdict,
            "route `{}` verdict mismatch",
            exp.route
        );
    }
}

fn arb_deflaker_action() -> impl Strategy<Value = DeFlakerAction> {
    prop_oneof![
        (0usize..ROUTE_POOL.len(), any::<[u8; 4]>()).prop_map(|(route_slot, base_rgba)| {
            DeFlakerAction::AddRoute {
                route_slot,
                base_rgba,
            }
        }),
        (
            0usize..ROUTE_POOL.len(),
            0usize..NUM_PIXELS,
            1u8..=200u8,
            any::<bool>(),
            1u8..=200u8,
        )
            .prop_map(
                |(route_slot, pixel_idx, base_b_delta, cand_also_mutates, cand_delta)| {
                    DeFlakerAction::InjectBaseFlakePixel {
                        route_slot,
                        pixel_idx,
                        base_b_delta,
                        cand_also_mutates,
                        cand_delta,
                    }
                },
            ),
        (0usize..ROUTE_POOL.len(), any::<u16>(), any::<bool>()).prop_map(
            |(route_slot, salt, cand_also_changes)| DeFlakerAction::InjectBaseFlakeDom {
                route_slot,
                salt,
                cand_also_changes,
            }
        ),
        (
            0usize..ROUTE_POOL.len(),
            any::<bool>(),
            0u8..=6u8,
            any::<bool>(),
        )
            .prop_map(|(route_slot, in_base_b, err_id, cand_repeats_from_union)| {
                DeFlakerAction::InjectBaseFlakeConsole {
                    route_slot,
                    in_base_b,
                    err_id,
                    cand_repeats_from_union,
                }
            },),
        (
            0usize..ROUTE_POOL.len(),
            0usize..NUM_PIXELS,
            0usize..4usize,
            1u8..=200u8,
        )
            .prop_map(|(route_slot, pixel_idx, channel, delta)| {
                DeFlakerAction::InjectCandidatePixelMutation {
                    route_slot,
                    pixel_idx,
                    channel,
                    delta,
                }
            }),
        (0usize..ROUTE_POOL.len(), 100u16..=999u16).prop_map(|(route_slot, err_id)| {
            DeFlakerAction::InjectCandidateNewConsoleError { route_slot, err_id }
        }),
        (0usize..ROUTE_POOL.len(), 0usize..=2, 0usize..=2, 0usize..=3).prop_map(
            |(route_slot, base_a_unmatched, base_b_unmatched, cand_unmatched)| {
                DeFlakerAction::InjectNetworkViolation {
                    route_slot,
                    base_a_unmatched,
                    base_b_unmatched,
                    cand_unmatched,
                }
            },
        ),
        (0usize..ROUTE_POOL.len())
            .prop_map(|route_slot| DeFlakerAction::ResetRouteToClean { route_slot }),
        (0u64..=3u64)
            .prop_map(|max_pixel_diff| DeFlakerAction::UpdatePolicyBudget { max_pixel_diff }),
        Just(DeFlakerAction::TogglePreDecodedRgba),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_deflaker_multi_route_twin_fork_triage_matches_oracle(
        initial_budget in 0u64..=2u64,
        actions in proptest::collection::vec(arb_deflaker_action(), 8..=22),
    ) {
        let mut oracle = DeFlakerOracle::new(initial_budget);

        for action in &actions {
            oracle.apply(action);

            let policy = oracle.policy();
            let (b1_caps, b2_caps, cand_caps) = oracle.build_all_captures();

            // Verify `diff_stable_region_rgba` directly for every route.
            for triple in &oracle.routes {
                let actual_stable = diff_stable_region_rgba(
                    &triple.base_a_rgba,
                    &triple.base_b_rgba,
                    &triple.cand_rgba,
                )
                .expect("diff_stable_region_rgba");
                let expected_stable = triple
                    .base_a_rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(triple.base_b_rgba.as_chunks::<4>().0.iter())
                    .zip(triple.cand_rgba.as_chunks::<4>().0.iter())
                    .filter(|((a, b), c)| a == b && c != a)
                    .count() as u64;
                prop_assert_eq!(actual_stable, expected_stable);
            }

            // 1. Evaluate WITH Twin-Fork Base-2.
            let report_twin = evaluate_twin_fork_browser_proof(
                &policy,
                &b1_caps,
                Some(&b2_caps),
                &cand_caps,
            )
            .expect("twin-fork proof evaluation");
            let expected_twin = oracle.predict(&b1_caps, Some(&b2_caps), &cand_caps);
            assert_report_matches_oracle(&report_twin, &expected_twin);

            // 2. Evaluate WITHOUT Base-2 (single-base mode must never quarantine flakes).
            let report_single = evaluate_twin_fork_browser_proof(
                &policy,
                &b1_caps,
                None,
                &cand_caps,
            )
            .expect("single-base proof evaluation");
            let expected_single = oracle.predict(&b1_caps, None, &cand_caps);
            prop_assert_eq!(report_single.flakes_quarantined, 0);
            assert_report_matches_oracle(&report_single, &expected_single);
        }
    }
}

// ===========================================================================
// 2. CdpClient WebSocket Command/Event Interleaving State Machine MBT
// ===========================================================================

#[derive(Debug, Clone)]
enum InjectedEvent {
    ConsoleError(String),
    ConsoleAssert(String),
    ConsoleLogIgnored(String),
    ExceptionThrown(String),
    UnknownNoise(String),
    FetchFavicon { req_id: String },
    FetchStubbed { req_id: String, path: String },
    FetchAllowedOrigin { req_id: String, path: String },
    FetchExternalBlocked { req_id: String, host: String },
}

#[derive(Debug, Clone)]
enum CommandOutcomeSpec {
    OkValue(u64),
    CdpError { code: i64, message: String },
}

#[derive(Debug, Clone)]
struct CommandSpec {
    method: String,
    tag: u64,
    outcome: CommandOutcomeSpec,
}

#[derive(Debug, Clone)]
struct CdpRound {
    /// Commands sent concurrently in this round.
    commands: Vec<CommandSpec>,
    /// Whether the server reverses response order relative to arrival order.
    reverse_responses: bool,
    /// Spontaneous events injected before and between command responses.
    events: Vec<InjectedEvent>,
    /// Whether to inject a malformed/non-JSON frame and an unknown-ID response as noise.
    inject_protocol_noise: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ObservedFetchResponse {
    Fulfill {
        request_id: String,
        response_code: u16,
        body_utf8: String,
    },
    Continue {
        request_id: String,
    },
    Fail {
        request_id: String,
        error_reason: String,
    },
}

#[derive(Debug, Default)]
struct CdpProtocolOracle {
    expected_fetch_responses: HashMap<String, ObservedFetchResponse>,
    expected_console_errors: Vec<String>,
    expected_unmatched_network: usize,
    total_commands_ok: usize,
    total_commands_err: usize,
}

impl CdpProtocolOracle {
    fn record_event(
        &mut self,
        ev: &InjectedEvent,
        stubs: &BTreeMap<String, (u16, String)>,
        track_telemetry: bool,
    ) {
        match ev {
            InjectedEvent::ConsoleError(msg) | InjectedEvent::ConsoleAssert(msg) => {
                if track_telemetry {
                    self.expected_console_errors.push(msg.clone());
                }
            }
            InjectedEvent::ConsoleLogIgnored(_) | InjectedEvent::UnknownNoise(_) => {}
            InjectedEvent::ExceptionThrown(msg) => {
                if track_telemetry {
                    self.expected_console_errors.push(msg.clone());
                }
            }
            InjectedEvent::FetchFavicon { req_id } => {
                self.expected_fetch_responses.insert(
                    req_id.clone(),
                    ObservedFetchResponse::Fulfill {
                        request_id: req_id.clone(),
                        response_code: 204,
                        body_utf8: String::new(),
                    },
                );
            }
            InjectedEvent::FetchStubbed { req_id, path } => {
                let (code, body) = stubs.get(path).cloned().expect("stub exists");
                self.expected_fetch_responses.insert(
                    req_id.clone(),
                    ObservedFetchResponse::Fulfill {
                        request_id: req_id.clone(),
                        response_code: code,
                        body_utf8: body,
                    },
                );
            }
            InjectedEvent::FetchAllowedOrigin { req_id, .. } => {
                self.expected_fetch_responses.insert(
                    req_id.clone(),
                    ObservedFetchResponse::Continue {
                        request_id: req_id.clone(),
                    },
                );
            }
            InjectedEvent::FetchExternalBlocked { req_id, .. } => {
                self.expected_fetch_responses.insert(
                    req_id.clone(),
                    ObservedFetchResponse::Fail {
                        request_id: req_id.clone(),
                        error_reason: "BlockedByClient".to_string(),
                    },
                );
                if track_telemetry {
                    self.expected_unmatched_network += 1;
                }
            }
        }
    }
}

fn event_to_cdp_json(ev: &InjectedEvent, allowed_origin: &str) -> Value {
    match ev {
        InjectedEvent::ConsoleError(msg) => json!({
            "method": "Runtime.consoleAPICalled",
            "params": {
                "type": "error",
                "args": [{ "type": "string", "value": msg }]
            }
        }),
        InjectedEvent::ConsoleAssert(msg) => json!({
            "method": "Runtime.consoleAPICalled",
            "params": {
                "type": "assert",
                "args": [{ "type": "string", "value": msg }]
            }
        }),
        InjectedEvent::ConsoleLogIgnored(msg) => json!({
            "method": "Runtime.consoleAPICalled",
            "params": {
                "type": "log",
                "args": [{ "type": "string", "value": msg }]
            }
        }),
        InjectedEvent::ExceptionThrown(msg) => json!({
            "method": "Runtime.exceptionThrown",
            "params": {
                "exceptionDetails": {
                    "text": msg,
                    "exception": { "description": msg }
                }
            }
        }),
        InjectedEvent::UnknownNoise(name) => json!({
            "method": format!("CustomNoise.{name}"),
            "params": { "seq": 1 }
        }),
        InjectedEvent::FetchFavicon { req_id } => json!({
            "method": "Fetch.requestPaused",
            "params": {
                "requestId": req_id,
                "request": { "url": format!("{allowed_origin}/favicon.ico"), "method": "GET" }
            }
        }),
        InjectedEvent::FetchStubbed { req_id, path } => json!({
            "method": "Fetch.requestPaused",
            "params": {
                "requestId": req_id,
                "request": { "url": format!("{allowed_origin}{path}"), "method": "GET" }
            }
        }),
        InjectedEvent::FetchAllowedOrigin { req_id, path } => json!({
            "method": "Fetch.requestPaused",
            "params": {
                "requestId": req_id,
                "request": { "url": format!("{allowed_origin}{path}"), "method": "GET" }
            }
        }),
        InjectedEvent::FetchExternalBlocked { req_id, host } => json!({
            "method": "Fetch.requestPaused",
            "params": {
                "requestId": req_id,
                "request": { "url": format!("https://{host}/pixel.gif"), "method": "GET" }
            }
        }),
    }
}

fn parse_fetch_command(msg: &Value) -> Option<(String, ObservedFetchResponse)> {
    let method = msg.get("method").and_then(Value::as_str)?;
    let params = msg.get("params")?;
    let req_id = params.get("requestId").and_then(Value::as_str)?.to_string();
    match method {
        "Fetch.fulfillRequest" => {
            let code = params
                .get("responseCode")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u16;
            let body_b64 = params
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let decoded = BASE64_STANDARD
                .decode(body_b64)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            Some((
                req_id.clone(),
                ObservedFetchResponse::Fulfill {
                    request_id: req_id,
                    response_code: code,
                    body_utf8: decoded,
                },
            ))
        }
        "Fetch.continueRequest" => Some((
            req_id.clone(),
            ObservedFetchResponse::Continue { request_id: req_id },
        )),
        "Fetch.failRequest" => {
            let reason = params
                .get("errorReason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Some((
                req_id.clone(),
                ObservedFetchResponse::Fail {
                    request_id: req_id,
                    error_reason: reason,
                },
            ))
        }
        _ => None,
    }
}

fn arb_command_spec(round_idx: usize, cmd_idx: usize) -> impl Strategy<Value = CommandSpec> {
    let tag = (round_idx as u64) * 100 + (cmd_idx as u64) + 1;
    let method = prop_oneof![
        Just("Runtime.evaluate".to_string()),
        Just("DOM.getDocument".to_string()),
        Just("Page.getFrameTree".to_string()),
        Just("Emulation.setTimezoneOverride".to_string()),
        Just("Network.getCookies".to_string()),
    ];
    let outcome = prop_oneof![
        (1u64..=10_000u64).prop_map(CommandOutcomeSpec::OkValue),
        (-32603i64..=-32000i64, "[a-zA-Z0-9 _-]{3,16}")
            .prop_map(|(code, message)| { CommandOutcomeSpec::CdpError { code, message } }),
    ];
    (method, outcome).prop_map(move |(method, outcome)| CommandSpec {
        method,
        tag,
        outcome,
    })
}

fn arb_injected_event(seq_prefix: String) -> impl Strategy<Value = InjectedEvent> {
    prop_oneof![
        "[a-z0-9_-]{3,12}".prop_map(|s| InjectedEvent::ConsoleError(format!("err:{s}"))),
        "[a-z0-9_-]{3,12}".prop_map(|s| InjectedEvent::ConsoleAssert(format!("assert:{s}"))),
        "[a-z0-9_-]{3,12}".prop_map(|s| InjectedEvent::ConsoleLogIgnored(format!("log:{s}"))),
        "[a-z0-9_-]{3,12}".prop_map(|s| InjectedEvent::ExceptionThrown(format!("exc:{s}"))),
        Just(InjectedEvent::UnknownNoise("PingEvent".to_string())),
        Just(InjectedEvent::FetchFavicon {
            req_id: format!("{seq_prefix}-fav")
        }),
        Just(InjectedEvent::FetchStubbed {
            req_id: format!("{seq_prefix}-stub"),
            path: "/api/stub".to_string(),
        }),
        Just(InjectedEvent::FetchAllowedOrigin {
            req_id: format!("{seq_prefix}-local"),
            path: "/assets/app.js".to_string(),
        }),
        Just(InjectedEvent::FetchExternalBlocked {
            req_id: format!("{seq_prefix}-ext"),
            host: "tracker.invalid".to_string(),
        }),
    ]
}

fn arb_cdp_rounds() -> impl Strategy<Value = (Vec<CdpRound>, Vec<InjectedEvent>)> {
    let rounds_strat = (1usize..=4usize).prop_flat_map(|num_rounds| {
        let mut round_strats = Vec::with_capacity(num_rounds);
        for r in 0..num_rounds {
            let rs = (
                1usize..=4usize,
                any::<bool>(),
                0usize..=4usize,
                any::<bool>(),
            )
                .prop_flat_map(move |(n_cmds, rev, n_ev, noise)| {
                    let cmds: Vec<_> = (0..n_cmds).map(|c| arb_command_spec(r, c)).collect();
                    let evs: Vec<_> = (0..n_ev)
                        .map(|e| arb_injected_event(format!("r{r}-e{e}")))
                        .collect();
                    (cmds, Just(rev), evs, Just(noise)).prop_map(
                        |(commands, reverse_responses, events, inject_protocol_noise)| CdpRound {
                            commands,
                            reverse_responses,
                            events,
                            inject_protocol_noise,
                        },
                    )
                });
            round_strats.push(rs);
        }
        round_strats
    });

    // Final route-capture events injected during `Page.navigate` so we also verify
    // `RouteCapture.console_errors` and `RouteCapture.unmatched_network_requests` parity.
    let capture_events = (1usize..=6usize).prop_flat_map(|n| {
        (0..n)
            .map(|i| arb_injected_event(format!("cap-{i}")))
            .collect::<Vec<_>>()
    });

    (rounds_strat, capture_events)
}

#[test]
fn mbt_cdp_client_command_event_interleaving_matches_oracle() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 20,
        failure_persistence: None,
        ..ProptestConfig::default()
    });

    let strategy = arb_cdp_rounds();
    runner
        .run(&strategy, |(rounds, capture_events)| {
            rt.block_on(async move {
                run_cdp_interleaving_case(rounds, capture_events).await;
            });
            Ok(())
        })
        .expect("CDP interleaving MBT must pass all cases");
}

async fn run_cdp_interleaving_case(rounds: Vec<CdpRound>, capture_events: Vec<InjectedEvent>) {
    let allowed_origin = "http://127.0.0.1:4100".to_string();
    let mut stubs = BTreeMap::new();
    stubs.insert(
        "/api/stub".to_string(),
        (201u16, r#"{"stub":"ok"}"#.to_string()),
    );

    let mut oracle = CdpProtocolOracle::default();
    let observed_fetches: Arc<Mutex<HashMap<String, ObservedFetchResponse>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let observed_fetches_srv = Arc::clone(&observed_fetches);

    // Precompute expected outcomes by tag for server lookup.
    let mut outcome_by_tag: HashMap<u64, CommandOutcomeSpec> = HashMap::new();
    for round in &rounds {
        for cmd in &round.commands {
            outcome_by_tag.insert(cmd.tag, cmd.outcome.clone());
        }
        for ev in &round.events {
            oracle.record_event(ev, &stubs, false);
        }
    }
    for ev in &capture_events {
        oracle.record_event(ev, &stubs, true);
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let addr = listener.local_addr().expect("local addr");
    let ws_url = format!("ws://{addr}/devtools/page/mbt");

    let rounds_srv = rounds.clone();
    let capture_events_srv = capture_events.clone();
    let origin_srv = allowed_origin.clone();

    // Valid 4x4 PNG for `Page.captureScreenshot`.
    let sample_rgba = [12, 34, 56, 255].repeat(NUM_PIXELS);
    let sample_png = encode_rgba_to_png(IMG_W, IMG_H, &sample_rgba).expect("encode png");
    let sample_png_b64 = BASE64_STANDARD.encode(&sample_png);

    let server_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept tcp");
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("accept ws");

        // Phase 1: Interleaved command rounds with out-of-order responses + spontaneous events.
        for round in &rounds_srv {
            let mut buffered: Vec<(u64, u64)> = Vec::with_capacity(round.commands.len());
            while buffered.len() < round.commands.len() {
                let Some(Ok(Message::Text(text))) = ws.next().await else {
                    panic!("unexpected ws close in round");
                };
                let val: Value = serde_json::from_str(&text).expect("valid client json");
                if let Some((req_id, resp)) = parse_fetch_command(&val) {
                    observed_fetches_srv.lock().unwrap().insert(req_id, resp);
                    continue;
                }
                let id = val.get("id").and_then(Value::as_u64).expect("cmd id");
                let tag = val
                    .get("params")
                    .and_then(|p| p.get("tag"))
                    .and_then(Value::as_u64)
                    .expect("cmd tag");
                buffered.push((id, tag));
            }

            if round.reverse_responses {
                buffered.reverse();
            }

            // Inject protocol noise before responses if requested.
            if round.inject_protocol_noise {
                let _ = ws.send(Message::Text("not-json-at-all{{{".into())).await;
                let unknown = json!({ "id": 999_999u64, "result": { "ghost": true } });
                let _ = ws.send(Message::Text(unknown.to_string().into())).await;
            }

            // Interleave events and command responses.
            let mut ev_iter = round.events.iter();
            if let Some(ev) = ev_iter.next() {
                let frame = event_to_cdp_json(ev, &origin_srv);
                let _ = ws.send(Message::Text(frame.to_string().into())).await;
            }

            for (id, tag) in buffered {
                let reply = match outcome_by_tag.get(&tag).expect("known tag") {
                    CommandOutcomeSpec::OkValue(v) => json!({
                        "id": id,
                        "result": { "tag": tag, "value": v }
                    }),
                    CommandOutcomeSpec::CdpError { code, message } => json!({
                        "id": id,
                        "error": { "code": code, "message": message }
                    }),
                };
                let _ = ws.send(Message::Text(reply.to_string().into())).await;

                if let Some(ev) = ev_iter.next() {
                    let frame = event_to_cdp_json(ev, &origin_srv);
                    let _ = ws.send(Message::Text(frame.to_string().into())).await;
                }
            }

            for ev in ev_iter {
                let frame = event_to_cdp_json(ev, &origin_srv);
                let _ = ws.send(Message::Text(frame.to_string().into())).await;
            }
        }

        // Drain Phase 1 trailing events by acknowledging `Mbt.phase1Barrier`.
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(text) = msg else {
                continue;
            };
            let val: Value = serde_json::from_str(&text).expect("valid json");
            if let Some((req_id, resp)) = parse_fetch_command(&val) {
                observed_fetches_srv.lock().unwrap().insert(req_id, resp);
                continue;
            }
            if val.get("method").and_then(Value::as_str) == Some("Mbt.phase1Barrier") {
                let id = val.get("id").and_then(Value::as_u64).expect("barrier id");
                let _ = ws
                    .send(Message::Text(
                        json!({ "id": id, "result": { "barrier": true } })
                            .to_string()
                            .into(),
                    ))
                    .await;
                break;
            }
        }

        // Phase 2: Drive a full `capture_route` cycle, injecting `capture_events_srv`
        // during `Page.navigate` and collecting every client `Fetch.*` response.
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(text) = msg else {
                continue;
            };
            let val: Value = serde_json::from_str(&text).expect("valid json");
            if let Some((req_id, resp)) = parse_fetch_command(&val) {
                observed_fetches_srv.lock().unwrap().insert(req_id, resp);
                continue;
            }
            let Some(id) = val.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let method = val
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();

            match method {
                "Page.addScriptToEvaluateOnNewDocument" => {
                    let _ = ws
                        .send(Message::Text(
                            json!({ "id": id, "result": { "identifier": "preload-1" } })
                                .to_string()
                                .into(),
                        ))
                        .await;
                }
                "Page.navigate" => {
                    for ev in &capture_events_srv {
                        let frame = event_to_cdp_json(ev, &origin_srv);
                        let _ = ws.send(Message::Text(frame.to_string().into())).await;
                    }
                    let _ = ws
                        .send(Message::Text(
                            json!({ "id": id, "result": { "frameId": "main-frame" } })
                                .to_string()
                                .into(),
                        ))
                        .await;
                }
                "Runtime.evaluate" => {
                    let _ = ws
                        .send(Message::Text(
                            json!({
                                "id": id,
                                "result": { "result": { "value": "<html><body>mbt-ok</body></html>" } }
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                }
                "Page.captureScreenshot" => {
                    let _ = ws
                        .send(Message::Text(
                            json!({ "id": id, "result": { "data": sample_png_b64 } })
                                .to_string()
                                .into(),
                        ))
                        .await;
                }
                "Page.removeScriptToEvaluateOnNewDocument" => {
                    let _ = ws
                        .send(Message::Text(
                            json!({ "id": id, "result": {} }).to_string().into(),
                        ))
                        .await;
                }
                "Mbt.syncBarrier" => {
                    let _ = ws
                        .send(Message::Text(
                            json!({ "id": id, "result": { "synced": true } })
                                .to_string()
                                .into(),
                        ))
                        .await;
                    break;
                }
                _ => {
                    let _ = ws
                        .send(Message::Text(
                            json!({ "id": id, "result": {} }).to_string().into(),
                        ))
                        .await;
                }
            }
        }
    });

    let client = CdpClient::connect_with_stubs(&ws_url, stubs)
        .await
        .expect("connect cdp client")
        .with_command_timeout(Duration::from_secs(5));
    client.set_allowed_origin(Some(allowed_origin.clone()));

    // Execute all interleaved rounds concurrently per round.
    for round in &rounds {
        let mut futs = FuturesUnordered::new();
        for cmd in &round.commands {
            let client_ref = &client;
            futs.push(async move {
                let res = client_ref
                    .send_command(&cmd.method, json!({ "tag": cmd.tag }))
                    .await;
                (cmd, res)
            });
        }

        while let Some((cmd, res)) = futs.next().await {
            match (&cmd.outcome, res) {
                (CommandOutcomeSpec::OkValue(expected_val), Ok(actual)) => {
                    assert_eq!(actual.get("tag").and_then(Value::as_u64), Some(cmd.tag));
                    assert_eq!(
                        actual.get("value").and_then(Value::as_u64),
                        Some(*expected_val)
                    );
                    oracle.total_commands_ok += 1;
                }
                (
                    CommandOutcomeSpec::CdpError { code, message },
                    Err(BrowserError::CdpCommand {
                        method,
                        code: actual_code,
                        message: actual_msg,
                    }),
                ) => {
                    assert_eq!(method, cmd.method);
                    assert_eq!(actual_code, *code);
                    assert_eq!(actual_msg, *message);
                    oracle.total_commands_err += 1;
                }
                (expected, actual) => {
                    panic!("CDP correlation mismatch for `{}` (tag={}): expected {expected:?}, got {actual:?}", cmd.method, cmd.tag);
                }
            }
        }
    }

    // Synchronize so all trailing Phase 1 events are processed by the reader task
    // before `capture_route` resets session telemetry.
    let barrier = client
        .send_command("Mbt.phase1Barrier", json!({}))
        .await
        .expect("phase1 barrier");
    assert_eq!(barrier.get("barrier").and_then(Value::as_bool), Some(true));

    // Execute full `capture_route` to verify console error ordering and unmatched network accounting.
    let policy = BrowserPolicyConfig {
        routes: vec!["/mbt".to_string()],
        viewport_width: IMG_W,
        viewport_height: IMG_H,
        ..BrowserPolicyConfig::default()
    };
    let capture = client
        .capture_route(&allowed_origin, "/mbt", &policy, 1_700_000_000_000)
        .await
        .expect("capture_route");

    // Send a barrier command so all queued Fetch.* responses from the reader task flush to the server.
    let sync = client
        .send_command("Mbt.syncBarrier", json!({}))
        .await
        .expect("sync barrier");
    assert_eq!(sync.get("synced").and_then(Value::as_bool), Some(true));

    server_task.await.expect("server task finished cleanly");

    assert_eq!(capture.console_errors, oracle.expected_console_errors);
    assert_eq!(
        capture.unmatched_network_requests,
        oracle.expected_unmatched_network
    );

    let observed = observed_fetches.lock().unwrap();
    assert_eq!(
        observed.len(),
        oracle.expected_fetch_responses.len(),
        "every Fetch.requestPaused event must receive an exact Fetch.* response"
    );
    for (req_id, expected_resp) in &oracle.expected_fetch_responses {
        assert_eq!(
            observed.get(req_id),
            Some(expected_resp),
            "Fetch response mismatch for `{req_id}`"
        );
    }
    assert!(oracle.total_commands_ok + oracle.total_commands_err > 0);
}

#[tokio::test]
async fn mbt_cdp_client_wakes_all_pending_callers_on_abrupt_server_close() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let ws_url = format!("ws://{addr}/devtools/page/close");

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("ws accept");
        // Read 3 commands without replying, then abruptly close the WebSocket.
        for _ in 0..3 {
            let _ = ws.next().await;
        }
        let _ = ws.close(None).await;
    });

    let client = CdpClient::connect(&ws_url)
        .await
        .expect("connect")
        .with_command_timeout(Duration::from_secs(5));

    let (r1, r2, r3) = tokio::join!(
        client.send_command("Runtime.evaluate", json!({ "expression": "1" })),
        client.send_command("DOM.getDocument", json!({})),
        client.send_command("Page.getFrameTree", json!({})),
    );

    server.await.expect("server done");
    assert!(matches!(r1, Err(BrowserError::SessionClosed)));
    assert!(matches!(r2, Err(BrowserError::SessionClosed)));
    assert!(matches!(r3, Err(BrowserError::SessionClosed)));
}
