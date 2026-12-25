//! Deterministic JavaScript preload builder and stock upstream
//! `chrome-headless-shell` flag construction.

/// Mixes a 64-bit seed using `SplitMix64` so every bit of `seed` avalanches into
/// the initial PRNG state.
#[must_use]
pub const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Builds a self-contained deterministic IIFE script for injection via
/// `Page.addScriptToEvaluateOnNewDocument`.
///
/// Deterministically overrides:
/// - `Math.random` using a `mulberry32` PRNG seeded via `splitmix64(seed)`,
/// - `crypto.getRandomValues` (and `crypto.randomUUID`) filled from the same seeded PRNG,
/// - `Date` constructor and `Date.now()` pinned at `fixed_epoch_ms`,
/// - `performance.now()` returning deterministic virtual ticks,
/// - CSS animation, transition, and blinking caret freeze (`caret-color: transparent !important;`).
#[must_use]
pub fn build_deterministic_preload_js(seed: u64, fixed_epoch_ms: i64) -> String {
    let mixed_lo = splitmix64(seed);
    let mixed_hi = splitmix64(mixed_lo);
    let seed_a = ((mixed_lo ^ (mixed_lo >> 32)) as u32) | 1;
    let seed_b = (mixed_hi ^ (mixed_hi >> 32)) as u32;
    let initial_state = seed_a ^ seed_b.rotate_left(13);

    format!(
        r#"(() => {{
  "use strict";
  if (globalThis.__FW_DETERMINISTIC_PRELOAD_APPLIED__) {{
    return;
  }}
  Object.defineProperty(globalThis, "__FW_DETERMINISTIC_PRELOAD_APPLIED__", {{
    value: true,
    configurable: false,
    enumerable: false,
    writable: false
  }});

  // Seed derived via splitmix64(0x{seed:016x}) -> mulberry32(0x{initial_state:08x})
  const FIXED_EPOCH_MS = {fixed_epoch_ms};
  let prngState = {initial_state} >>> 0;

  function mulberry32NextUint32() {{
    prngState = (prngState + 0x6D2B79F5) | 0;
    let t = Math.imul(prngState ^ (prngState >>> 15), 1 | prngState);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return (t ^ (t >>> 14)) >>> 0;
  }}

  function mulberry32Random() {{
    return mulberry32NextUint32() / 4294967296;
  }}

  Object.defineProperty(Math, "random", {{
    value: mulberry32Random,
    configurable: true,
    writable: true
  }});

  if (typeof globalThis.crypto === "object" && globalThis.crypto !== null) {{
    const deterministicGetRandomValues = function getRandomValues(target) {{
      if (!ArrayBuffer.isView(target) || target instanceof DataView) {{
        throw new TypeError("Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not of type 'ArrayBufferView'.");
      }}
      if (target.byteLength > 65536) {{
        const err = new Error("QuotaExceededError: byteLength exceeds 65536");
        err.name = "QuotaExceededError";
        throw err;
      }}
      const bytes = new Uint8Array(target.buffer, target.byteOffset, target.byteLength);
      let word = 0;
      for (let i = 0; i < bytes.length; i++) {{
        if ((i & 3) === 0) {{
          word = mulberry32NextUint32();
        }}
        bytes[i] = word & 0xff;
        word >>>= 8;
      }}
      return target;
    }};

    const deterministicRandomUUID = function randomUUID() {{
      const buf = new Uint8Array(16);
      deterministicGetRandomValues(buf);
      buf[6] = (buf[6] & 0x0f) | 0x40;
      buf[8] = (buf[8] & 0x3f) | 0x80;
      const hex = Array.from(buf, (b) => b.toString(16).padStart(2, "0"));
      return (
        hex.slice(0, 4).join("") + "-" +
        hex.slice(4, 6).join("") + "-" +
        hex.slice(6, 8).join("") + "-" +
        hex.slice(8, 10).join("") + "-" +
        hex.slice(10, 16).join("")
      );
    }};

    try {{
      Object.defineProperty(globalThis.crypto, "getRandomValues", {{
        value: deterministicGetRandomValues,
        configurable: true,
        writable: true
      }});
      Object.defineProperty(globalThis.crypto, "randomUUID", {{
        value: deterministicRandomUUID,
        configurable: true,
        writable: true
      }});
    }} catch (_) {{
      if (globalThis.Crypto && globalThis.Crypto.prototype) {{
        Object.defineProperty(globalThis.Crypto.prototype, "getRandomValues", {{
          value: deterministicGetRandomValues,
          configurable: true,
          writable: true
        }});
      }}
    }}
  }}

  const OrigDate = globalThis.Date;
  function DeterministicDate(...args) {{
    if (!new.target) {{
      return new OrigDate(FIXED_EPOCH_MS).toString();
    }}
    if (args.length === 0) {{
      return new OrigDate(FIXED_EPOCH_MS);
    }}
    return new OrigDate(...args);
  }}
  DeterministicDate.prototype = OrigDate.prototype;
  Object.setPrototypeOf(DeterministicDate, OrigDate);
  Object.defineProperty(DeterministicDate.prototype, "constructor", {{
    value: DeterministicDate,
    configurable: true,
    writable: true
  }});
  DeterministicDate.now = () => FIXED_EPOCH_MS;
  DeterministicDate.parse = OrigDate.parse.bind(OrigDate);
  DeterministicDate.UTC = OrigDate.UTC.bind(OrigDate);
  globalThis.Date = DeterministicDate;

  let virtualTickMs = 0;
  if (typeof globalThis.performance === "object" && globalThis.performance !== null) {{
    Object.defineProperty(globalThis.performance, "timeOrigin", {{
      get: () => FIXED_EPOCH_MS,
      configurable: true
    }});
    Object.defineProperty(globalThis.performance, "now", {{
      value: function now() {{
        const current = virtualTickMs;
        virtualTickMs += 1;
        return current;
      }},
      configurable: true,
      writable: true
    }});
  }}

  const FREEZE_STYLE_ID = "__fw_deterministic_freeze_style__";
  const FREEZE_CSS = [
    "*, *::before, *::after {{",
    "  animation-duration: 0s !important;",
    "  animation-delay: 0s !important;",
    "  animation-iteration-count: 1 !important;",
    "  transition-duration: 0s !important;",
    "  transition-delay: 0s !important;",
    "  caret-color: transparent !important;",
    "  scroll-behavior: auto !important;",
    "}}"
  ].join("\n");

  function injectFreezeStyle() {{
    const doc = globalThis.document;
    if (!doc || doc.getElementById(FREEZE_STYLE_ID)) {{
      return Boolean(doc && doc.getElementById(FREEZE_STYLE_ID));
    }}
    const parent = doc.head || doc.documentElement;
    if (!parent) {{
      return false;
    }}
    const style = doc.createElement("style");
    style.id = FREEZE_STYLE_ID;
    style.textContent = FREEZE_CSS;
    parent.appendChild(style);
    return true;
  }}

  if (!injectFreezeStyle() && typeof globalThis.addEventListener === "function") {{
    globalThis.addEventListener("DOMContentLoaded", injectFreezeStyle, {{ once: true }});
    if (typeof globalThis.MutationObserver === "function" && globalThis.document) {{
      const obs = new MutationObserver(() => {{
        if (injectFreezeStyle()) {{
          obs.disconnect();
        }}
      }});
      obs.observe(globalThis.document, {{ childList: true, subtree: true }});
    }}
  }}
}})();"#
    )
}

