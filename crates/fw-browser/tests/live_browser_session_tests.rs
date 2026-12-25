//! Comprehensive integration and live headless Chrome tests for Subsystem 4:
//! 1. Pure-Rust RFC 1950/1951/2083 PNG codec (all 5 PNG filters + multi-block + Fixed/Dynamic
//!    Huffman DEFLATE + zip-bomb cap + `render_visual_diff_png` heatmap).
//! 2. Mode-5 `OrderedNetworkReplayer` two-lane FIFO ordering (`ParserOrScript` vs
//!    `RendererAsset` non-blocking independence, `/favicon.ico` exemption, 5 ms pacing)
//!    and `@playwright/test` TypeScript export (`export_playwright_test_ts`).
//! 3. Real live headless Chrome E2E (`discover_chromium_binary`, `BrowserSupervisor`,
//!    local Hyper `Base` & `Candidate` HTTP servers, `replay_user_session` DOM fill/click/assert
//!    with Huffman PNG -> RGBA decoding, and `prove_routes_with_live_browser` 0-px pass +
//!    `#22c55e` -> `#ef4444` button regression detection).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use fw_browser::{
    classify_network_lane, decode_png_to_rgba, discover_chromium_binary, encode_rgba_to_png,
    export_playwright_test_ts, prove_routes_with_live_browser, render_visual_diff_png,
    replay_user_session, zlib_decompress, BrowserError, BrowserSessionStep, BrowserSupervisor,
    CdpClient, NetworkLane, NetworkReplayMatch, OrderedNetworkReplayer, RecordedBrowserSession,
    RecordedNetworkEntry, DEFAULT_MODE5_PACING_MS, DIFF_HIGHLIGHT_RGBA, PNG_SIGNATURE,
};
use fw_protocol::{BrowserPolicyConfig, FlakeVerdict};
use http::{Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// 1. Pure-Rust PNG Codec, Filter Reconstruction & Visual Diff Heatmap Tests
// ---------------------------------------------------------------------------

fn crc32_for_test(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32_for_test(bytes: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in bytes {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    (s2 << 16) | s1
}

/// Encodes `"ForgewayForgewayForgewayForgeway"` using RFC 1950 zlib + RFC 1951 Type 1
/// Fixed Huffman codes and an LZ77 `(length=24, distance=8)` back-reference.
fn build_fixed_huffman_rle_zlib() -> Vec<u8> {
    struct BitWriter {
        bytes: Vec<u8>,
        cur: u8,
        used: u8,
    }
    impl BitWriter {
        fn write_lsb(&mut self, val: u32, count: u8) {
            for i in 0..count {
                let bit = ((val >> i) & 1) as u8;
                self.cur |= bit << self.used;
                self.used += 1;
                if self.used == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.used = 0;
                }
            }
        }
        fn write_huff_msb(&mut self, code: u32, len: u8) {
            for i in (0..len).rev() {
                let bit = ((code >> i) & 1) as u8;
                self.cur |= bit << self.used;
                self.used += 1;
                if self.used == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.used = 0;
                }
            }
        }
        fn finish(mut self) -> Vec<u8> {
            if self.used > 0 {
                self.bytes.push(self.cur);
            }
            self.bytes
        }
    }

    let mut bw = BitWriter {
        bytes: vec![0x78, 0x01],
        cur: 0,
        used: 0,
    };
    bw.write_lsb(1, 1); // BFINAL = 1
    bw.write_lsb(1, 2); // BTYPE = 01 (Fixed Huffman)
    for &lit in b"Forgeway" {
        // Literals 0..=143 have 8-bit codes starting at 0x30.
        bw.write_huff_msb(0x30 + u32::from(lit), 8);
    }
    // Length 24 -> symbol 270 (7-bit code `270 - 256 = 14`, base 23 + 2 extra bits `1`)
    bw.write_huff_msb(270 - 256, 7);
    bw.write_lsb(1, 2);
    // Distance 8 -> distance symbol 5 (5-bit code `5`, base 7 + 1 extra bit `1`)
    bw.write_huff_msb(5, 5);
    bw.write_lsb(1, 1);
    // End of block -> symbol 256 (7-bit code `0`)
    bw.write_huff_msb(0, 7);

    let mut out = bw.finish();
    out.extend_from_slice(&adler32_for_test(b"ForgewayForgewayForgewayForgeway").to_be_bytes());
    out
}

fn paeth_for_test(a: u8, b: u8, c: u8) -> u8 {
    let p = i32::from(a) + i32::from(b) - i32::from(c);
    let pa = (p - i32::from(a)).abs();
    let pb = (p - i32::from(b)).abs();
    let pc = (p - i32::from(c)).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Builds a synthetic PNG using an explicit filter (`0..=4`) per row to exercise every
/// RFC 2083 scanline reconstruction path (`None`, `Sub`, `Up`, `Average`, `Paeth`).
fn encode_custom_filtered_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let stride = (width as usize) * 4;
    let bpp = 4usize;
    let mut raw = Vec::with_capacity((height as usize) * (stride + 1));
    let mut prev = vec![0u8; stride];

    for (row_idx, row) in rgba.chunks_exact(stride).enumerate() {
        let filter_type = (row_idx % 5) as u8;
        raw.push(filter_type);
        for i in 0..stride {
            let x = row[i];
            let a = if i >= bpp { row[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            let f = match filter_type {
                0 => x,
                1 => x.wrapping_sub(a),
                2 => x.wrapping_sub(b),
                3 => x.wrapping_sub(((u16::from(a) + u16::from(b)) >> 1) as u8),
                4 => x.wrapping_sub(paeth_for_test(a, b, c)),
                _ => unreachable!(),
            };
            raw.push(f);
        }
        prev.copy_from_slice(row);
    }

    let mut zlib = vec![0x78, 0x01, 0x01];
    let len = raw.len() as u16;
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32_for_test(&raw).to_be_bytes());

    let mut png = Vec::new();
    png.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    for (ctype, cdata) in [
        (b"IHDR", &ihdr[..]),
        (b"IDAT", &zlib[..]),
        (b"IEND", &[][..]),
    ] {
        png.extend_from_slice(&(cdata.len() as u32).to_be_bytes());
        png.extend_from_slice(ctype);
        png.extend_from_slice(cdata);
        png.extend_from_slice(&crc32_for_test(ctype, cdata).to_be_bytes());
    }
    png
}

#[test]
fn pure_rust_png_codec_decodes_all_five_filters_multiblock_huffman_and_heatmap() {
    // 1. Verify all 5 RFC 2083 scanline filters (None, Sub, Up, Average, Paeth) across 10 rows.
    let width = 8u32;
    let height = 10u32;
    let mut expected_rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            expected_rgba.extend_from_slice(&[
                ((x * 31 + y * 17) & 0xFF) as u8,
                ((x * 73 + y * 53 + 19) & 0xFF) as u8,
                ((x * 11 + y * 97 + 200) & 0xFF) as u8,
                if (x + y) % 3 == 0 { 192 } else { 255 },
            ]);
        }
    }

    let filtered_png = encode_custom_filtered_rgba_png(width, height, &expected_rgba);
    let decoded = decode_png_to_rgba(&filtered_png).expect("decode 5-filter PNG");
    assert_eq!(decoded.width, width);
    assert_eq!(decoded.height, height);
    assert_eq!(decoded.rgba, expected_rgba);

    // 2. Verify multi-block (> 65 KiB) PNG round-trip via `encode_rgba_to_png`.
    let big_w = 160u32;
    let big_h = 120u32; // 160 * 120 * 4 = 76,800 bytes (> 65,535 stored-block boundary)
    let mut big_rgba = Vec::with_capacity((big_w * big_h * 4) as usize);
    for idx in 0..(big_w * big_h) {
        big_rgba.extend_from_slice(&[
            (idx & 0xFF) as u8,
            ((idx >> 3) & 0xFF) as u8,
            ((idx >> 6) & 0xFF) as u8,
            255,
        ]);
    }
    let encoded_big = encode_rgba_to_png(big_w, big_h, &big_rgba).expect("encode multi-block PNG");
    let decoded_big = decode_png_to_rgba(&encoded_big).expect("decode multi-block PNG");
    assert_eq!(decoded_big.width, big_w);
    assert_eq!(decoded_big.height, big_h);
    assert_eq!(decoded_big.rgba, big_rgba);

    // 3. Verify RFC 1950 + RFC 1951 Fixed Huffman + LZ77 RLE decompression & zip-bomb cap.
    let expected_rle = b"ForgewayForgewayForgewayForgeway";
    let compressed_rle = build_fixed_huffman_rle_zlib();
    let inflated =
        zlib_decompress(&compressed_rle, 1024).expect("inflate Fixed Huffman + LZ77 RLE");
    assert_eq!(inflated, expected_rle);

    // Verify zip-bomb cap rejects output larger than `max_output`.
    let capped_err = zlib_decompress(&compressed_rle, 16);
    assert!(matches!(capped_err, Err(BrowserError::PngCodec(_))));

    // 4. Verify `render_visual_diff_png` heatmap pixel count and `[255, 0, 85, 255]` highlight.
    let mut cand_rgba = expected_rgba.clone();
    // Change 3 distinct pixels: pixel 0, pixel 15, pixel 79.
    for px_idx in [0usize, 15, 79] {
        cand_rgba[px_idx * 4] ^= 0xFF;
    }
    let (diff_pixels, heatmap_png) =
        render_visual_diff_png(width, height, &expected_rgba, &cand_rgba)
            .expect("render visual diff heatmap");
    assert_eq!(diff_pixels, 3);

    let heatmap_decoded = decode_png_to_rgba(&heatmap_png).expect("decode heatmap PNG");
    assert_eq!(heatmap_decoded.width, width);
    assert_eq!(heatmap_decoded.height, height);
    for px_idx in [0usize, 15, 79] {
        assert_eq!(
            &heatmap_decoded.rgba[px_idx * 4..px_idx * 4 + 4],
            &DIFF_HIGHLIGHT_RGBA
        );
    }
    // Identical pixel 1 must be dimmed grayscale (`R == G == B` and `A == 255`).
    let unchanged = &heatmap_decoded.rgba[4..8];
    assert_eq!(unchanged[0], unchanged[1]);
    assert_eq!(unchanged[1], unchanged[2]);
    assert_eq!(unchanged[3], 255);
}

