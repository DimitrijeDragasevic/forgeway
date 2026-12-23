//! Slice 9 integration tests: multi-run browser session determinism proof
//! (`prove_session_determinism`) against real headless Chrome/Chromium serving a
//! dynamic HTML page driven by `Date.now()`, `Math.random()`, and `crypto.randomUUID()`.

use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use http::{Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_browser::{
    discover_chromium_binary, prove_session_determinism, BrowserError, BrowserSessionStep,
    RecordedBrowserSession,
};
use mf_protocol::BrowserPolicyConfig;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

struct DynamicClockRandomServer {
    origin: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl DynamicClockRandomServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local TcpListener for dynamic page");
        let addr = listener.local_addr().expect("listener local_addr");
        let origin = format!("http://{addr}");
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let html = Arc::new(
            r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Makefast Slice 9 Determinism Harness</title>
  <style>
    html, body {
      margin: 0;
      padding: 0;
      width: 100%;
      height: 100%;
      background: #0b1120;
      color: #f8fafc;
      font-family: monospace;
    }
    .panel {
      margin: 32px;
      padding: 24px;
      width: 560px;
      background: #1e293b;
      border: 2px solid #38bdf8;
      border-radius: 10px;
    }
    .metric {
      margin: 10px 0;
      font-size: 16px;
    }
    #resample-btn {
      margin-top: 12px;
      padding: 10px 20px;
      font-size: 15px;
      font-weight: bold;
      background: #22c55e;
      color: #052e16;
      border: none;
      border-radius: 6px;
    }
  </style>
</head>
<body>
  <div class="panel">
    <h1>Deterministic Session Proof</h1>
    <div id="clock" class="metric"></div>
    <div id="iso" class="metric"></div>
    <div id="rand" class="metric"></div>
    <div id="uuid" class="metric"></div>
    <div id="click-out" class="metric">pending</div>
    <button id="resample-btn" type="button">Resample</button>
  </div>
  <script>
    const initialNow = Date.now();
    const initialIso = new Date().toISOString();
    const initialRand = Math.random().toFixed(12);
    const initialUuid = (globalThis.crypto && typeof crypto.randomUUID === "function")
      ? crypto.randomUUID()
      : "no-crypto";

    document.getElementById("clock").textContent = "epoch_ms=" + initialNow;
    document.getElementById("iso").textContent = "iso=" + initialIso;
    document.getElementById("rand").textContent = "rand=" + initialRand;
    document.getElementById("uuid").textContent = "uuid=" + initialUuid;

    document.getElementById("resample-btn").addEventListener("click", () => {
      const clickNow = Date.now();
      const clickRand = Math.random().toFixed(12);
      document.getElementById("click-out").textContent =
        "clicked@" + clickNow + ":" + clickRand;
    });
  </script>
</body>
</html>"#
                .to_string(),
        );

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
                                    let resp = if req.uri().path() == "/favicon.ico" {
                                        Response::builder()
                                            .status(StatusCode::NO_CONTENT)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap()
                                    } else {
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header("content-type", "text/html; charset=utf-8")
                                            .body(Full::new(Bytes::from(page_html.as_bytes().to_vec())))
                                            .unwrap()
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
async fn prove_session_determinism_rejects_zero_runs_and_invalid_origin() {
    let session = RecordedBrowserSession {
        session_id: "validation-check".to_string(),
        seed: 42,
        fixed_epoch_ms: 1_700_000_000_000,
        viewport: (800, 600),
        steps: vec![BrowserSessionStep::Navigate {
            path: "/".to_string(),
        }],
        recorded_network: Vec::new(),
    };
    let policy = BrowserPolicyConfig::default();

    let err = prove_session_determinism(&session, "http://127.0.0.1:8080", 0, &policy)
        .await
        .expect_err("runs == 0 must fail");
    assert!(matches!(err, BrowserError::InvalidInput(_)));

    let err = prove_session_determinism(&session, "not-a-valid-origin", 2, &policy)
        .await
        .expect_err("missing scheme://host must fail");
    assert!(matches!(err, BrowserError::InvalidInput(_)));
}

#[tokio::test]
async fn slice9_prove_session_determinism_three_runs_identical_dom_and_png_on_dynamic_page() {
    let Some(chrome_bin) = discover_chromium_binary(None) else {
        assert!(
            std::env::var("MAKEFAST_REQUIRE_CHROME").as_deref() != Ok("1"),
            "MAKEFAST_REQUIRE_CHROME=1 is set, but no Chrome/Chromium binary was found"
        );
        eprintln!(
            "skipping slice9_prove_session_determinism_three_runs_identical_dom_and_png_on_dynamic_page: no Chrome/Chromium binary installed"
        );
        return;
    };

    let server = DynamicClockRandomServer::start().await;

    let policy = BrowserPolicyConfig {
        binary_path: Some(chrome_bin.to_string_lossy().into_owned()),
        viewport_width: 800,
        viewport_height: 600,
        seed: 0x4d41_4b45_4641_5354,
        max_pixel_diff: 0,
        routes: vec!["/".to_string()],
    };

    let session = RecordedBrowserSession {
        session_id: "slice9-date-now-math-random-determinism".to_string(),
        seed: 0x4d41_4b45_4641_5354,
        fixed_epoch_ms: 1_735_689_600_000,
        viewport: (800, 600),
        steps: vec![
            BrowserSessionStep::Navigate {
                path: "/".to_string(),
            },
            BrowserSessionStep::AssertText {
                selector: "#clock".to_string(),
                expected_substring: "epoch_ms=1735689600000".to_string(),
            },
            BrowserSessionStep::Click {
                selector: "#resample-btn".to_string(),
            },
            BrowserSessionStep::AssertText {
                selector: "#click-out".to_string(),
                expected_substring: "clicked@1735689600000:".to_string(),
            },
            BrowserSessionStep::Screenshot {
                label: "after-dynamic-resample".to_string(),
            },
        ],
        recorded_network: Vec::new(),
    };

    let report = prove_session_determinism(&session, &server.origin, 3, &policy)
        .await
        .expect("prove_session_determinism must succeed across 3 live Chrome runs");

    assert_eq!(report.session_id, session.session_id);
    assert_eq!(report.runs, 3);
    assert!(
        report.all_dom_identical,
        "all 3 runs must produce identical DOM hashes"
    );
    assert!(
        report.all_png_identical,
        "all 3 runs must produce identical PNG hashes"
    );
    assert!(
        report.console_errors.is_empty(),
        "unexpected console errors: {:?}",
        report.console_errors
    );
    assert!(
        report.passed,
        "determinism proof must pass when DOM and PNG hashes match across all 3 runs"
    );
    assert_eq!(report.dom_sha256.len(), 64);
    assert_eq!(report.png_sha256.len(), 64);

    // Confirm the page truly depends on the injected seed + epoch (different seed/epoch =>
    // different deterministic DOM hash, yet still repeatable across multiple runs).
    let mut alt_session = session.clone();
    alt_session.seed = 0xDEAD_BEEF_CAFE_BABE;
    alt_session.fixed_epoch_ms = 1_740_000_000_000;
    alt_session.steps = vec![
        BrowserSessionStep::Navigate {
            path: "/".to_string(),
        },
        BrowserSessionStep::AssertText {
            selector: "#clock".to_string(),
            expected_substring: "epoch_ms=1740000000000".to_string(),
        },
        BrowserSessionStep::Click {
            selector: "#resample-btn".to_string(),
        },
        BrowserSessionStep::AssertText {
            selector: "#click-out".to_string(),
            expected_substring: "clicked@1740000000000:".to_string(),
        },
        // Omit explicit Screenshot step here to verify auto-capture fallback works too.
    ];

    let alt_report = prove_session_determinism(&alt_session, &server.origin, 2, &policy)
        .await
        .expect("alternate seed/epoch determinism run succeeds");
    assert_eq!(alt_report.runs, 2);
    assert!(alt_report.all_dom_identical);
    assert!(alt_report.all_png_identical);
    assert!(alt_report.passed);
    assert_ne!(
        report.dom_sha256, alt_report.dom_sha256,
        "DOM digest must change when seed and fixed_epoch_ms change"
    );

    server.shutdown().await;
}
