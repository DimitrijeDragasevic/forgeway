use std::collections::VecDeque;
use std::ffi::OsString;

use mf_browser::{
    build_deterministic_preload_js, classify_network_lane, collect_sanitized_browser_env,
    compare_rgba_buffers, decode_png_to_rgba, diff_captures, diff_stable_region_rgba,
    encode_rgba_to_png, evaluate_twin_fork_browser_proof, export_playwright_test_ts,
    BrowserSessionStep, NetworkLane, NetworkReplayMatch, OrderedNetworkReplayer,
    RecordedBrowserSession, RecordedNetworkEntry, RouteCapture, SAFE_BROWSER_ENV_ALLOWLIST,
};
use mf_protocol::{sha256_hex, BrowserPolicyConfig, FlakeVerdict};
use proptest::prelude::*;

fn arb_rgba_image() -> impl Strategy<Value = (u32, u32, Vec<u8>)> {
    (1u32..=32u32, 1u32..=32u32).prop_flat_map(|(w, h)| {
        let len = (w as usize) * (h as usize) * 4;
        (
            Just(w),
            Just(h),
            proptest::collection::vec(any::<u8>(), len),
        )
    })
}

fn arb_equal_rgba_pair() -> impl Strategy<Value = (u32, u32, Vec<u8>, Vec<u8>)> {
    (1u32..=24u32, 1u32..=24u32).prop_flat_map(|(w, h)| {
        let len = (w as usize) * (h as usize) * 4;
        (
            Just(w),
            Just(h),
            proptest::collection::vec(any::<u8>(), len),
            proptest::collection::vec(any::<u8>(), len),
        )
    })
}

fn arb_mutated_image_pair() -> impl Strategy<Value = (u32, u32, Vec<u8>, Vec<u8>)> {
    (1u32..=24u32, 1u32..=24u32).prop_flat_map(|(w, h)| {
        let pixels = (w as usize) * (h as usize);
        let base_strat = proptest::collection::vec(any::<u8>(), pixels * 4);
        let mutations =
            proptest::collection::vec((0usize..pixels, 0usize..4usize, any::<u8>()), 0..=32);
        (Just(w), Just(h), base_strat, mutations).prop_map(|(w, h, base, muts)| {
            let mut cand = base.clone();
            for (px_idx, ch, val) in muts {
                cand[px_idx * 4 + ch] = val;
            }
            (w, h, base, cand)
        })
    })
}

fn make_route_capture(route: &str, png_bytes: Vec<u8>, rgba: Vec<u8>) -> RouteCapture {
    let html = "<html><body>fixture</body></html>";
    RouteCapture {
        route: route.to_string(),
        dom_html: html.to_string(),
        dom_sha256: sha256_hex(html.as_bytes()),
        png_sha256: sha256_hex(&png_bytes),
        screenshot_bytes: png_bytes,
        rgba_pixels: Some(rgba),
        console_errors: Vec::new(),
        unmatched_network_requests: 0,
    }
}

// ---------------------------------------------------------------------------
// Simple Two-Queue FIFO Reference Oracle for Mode-5 OrderedNetworkReplayer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum OracleAction {
    DequeueParser(usize),
    DequeueAsset(usize),
    RequestFavicon,
    RequestWrongOrder(NetworkLane),
}

struct ReferenceTwoQueueOracle {
    parser_q: VecDeque<RecordedNetworkEntry>,
    asset_q: VecDeque<RecordedNetworkEntry>,
    pacing_gap_ms: u64,
    dispatched: u64,
    last_release_ms: u64,
}

impl ReferenceTwoQueueOracle {
    fn new(entries: Vec<RecordedNetworkEntry>, pacing_gap_ms: u64) -> Self {
        let mut parser_q = VecDeque::new();
        let mut asset_q = VecDeque::new();
        for e in entries {
            if e.url.ends_with("/favicon.ico") {
                continue;
            }
            match classify_network_lane(&e.url, Some(&e.resource_type)) {
                Some(NetworkLane::ParserOrScript) => parser_q.push_back(e),
                Some(NetworkLane::RendererAsset) => asset_q.push_back(e),
                None => {}
            }
        }
        Self {
            parser_q,
            asset_q,
            pacing_gap_ms,
            dispatched: 0,
            last_release_ms: 0,
        }
    }