// ---------------------------------------------------------------------------
// 2. Mode-5 Two-Lane OrderedNetworkReplayer & Playwright TS Export Tests
// ---------------------------------------------------------------------------

#[test]
fn mode5_ordered_network_replayer_decouples_lanes_paces_5ms_and_exports_playwright_ts() {
    assert_eq!(classify_network_lane("/favicon.ico", Some("image")), None);
    assert_eq!(
        classify_network_lane("http://127.0.0.1:3000/favicon.ico", None),
        None
    );
    assert_eq!(
        classify_network_lane("/static/hero.png", Some("image")),
        Some(NetworkLane::RendererAsset)
    );
    assert_eq!(
        classify_network_lane("/fonts/inter.woff2", Some("font")),
        Some(NetworkLane::RendererAsset)
    );
    assert_eq!(
        classify_network_lane("/api/quote", Some("fetch")),
        Some(NetworkLane::ParserOrScript)
    );

    // Record `/static/hero.png` (RendererAsset) BEFORE `/api/quote` (ParserOrScript)
    // to prove Mode-5 two-lane independence: `/api/quote` must NOT block behind `/static/hero.png`!
    let entries = vec![
        RecordedNetworkEntry::new("/favicon.ico", "GET", "image", 204, "image/x-icon", ""),
        RecordedNetworkEntry::new(
            "/static/hero.png",
            "GET",
            "image",
            200,
            "image/png",
            "HERO_BYTES",
        ),
        RecordedNetworkEntry::new(
            "/api/quote",
            "GET",
            "fetch",
            200,
            "application/json",
            r#"{"unitPrice":25}"#,
        ),
        RecordedNetworkEntry::new(
            "/api/checkout",
            "POST",
            "xhr",
            200,
            "application/json",
            r#"{"ok":true}"#,
        ),
        RecordedNetworkEntry::new(
            "/fonts/ui.woff2",
            "GET",
            "font",
            200,
            "font/woff2",
            "FONT_BYTES",
        ),
    ];

    let mut replayer = OrderedNetworkReplayer::new(entries.clone());
    assert_eq!(replayer.pacing_gap_ms(), DEFAULT_MODE5_PACING_MS);
    assert_eq!(replayer.pacing_gap_ms(), 5);
    assert_eq!(replayer.remaining_in_lane(NetworkLane::ParserOrScript), 2);
    assert_eq!(replayer.remaining_in_lane(NetworkLane::RendererAsset), 2);

    // 1. `/favicon.ico` is exempt at any point without incrementing dispatched_count.
    let fav = replayer.dequeue_matching("GET", "http://127.0.0.1:4000/favicon.ico", Some("image"));
    assert!(matches!(fav, NetworkReplayMatch::ExemptFavicon(ref r) if r.status == 204));
    assert_eq!(replayer.dispatched_count(), 0);

    // 2. Request `/api/quote` (`ParserOrScript`) BEFORE `/static/hero.png` (`RendererAsset`)!
    let first = replayer.dequeue_matching("GET", "http://127.0.0.1:4000/api/quote", Some("fetch"));
    let NetworkReplayMatch::Matched(r1) = first else {
        panic!("expected ParserOrScript match without waiting on RendererAsset");
    };
    assert_eq!(r1.lane, Some(NetworkLane::ParserOrScript));
    assert_eq!(r1.body_utf8, r#"{"unitPrice":25}"#);
    assert_eq!(r1.pacing_delay_ms, 0);
    assert_eq!(r1.scheduled_release_ms, 0);

    // 3. Out-of-order within the SAME lane (`RendererAsset`: `/fonts/ui.woff2` before `/static/hero.png`)
    //    must be flagged as `LaneOrderMismatch`.
    let mismatch =
        replayer.dequeue_matching("GET", "http://127.0.0.1:4000/fonts/ui.woff2", Some("font"));
    assert!(matches!(
        mismatch,
        NetworkReplayMatch::LaneOrderMismatch {
            lane: NetworkLane::RendererAsset,
            ..
        }
    ));

    // 4. In-order `RendererAsset` (`/static/hero.png`), `ParserOrScript` (`/api/checkout`),
    //    and `RendererAsset` (`/fonts/ui.woff2`) dequeue cleanly with 5 ms pacing!
    let NetworkReplayMatch::Matched(r2) = replayer.dequeue_matching(
        "GET",
        "http://127.0.0.1:4000/static/hero.png",
        Some("image"),
    ) else {
        panic!("expected hero.png match");
    };
    assert_eq!(r2.pacing_delay_ms, 5);
    assert_eq!(r2.scheduled_release_ms, 5);

    let NetworkReplayMatch::Matched(r3) =
        replayer.dequeue_matching("POST", "http://127.0.0.1:4000/api/checkout", Some("xhr"))
    else {
        panic!("expected checkout match");
    };
    assert_eq!(r3.pacing_delay_ms, 5);
    assert_eq!(r3.scheduled_release_ms, 10);

    let NetworkReplayMatch::Matched(r4) =
        replayer.dequeue_matching("GET", "http://127.0.0.1:4000/fonts/ui.woff2", Some("font"))
    else {
        panic!("expected font match");
    };
    assert_eq!(r4.pacing_delay_ms, 5);
    assert_eq!(r4.scheduled_release_ms, 15);
    assert!(replayer.is_drained());

    // 5. Validate `@playwright/test` TypeScript export.
    let session = RecordedBrowserSession {
        session_id: "checkout-qty-update".to_string(),
        seed: 0x4d41_4b45_4641_5354,
        fixed_epoch_ms: 1_700_000_000_000,
        viewport: (1280, 720),
        steps: vec![
            BrowserSessionStep::Navigate {
                path: "/".to_string(),
            },
            BrowserSessionStep::Fill {
                selector: "#qty".to_string(),
                value: "4".to_string(),
            },
            BrowserSessionStep::Click {
                selector: "#calc-btn".to_string(),
            },
            BrowserSessionStep::Evaluate {
                expression: "window.__lastCalcReady = true".to_string(),
            },
            BrowserSessionStep::AssertText {
                selector: "#total".to_string(),
                expected_substring: "$100".to_string(),
            },
            BrowserSessionStep::Screenshot {
                label: "order summary".to_string(),
            },
        ],
        recorded_network: entries,
    };

    let ts = export_playwright_test_ts(&session);
    assert!(ts.contains("import { test, expect } from '@playwright/test';"));
    assert!(ts.contains("test.use({ viewport: { width: 1280, height: 720 } });"));
    assert!(ts.contains(r#"test("checkout-qty-update", async ({ page }) => {"#));
    assert!(ts.contains(r#"await page.route("/api/quote""#));
    assert!(!ts.contains("/favicon.ico"));
    assert!(ts.contains(r##"await page.goto("/");"##));
    assert!(ts.contains(r##"await page.locator("#qty").fill("4");"##));
    assert!(ts.contains(r##"await page.locator("#calc-btn").click();"##));
    assert!(ts.contains(r##"await expect(page.locator("#total")).toContainText("$100");"##));
    assert!(ts.contains(r##"await expect(page).toHaveScreenshot("order-summary.png");"##));
}

// ---------------------------------------------------------------------------
// 3. Real Live Headless Chrome E2E Test (Supervisor + Session Replay + Proof)
// ---------------------------------------------------------------------------

struct LocalTestHttpServer {
    origin: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl LocalTestHttpServer {
    async fn start(button_bg_hex: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local test HTTP server");
        let addr = listener.local_addr().expect("local_addr");
        let origin = format!("http://{addr}");
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let html = Arc::new(format!(
            r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Forgeway Live Checkout</title>
  <style>
    html, body {{
      margin: 0;
      padding: 0;
      width: 100%;
      height: 100%;
      background: #0f172a;
      color: #f8fafc;
      font-family: sans-serif;
    }}
    .card {{
      margin: 40px;
      padding: 32px;
      width: 480px;
      background: #1e293b;
      border-radius: 12px;
    }}
    #qty {{
      font-size: 18px;
      padding: 8px 12px;
      width: 100px;
      background: #ffffff;
      color: #0f172a;
      border: 2px solid #64748b;
    }}
    #calc-btn {{
      display: inline-block;
      margin-left: 16px;
      padding: 16px 36px;
      font-size: 18px;
      font-weight: bold;
      color: #ffffff;
      background: {button_bg_hex};
      border: none;
      border-radius: 8px;
      cursor: pointer;
    }}
    #total {{
      margin-top: 24px;
      font-size: 28px;
      font-weight: bold;
    }}
  </style>
</head>
<body>
  <div class="card">
    <h1>Order Calculator</h1>
    <div>
      <input id="qty" type="number" value="1" />
      <button id="calc-btn" type="button">Update Total</button>
    </div>
    <div id="total">$25</div>
  </div>
  <script>
    document.getElementById("calc-btn").addEventListener("click", async () => {{
      let unitPrice = 25;
      try {{
        const res = await fetch("/api/pricing");
        if (res.ok) {{
          const data = await res.json();
          if (typeof data.unitPrice === "number") {{
            unitPrice = data.unitPrice;
          }}
        }}
      }} catch (_) {{}}
      const qty = Number(document.getElementById("qty").value || "0");
      document.getElementById("total").textContent = "Total: $" + (qty * unitPrice);
    }});
  </script>
</body>
</html>"#
        ));

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accept_res = listener.accept() => {
                        let Ok((stream, _)) = accept_res else { break; };
                        let page_html = Arc::clone(&html);
                        tokio::spawn(async move {
                            let io = TokioIo::new(stream);
                            let svc = service_fn(move |req: http::Request<Incoming>| {
                                let page_html = Arc::clone(&page_html);
                                async move {
                                    let resp = match req.uri().path() {
                                        "/favicon.ico" => Response::builder()
                                            .status(StatusCode::NO_CONTENT)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                        "/api/pricing" => Response::builder()
                                            .status(StatusCode::OK)
                                            .header("content-type", "application/json")
                                            .body(Full::new(Bytes::from_static(br#"{"unitPrice":25}"#)))
                                            .unwrap(),
                                        _ => Response::builder()
                                            .status(StatusCode::OK)
                                            .header("content-type", "text/html; charset=utf-8")
                                            .body(Full::new(Bytes::from(page_html.as_bytes().to_vec())))
                                            .unwrap(),
                                    };
                                    Ok::<_, Infallible>(resp)
                                }
                            });
                            let _ = http1::Builder::new().serve_connection(io, svc).await;
                        });
                    }
                }
            }
        });

        Self {
            origin,
            shutdown_tx: Some(shutdown_tx),
            task,
        }
    }

    async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.task.await;
    }
}

#[tokio::test]
async fn live_headless_chrome_replays_user_session_decodes_png_rgba_and_proves_ui_regressions() {
    let chrome_bin = discover_chromium_binary(None).expect(
        "discover_chromium_binary(None) must locate installed Chrome/Chromium on this host",
    );
    assert!(
        chrome_bin.exists(),
        "discovered binary '{}' must exist",
        chrome_bin.display()
    );

    let base_srv = LocalTestHttpServer::start("#22c55e").await;
    let cand_same_srv = LocalTestHttpServer::start("#22c55e").await;
    let cand_regressed_srv = LocalTestHttpServer::start("#ef4444").await;

    let policy = BrowserPolicyConfig {
        binary_path: Some(chrome_bin.to_string_lossy().into_owned()),
        viewport_width: 800,
        viewport_height: 600,
        seed: 0x4d41_4b45_4641_5354,
        max_pixel_diff: 0,
        routes: vec!["/".to_string()],
    };

    // Part A: Spawn live `BrowserSupervisor`, execute `replay_user_session` with Mode-5 network
    // entry + interactive `#qty` Fill + `#calc-btn` Click + `#total` AssertText + Screenshot!
    let mut supervisor = BrowserSupervisor::spawn(Some(&chrome_bin), (800, 600))
        .await
        .expect("spawn live headless Chrome supervisor");
    assert!(supervisor.page_ws_url().starts_with("ws://127.0.0.1:"));

    let session = RecordedBrowserSession {
        session_id: "live-order-calculator-e2e".to_string(),
        seed: policy.seed,
        fixed_epoch_ms: 1_700_000_000_000,
        viewport: (800, 600),
        steps: vec![
            BrowserSessionStep::Navigate {
                path: "/".to_string(),
            },
            BrowserSessionStep::Fill {
                selector: "#qty".to_string(),
                value: "4".to_string(),
            },
            BrowserSessionStep::Click {
                selector: "#calc-btn".to_string(),
            },
            BrowserSessionStep::AssertText {
                selector: "#total".to_string(),
                expected_substring: "Total: $120".to_string(),
            },
            BrowserSessionStep::Screenshot {
                label: "after-calc".to_string(),
            },
        ],
        // Mode-5 recorded API response overrides unitPrice=30 so 4 * 30 = $120!
        recorded_network: vec![RecordedNetworkEntry::new(
            "/api/pricing",
            "GET",
            "fetch",
            200,
            "application/json",
            r#"{"unitPrice":30}"#,
        )],
    };

    let cdp = CdpClient::connect(supervisor.page_ws_url())
        .await
        .expect("connect CdpClient to live Chrome page target");
    let replay_report = replay_user_session(&cdp, &base_srv.origin, &session, &policy)
        .await
        .expect("replay_user_session succeeds end-to-end on real Chrome");
    drop(cdp);
    supervisor.shutdown().await;

    assert!(replay_report.passed, "session replay should pass cleanly");
    assert_eq!(replay_report.steps_executed, 5);
    assert_eq!(replay_report.assertions_passed, 1);
    assert_eq!(replay_report.network_responses_replayed, 1);
    assert_eq!(replay_report.unmatched_network_requests, 0);
    assert_eq!(replay_report.captures.len(), 1);

    let shot = &replay_report.captures[0];
    assert!(shot.dom_html.contains("Total: $120"));
    assert!(shot.screenshot_bytes.starts_with(&PNG_SIGNATURE));
    let rgba = shot
        .rgba_pixels
        .as_ref()
        .expect("real Chrome Huffman PNG must decode into RouteCapture.rgba_pixels");
    let decoded_direct =
        decode_png_to_rgba(&shot.screenshot_bytes).expect("decode real Chrome PNG directly");
    assert_eq!(decoded_direct.width, 800);
    assert_eq!(decoded_direct.height, 600);
    assert_eq!(
        rgba.len(),
        (decoded_direct.width * decoded_direct.height * 4) as usize
    );
    // Verify real Chrome's first IDAT chunk used RFC 1951 Huffman compression (BTYPE 1 or 2).
    let idat_marker = shot
        .screenshot_bytes
        .windows(4)
        .position(|w| w == b"IDAT")
        .expect("PNG contains IDAT chunk");
    let first_deflate_header_byte = shot.screenshot_bytes[idat_marker + 4 + 2];
    let btype = (first_deflate_header_byte >> 1) & 0b11;
    assert!(
        matches!(btype, 1 | 2),
        "expected real Chrome PNG IDAT to use Fixed (1) or Dynamic (2) Huffman DEFLATE, got BTYPE={btype}"
    );

    // Part B: `prove_routes_with_live_browser` returns 0 pixel diff on identical Base vs Candidate!
    let identical_proof = prove_routes_with_live_browser(
        &policy,
        &base_srv.origin,
        &cand_same_srv.origin,
        BTreeMap::new(),
        1_700_000_000_000,
    )
    .await
    .expect("live browser Twin-Fork proof on identical servers");
    assert!(identical_proof.passed);
    assert_eq!(identical_proof.routes_checked, 1);
    assert_eq!(identical_proof.pixel_identical_routes, 1);
    assert_eq!(identical_proof.true_regressions, 0);
    assert_eq!(identical_proof.flakes_quarantined, 0);
    assert_eq!(identical_proof.route_proofs[0].diff_pixels, 0);
    assert_eq!(
        identical_proof.route_proofs[0].verdict,
        FlakeVerdict::DeterministicPass
    );

    // Part C: `prove_routes_with_live_browser` flags `true_regressions == 1` (`diff_pixels > 0`)
    // when Candidate changes `#calc-btn` background from `#22c55e` (green) to `#ef4444` (red)!
    let regression_proof = prove_routes_with_live_browser(
        &policy,
        &base_srv.origin,
        &cand_regressed_srv.origin,
        BTreeMap::new(),
        1_700_000_000_000,
    )
    .await
    .expect("live browser Twin-Fork proof on button color regression");
    assert!(!regression_proof.passed);
    assert_eq!(regression_proof.routes_checked, 1);
    assert_eq!(regression_proof.pixel_identical_routes, 0);
    assert_eq!(regression_proof.true_regressions, 1);
    assert_eq!(regression_proof.flakes_quarantined, 0);
    assert!(
        regression_proof.route_proofs[0].diff_pixels > 1_000,
        "button background color change (#22c55e -> #ef4444) must produce substantial true pixel diff, got {}",
        regression_proof.route_proofs[0].diff_pixels
    );
    assert_eq!(
        regression_proof.route_proofs[0].verdict,
        FlakeVerdict::TrueCandidateRegression
    );

    base_srv.shutdown().await;
    cand_same_srv.shutdown().await;
    cand_regressed_srv.shutdown().await;
}

#[tokio::test]
async fn live_browser_isolated_contexts_prevent_cookie_and_localstorage_bleed() {
    let chrome_bin = discover_chromium_binary(None)
        .expect("discover_chromium_binary(None) must locate installed Chrome/Chromium");

    // Serve a stateful page that mutates `localStorage` and `document.cookie` on first load
    // and renders whether prior state leaked into the current context.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stateful isolation server");
    let addr = listener.local_addr().expect("local_addr");
    let origin = format!("http://{addr}");
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

    let html = Arc::new(
        r#"<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8" /><title>Context Isolation Probe</title></head>
<body style="margin:0;background:#0f172a;color:#f8fafc;font-family:monospace;">
  <div id="state">loading</div>
  <script>
    const prevLs = localStorage.getItem("fw_isolation_probe");
    const prevCookie = document.cookie || "";
    const leaked = Boolean(prevLs) || prevCookie.includes("fw_cookie=leaked");
    document.getElementById("state").textContent = leaked
      ? "LEAKED:" + String(prevLs) + "|" + prevCookie
      : "CLEAN";
    localStorage.setItem("fw_isolation_probe", "mutated_by_previous_run");
    document.cookie = "fw_cookie=leaked; path=/";
  </script>
</body>
</html>"#
            .to_string(),
    );

    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { break; };
                    let page = Arc::clone(&html);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |_req: http::Request<Incoming>| {
                            let page = Arc::clone(&page);
                            async move {
                                let resp = Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "text/html; charset=utf-8")
                                    .body(Full::new(Bytes::from(page.as_bytes().to_vec())))
                                    .unwrap();
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    // 1. Direct verification via two `BrowserSupervisor::new_isolated_page()` contexts.
    let mut supervisor = BrowserSupervisor::spawn(Some(&chrome_bin), (640, 480))
        .await
        .expect("spawn BrowserSupervisor");
    let policy = BrowserPolicyConfig {
        binary_path: Some(chrome_bin.to_string_lossy().into_owned()),
        viewport_width: 640,
        viewport_height: 480,
        seed: 77,
        max_pixel_diff: 0,
        routes: vec!["/".to_string()],
    };

    let ctx_a = supervisor
        .new_isolated_page()
        .await
        .expect("create isolated context A");
    let cap_a = {
        let cdp = CdpClient::connect(&ctx_a.ws_url).await.expect("connect A");
        cdp.capture_route(&origin, "/", &policy, 1_700_000_000_000)
            .await
            .expect("capture context A")
    };
    assert!(
        cap_a.dom_html.contains(">CLEAN<"),
        "first isolated context must observe CLEAN storage, got: {}",
        cap_a.dom_html
    );

    let ctx_b = supervisor
        .new_isolated_page()
        .await
        .expect("create isolated context B");
    assert_ne!(
        ctx_a.browser_context_id, ctx_b.browser_context_id,
        "each isolated page must get a distinct BrowserContext ID"
    );
    let cap_b = {
        let cdp = CdpClient::connect(&ctx_b.ws_url).await.expect("connect B");
        cdp.capture_route(&origin, "/", &policy, 1_700_000_000_000)
            .await
            .expect("capture context B")
    };
    assert!(
        cap_b.dom_html.contains(">CLEAN<"),
        "second isolated context must NEVER see cookies/localStorage from context A, got: {}",
        cap_b.dom_html
    );

    let _ = supervisor
        .dispose_browser_context(&ctx_a.browser_context_id)
        .await;
    let _ = supervisor
        .dispose_browser_context(&ctx_b.browser_context_id)
        .await;
    supervisor.shutdown().await;

    // 2. Twin-Fork `prove_routes_with_live_browser` against the SAME stateful origin across
    //    Base-1, Base-2, and Candidate must observe CLEAN state in all three and pass 0-px!
    let proof = prove_routes_with_live_browser(
        &policy,
        &origin,
        &origin,
        BTreeMap::new(),
        1_700_000_000_000,
    )
    .await
    .expect("Twin-Fork proof on stateful origin with isolated browser contexts");
    assert!(proof.passed);
    assert_eq!(proof.pixel_identical_routes, 1);
    assert_eq!(proof.route_proofs[0].diff_pixels, 0);
    assert_eq!(
        proof.route_proofs[0].verdict,
        FlakeVerdict::DeterministicPass
    );

    let _ = shutdown_tx.send(());
    let _ = srv_task.await;
}