/// Produces the exact verified CLI flags for stock upstream `chrome-headless-shell`
/// deterministic rendering and BeginFrame control.
#[must_use]
pub fn build_headless_chromium_args(
    viewport: (u32, u32),
    remote_debugging_port: u16,
) -> Vec<String> {
    vec![
        "--headless".to_string(),
        "--deterministic-mode".to_string(),
        "--enable-begin-frame-control".to_string(),
        "--run-all-compositor-stages-before-draw".to_string(),
        "--disable-gpu".to_string(),
        "--use-gl=angle".to_string(),
        "--use-angle=swiftshader".to_string(),
        "--font-render-hinting=none".to_string(),
        "--hide-scrollbars".to_string(),
        format!("--window-size={}x{}", viewport.0, viewport.1),
        format!("--remote-debugging-port={remote_debugging_port}"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preload_js_contains_all_deterministic_overrides_and_changes_with_seed() {
        let js_a = build_deterministic_preload_js(0x4d41_4b45_4641_5354, 1_700_000_000_000);
        let js_b = build_deterministic_preload_js(0x4d41_4b45_4641_5355, 1_700_000_000_000);
        let js_a_repeat = build_deterministic_preload_js(0x4d41_4b45_4641_5354, 1_700_000_000_000);

        assert_eq!(js_a, js_a_repeat);
        assert_ne!(js_a, js_b);
        assert!(js_a.contains("mulberry32"));
        assert!(js_a.contains("splitmix64"));
        assert!(js_a.contains("Math, \"random\""));
        assert!(js_a.contains("getRandomValues"));
        assert!(js_a.contains("DeterministicDate"));
        assert!(js_a.contains("1700000000000"));
        assert!(js_a.contains("performance"));
        assert!(js_a.contains("caret-color: transparent !important;"));
    }

    #[test]
    fn chromium_args_match_verified_stock_headless_shell_flags() {
        let args = build_headless_chromium_args((1280, 720), 9222);
        let expected = vec![
            "--headless",
            "--deterministic-mode",
            "--enable-begin-frame-control",
            "--run-all-compositor-stages-before-draw",
            "--disable-gpu",
            "--use-gl=angle",
            "--use-angle=swiftshader",
            "--font-render-hinting=none",
            "--hide-scrollbars",
            "--window-size=1280x720",
            "--remote-debugging-port=9222",
        ];
        assert_eq!(args, expected);
    }
}