    fn dequeue(
        &mut self,
        method: &str,
        url: &str,
        resource_type: Option<&str>,
    ) -> NetworkReplayMatch {
        let Some(lane) = classify_network_lane(url, resource_type) else {
            return NetworkReplayMatch::ExemptFavicon(mf_browser::ScheduledNetworkResponse {
                lane: None,
                status: 204,
                content_type: "text/plain".to_string(),
                body_utf8: String::new(),
                pacing_delay_ms: 0,
                scheduled_release_ms: self.last_release_ms,
            });
        };

        let q = match lane {
            NetworkLane::ParserOrScript => &mut self.parser_q,
            NetworkLane::RendererAsset => &mut self.asset_q,
        };
        let Some(front) = q.front() else {
            return NetworkReplayMatch::LaneEmpty { lane };
        };
        if !front.method.eq_ignore_ascii_case(method) || front.url != url {
            return NetworkReplayMatch::LaneOrderMismatch {
                lane,
                expected_url: front.url.clone(),
                actual_url: url.to_string(),
            };
        }
        let item = q.pop_front().unwrap();
        let (delay, release) = if self.dispatched == 0 {
            (0, 0)
        } else {
            (
                self.pacing_gap_ms,
                self.last_release_ms + self.pacing_gap_ms,
            )
        };
        self.dispatched += 1;
        self.last_release_ms = release;
        NetworkReplayMatch::Matched(mf_browser::ScheduledNetworkResponse {
            lane: Some(lane),
            status: item.status,
            content_type: item.content_type,
            body_utf8: item.body_utf8,
            pacing_delay_ms: delay,
            scheduled_release_ms: release,
        })
    }
}

