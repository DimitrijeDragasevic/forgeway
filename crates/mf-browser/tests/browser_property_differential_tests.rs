use std::collections::VecDeque;

use mf_browser::{
    build_deterministic_preload_js, classify_network_lane, compare_rgba_buffers,
    decode_png_to_rgba, diff_captures, encode_rgba_to_png, NetworkLane, NetworkReplayMatch,
    OrderedNetworkReplayer, RecordedNetworkEntry, RouteCapture,
};
use mf_protocol::sha256_hex;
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
            .chunks_exact(4)
            .zip(b.chunks_exact(4))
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
}