fn arb_network_scenario(
) -> impl Strategy<Value = (u64, Vec<RecordedNetworkEntry>, Vec<OracleAction>)> {
    (
        1u64..=20u64,
        1usize..=8usize,
        1usize..=8usize,
        proptest::collection::vec(0u8..=4u8, 4..=24),
    )
        .prop_map(|(pacing_ms, n_parser, n_asset, action_codes)| {
            let mut entries = Vec::new();
            // Interleave parser/script entries, renderer assets, and exempt favicon entries.
            for i in 0..n_parser.max(n_asset) {
                if i < n_parser {
                    entries.push(RecordedNetworkEntry::new(
                        format!("http://app.local/api/item-{i}"),
                        "GET",
                        "Fetch",
                        200,
                        "application/json",
                        format!("{{\"idx\":{i}}}"),
                    ));
                }
                if i == 0 {
                    entries.push(RecordedNetworkEntry::new(
                        "http://app.local/favicon.ico",
                        "GET",
                        "Image",
                        200,
                        "image/x-icon",
                        "ignored",
                    ));
                }
                if i < n_asset {
                    entries.push(RecordedNetworkEntry::new(
                        format!("http://app.local/static/img-{i}.png"),
                        "GET",
                        "Image",
                        200,
                        "image/png",
                        format!("png-body-{i}"),
                    ));
                }
            }

            let mut p_cursor = 0usize;
            let mut a_cursor = 0usize;
            let mut actions = Vec::new();
            for code in action_codes {
                match code {
                    0 => {
                        actions.push(OracleAction::DequeueParser(p_cursor));
                        if p_cursor < n_parser {
                            p_cursor += 1;
                        }
                    }
                    1 => {
                        actions.push(OracleAction::DequeueAsset(a_cursor));
                        if a_cursor < n_asset {
                            a_cursor += 1;
                        }
                    }
                    2 => actions.push(OracleAction::RequestFavicon),
                    3 => actions.push(OracleAction::RequestWrongOrder(NetworkLane::ParserOrScript)),
                    _ => actions.push(OracleAction::RequestWrongOrder(NetworkLane::RendererAsset)),
                }
            }
            // Drain any remaining entries from both lanes (possibly in reverse lane order to verify independence).
            while a_cursor < n_asset {
                actions.push(OracleAction::DequeueAsset(a_cursor));
                a_cursor += 1;
            }
            while p_cursor < n_parser {
                actions.push(OracleAction::DequeueParser(p_cursor));
                p_cursor += 1;
            }

            (pacing_ms, entries, actions)
        })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn png_codec_lossless_round_trip_for_arbitrary_dimensions_and_rgba(
        (width, height, rgba) in arb_rgba_image()
    ) {
        let encoded = encode_rgba_to_png(width, height, &rgba)
            .expect("encode_rgba_to_png must succeed for valid RGBA buffer");
        let decoded = decode_png_to_rgba(&encoded)
            .expect("decode_png_to_rgba must succeed on freshly encoded PNG");

        prop_assert_eq!(decoded.width, width);
        prop_assert_eq!(decoded.height, height);
        prop_assert_eq!(decoded.rgba, rgba);
    }

    #[test]
    fn compare_rgba_buffers_satisfies_identity_symmetry_and_manual_pixel_count(
        (_w, _h, a, b) in arb_equal_rgba_pair()
    ) {
        // Identity: diff(a, a) == 0 and diff(b, b) == 0
        prop_assert_eq!(compare_rgba_buffers(&a, &a).unwrap(), 0);
        prop_assert_eq!(compare_rgba_buffers(&b, &b).unwrap(), 0);

        // Symmetry: diff(a, b) == diff(b, a)
        let d_ab = compare_rgba_buffers(&a, &b).unwrap();
        let d_ba = compare_rgba_buffers(&b, &a).unwrap();
        prop_assert_eq!(d_ab, d_ba);

        // Manual pixel-by-pixel reference count
        let manual = a
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0.iter())
            .filter(|(pa, pb)| pa != pb)
            .count() as u64;
        prop_assert_eq!(d_ab, manual);
    }

    #[test]
    fn build_deterministic_preload_js_is_pure_and_distinct_across_seed_and_epoch(
        seed_a in any::<u64>(),
        seed_b in any::<u64>(),
        epoch_a in any::<i64>(),
        epoch_b in any::<i64>(),
    ) {
        // Purity: repeated calls with identical arguments produce byte-identical JS.
        let js_a1 = build_deterministic_preload_js(seed_a, epoch_a);
        let js_a2 = build_deterministic_preload_js(seed_a, epoch_a);
        prop_assert_eq!(&js_a1, &js_a2);

        // Distinctness: differing seed or epoch produces distinct preload scripts.
        let js_b = build_deterministic_preload_js(seed_b, epoch_b);
        if (seed_a, epoch_a) != (seed_b, epoch_b) {
            prop_assert_ne!(&js_a1, &js_b);
        } else {
            prop_assert_eq!(&js_a1, &js_b);
        }
    }

    #[test]
    fn differential_compare_rgba_buffers_matches_diff_captures_over_png_roundtrip(
        (width, height, base_rgba, cand_rgba) in arb_mutated_image_pair()
    ) {
        let direct_diff = compare_rgba_buffers(&base_rgba, &cand_rgba)
            .expect("direct compare_rgba_buffers");

        let base_png = encode_rgba_to_png(width, height, &base_rgba).expect("encode base png");
        let cand_png = encode_rgba_to_png(width, height, &cand_rgba).expect("encode cand png");
        let decoded_base = decode_png_to_rgba(&base_png).expect("decode base png");
        let decoded_cand = decode_png_to_rgba(&cand_png).expect("decode cand png");

        let base_cap = make_route_capture("/diff", base_png, decoded_base.rgba);
        let cand_cap = make_route_capture("/diff", cand_png, decoded_cand.rgba);

        let capture_diff = diff_captures(&base_cap, &cand_cap);
        prop_assert_eq!(
            capture_diff,
            direct_diff,
            "diff_captures on PNG-roundtripped captures must match compare_rgba_buffers exactly"
        );
    }

    #[test]
    fn differential_mode5_ordered_network_replayer_matches_two_queue_fifo_oracle(
        (pacing_ms, entries, actions) in arb_network_scenario()
    ) {
        let mut replayer = OrderedNetworkReplayer::new(entries.clone())
            .with_pacing_gap_ms(pacing_ms);
        let mut oracle = ReferenceTwoQueueOracle::new(entries, pacing_ms);

        // Initial lane capacities must match (and /favicon.ico was excluded from both lanes).
        prop_assert_eq!(
            replayer.remaining_in_lane(NetworkLane::ParserOrScript),
            oracle.parser_q.len()
        );
        prop_assert_eq!(
            replayer.remaining_in_lane(NetworkLane::RendererAsset),
            oracle.asset_q.len()
        );

        for action in actions {
            let (method, url, rt) = match action {
                OracleAction::DequeueParser(i) => (
                    "GET",
                    format!("http://app.local/api/item-{i}"),
                    Some("Fetch"),
                ),
                OracleAction::DequeueAsset(i) => (
                    "GET",
                    format!("http://app.local/static/img-{i}.png"),
                    Some("Image"),
                ),
                OracleAction::RequestFavicon => (
                    "GET",
                    "http://app.local/favicon.ico".to_string(),
                    Some("Image"),
                ),
                OracleAction::RequestWrongOrder(NetworkLane::ParserOrScript) => (
                    "GET",
                    "http://app.local/api/out-of-order-999".to_string(),
                    Some("Fetch"),
                ),
                OracleAction::RequestWrongOrder(NetworkLane::RendererAsset) => (
                    "GET",
                    "http://app.local/static/out-of-order-999.png".to_string(),
                    Some("Image"),
                ),
            };

            let actual = replayer.dequeue_matching(method, &url, rt);
            let expected = oracle.dequeue(method, &url, rt);
            prop_assert_eq!(&actual, &expected);

            // Verify favicon never consumes either lane or increments dispatched_count.
            if matches!(actual, NetworkReplayMatch::ExemptFavicon(_)) {
                prop_assert_eq!(replayer.dispatched_count(), oracle.dispatched);
            }

            prop_assert_eq!(
                replayer.remaining_in_lane(NetworkLane::ParserOrScript),
                oracle.parser_q.len()
            );
            prop_assert_eq!(
                replayer.remaining_in_lane(NetworkLane::RendererAsset),
                oracle.asset_q.len()
            );
            prop_assert_eq!(replayer.dispatched_count(), oracle.dispatched);
        }

        prop_assert!(replayer.is_drained());
        prop_assert!(oracle.parser_q.is_empty() && oracle.asset_q.is_empty());
    }

    #[test]
    fn export_playwright_test_ts_never_breaks_out_of_string_literals_for_arbitrary_inputs(
        session_id in ".*[\"'\\\\`\\(\\);\\n\\r\u{2028}\u{2029}].*|.{0,64}",
        expression in ".*[\"'\\\\`\\(\\);\\n\\r\u{2028}\u{2029}].*|.{0,96}",
        selector in ".{0,48}",
        value in ".{0,48}",
        label in ".{0,48}",
    ) {
        let session = RecordedBrowserSession {
            session_id,
            seed: 42,
            fixed_epoch_ms: 1_700_000_000_000,
            viewport: (1280, 720),
            steps: vec![
                BrowserSessionStep::Navigate { path: "/".to_string() },
                BrowserSessionStep::Fill { selector: selector.clone(), value: value.clone() },
                BrowserSessionStep::Evaluate { expression: expression.clone() },
                BrowserSessionStep::AssertText { selector, expected_substring: value },
                BrowserSessionStep::Screenshot { label },
            ],
            recorded_network: Vec::new(),
        };

        let ts = export_playwright_test_ts(&session);
        // Never interpolate raw expression directly into arrow function body.
        prop_assert!(!ts.contains("await page.evaluate(() => ("));
        // No unescaped U+2028 / U+2029 line terminators.
        let line_sep = '\u{2028}';
        let para_sep = '\u{2029}';
        prop_assert!(!ts.contains(line_sep));
        prop_assert!(!ts.contains(para_sep));

        // Exact Evaluate line must be single-line and its JSON argument must decode to `expression`.
        let eval_lines: Vec<&str> = ts
            .lines()
            .filter(|l| l.starts_with("  await page.evaluate("))
            .collect();
        prop_assert_eq!(eval_lines.len(), 1);
        let prefix = "  await page.evaluate((src) => (0, Function('return (' + src + ')'))(), ";
        let suffix = ");";
        prop_assert!(eval_lines[0].starts_with(prefix));
        prop_assert!(eval_lines[0].ends_with(suffix));
        let arg_json = &eval_lines[0][prefix.len()..eval_lines[0].len() - suffix.len()];
        let decoded: String = serde_json::from_str(arg_json)
            .expect("evaluate argument must parse as a single valid JSON string literal");
        prop_assert_eq!(decoded, expression);

        // Screenshot path must never contain `..`.
        let shot_line = ts
            .lines()
            .find(|l| l.contains("toHaveScreenshot("))
            .expect("screenshot line");
        prop_assert!(!shot_line.contains(".."));
    }

    #[test]
    fn deflaker_stable_region_mask_fails_iff_stable_pixels_diverge_beyond_budget(
        (width, height, base_1_rgba, cand_rgba) in arb_mutated_image_pair(),
        flaky_indices in proptest::collection::vec(0usize..64usize, 1..=8),
        max_pixel_diff in 0u64..=4u64,
    ) {
        let total_pixels = (width as usize) * (height as usize);
        let mut base_2_rgba = base_1_rgba.clone();
        for raw_idx in flaky_indices {
            let idx = raw_idx % total_pixels;
            // Mutate red channel so this pixel strictly flakes between Base-1 and Base-2.
            base_2_rgba[idx * 4] = base_2_rgba[idx * 4].wrapping_add(1);
        }

        let stable_diff = diff_stable_region_rgba(&base_1_rgba, &base_2_rgba, &cand_rgba)
            .expect("diff_stable_region_rgba");

        // Independent reference calculation of stable-region mismatches.
        let expected_stable_diff = base_1_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(base_2_rgba.as_chunks::<4>().0.iter())
            .zip(cand_rgba.as_chunks::<4>().0.iter())
            .filter(|((b1, b2), c)| b1 == b2 && c != b1)
            .count() as u64;
        prop_assert_eq!(stable_diff, expected_stable_diff);

        let b1_png = encode_rgba_to_png(width, height, &base_1_rgba).unwrap();
        let b2_png = encode_rgba_to_png(width, height, &base_2_rgba).unwrap();
        let c_png = encode_rgba_to_png(width, height, &cand_rgba).unwrap();

        let b1_cap = make_route_capture("/mask", b1_png, base_1_rgba);
        let b2_cap = make_route_capture("/mask", b2_png, base_2_rgba);
        let c_cap = make_route_capture("/mask", c_png, cand_rgba);

        let policy = BrowserPolicyConfig {
            max_pixel_diff,
            routes: vec!["/mask".to_string()],
            ..BrowserPolicyConfig::default()
        };
        let report = evaluate_twin_fork_browser_proof(&policy, &[b1_cap], Some(&[b2_cap]), &[c_cap])
            .expect("evaluate twin fork proof");

        if stable_diff > max_pixel_diff {
            prop_assert!(!report.passed);
            prop_assert_eq!(
                report.route_proofs[0].verdict,
                FlakeVerdict::TrueCandidateRegression
            );
        } else {
            prop_assert!(report.passed);
        }
    }

    #[test]
    fn sanitized_browser_env_never_passes_non_allowlisted_keys(
        extra_vars in proptest::collection::vec(("[A-Z_]{1,24}", ".{0,32}"), 0..=20)
    ) {
        let input: Vec<(OsString, OsString)> = extra_vars
            .into_iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect();
        let sanitized = collect_sanitized_browser_env(input);
        for (k, _) in sanitized {
            let name = k.to_str().expect("allowlisted keys are valid UTF-8");
            prop_assert!(SAFE_BROWSER_ENV_ALLOWLIST.contains(&name));
        }
    }
}
