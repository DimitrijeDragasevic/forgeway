//! Deterministic RGBA pixel buffer and `RouteCapture` screenshot comparator.

use crate::cdp::RouteCapture;
use crate::BrowserError;

/// Counts exact `[r, g, b, a]` pixels that differ between two equal-sized RGBA buffers.
pub fn compare_rgba_buffers(base_rgba: &[u8], cand_rgba: &[u8]) -> Result<u64, BrowserError> {
    if base_rgba.len() != cand_rgba.len() {
        return Err(BrowserError::BufferSizeMismatch {
            base_len: base_rgba.len(),
            candidate_len: cand_rgba.len(),
        });
    }
    if !base_rgba.len().is_multiple_of(4) {
        return Err(BrowserError::UnalignedRgbaBuffer {
            len: base_rgba.len(),
        });
    }

    let diff_count = base_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(cand_rgba.as_chunks::<4>().0.iter())
        .filter(|(base_px, cand_px)| base_px != cand_px)
        .count() as u64;

    Ok(diff_count)
}

/// Computes a deterministic pixel/byte diff count between two `RouteCapture` artifacts:
/// - Returns `0` immediately when `base.png_sha256 == cand.png_sha256`.
/// - Otherwise, if both `rgba_pixels` buffers are populated and aligned to the same length,
///   returns the exact differing pixel count from [`compare_rgba_buffers`].
/// - Otherwise falls back to a deterministic byte-level difference count across
///   `screenshot_bytes` so compressed PNG captures without decoded RGBA still produce a
///   deterministic nonzero diff count.
#[must_use]
pub fn diff_captures(base: &RouteCapture, cand: &RouteCapture) -> u64 {
    if base.png_sha256 == cand.png_sha256 {
        return 0;
    }

    if let (Some(base_rgba), Some(cand_rgba)) = (&base.rgba_pixels, &cand.rgba_pixels) {
        if base_rgba.len() == cand_rgba.len() {
            if let Ok(pixel_diff) = compare_rgba_buffers(base_rgba, cand_rgba) {
                return pixel_diff;
            }
        }
    }

    let overlap = base.screenshot_bytes.len().min(cand.screenshot_bytes.len());
    let byte_diffs = base.screenshot_bytes[..overlap]
        .iter()
        .zip(&cand.screenshot_bytes[..overlap])
        .filter(|(a, b)| a != b)
        .count() as u64;
    let len_diff = base
        .screenshot_bytes
        .len()
        .abs_diff(cand.screenshot_bytes.len()) as u64;

    (byte_diffs + len_diff).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mf_protocol::sha256_hex;

    fn sample_capture(png_bytes: &[u8], rgba: Option<Vec<u8>>) -> RouteCapture {
        let html = "<html><body>ok</body></html>";
        RouteCapture {
            route: "/".to_string(),
            dom_html: html.to_string(),
            dom_sha256: sha256_hex(html.as_bytes()),
            screenshot_bytes: png_bytes.to_vec(),
            png_sha256: sha256_hex(png_bytes),
            rgba_pixels: rgba,
            console_errors: Vec::new(),
            unmatched_network_requests: 0,
        }
    }

    #[test]
    fn compare_rgba_buffers_counts_exact_differing_pixels() {
        let base = vec![
            10, 20, 30, 255, // px 0
            40, 50, 60, 255, // px 1
            70, 80, 90, 255, // px 2
        ];
        let mut cand = base.clone();
        assert_eq!(compare_rgba_buffers(&base, &cand).unwrap(), 0);

        cand[0] = 11; // px 0 red channel changed
        cand[11] = 128; // px 2 alpha channel changed
        assert_eq!(compare_rgba_buffers(&base, &cand).unwrap(), 2);
    }

    #[test]
    fn compare_rgba_buffers_rejects_mismatched_or_unaligned_slices() {
        assert!(matches!(
            compare_rgba_buffers(&[0, 0, 0, 255], &[0, 0, 0, 255, 1, 2, 3, 255]),
            Err(BrowserError::BufferSizeMismatch { .. })
        ));
        assert!(matches!(
            compare_rgba_buffers(&[0, 0, 0], &[0, 0, 0]),
            Err(BrowserError::UnalignedRgbaBuffer { len: 3 })
        ));
    }

    #[test]
    fn diff_captures_handles_sha_match_rgba_and_compressed_png_fallback() {
        let c1 = sample_capture(b"\x89PNG_A", None);
        let c2 = sample_capture(b"\x89PNG_A", None);
        assert_eq!(diff_captures(&c1, &c2), 0);

        let c3 = sample_capture(b"\x89PNG_B_LONGER", None);
        assert!(diff_captures(&c1, &c3) > 0);

        let rgba_a = vec![0, 0, 0, 255, 255, 255, 255, 255];
        let rgba_b = vec![0, 0, 0, 255, 255, 0, 255, 255];
        let with_rgba_a = sample_capture(b"png1", Some(rgba_a));
        let with_rgba_b = sample_capture(b"png2", Some(rgba_b));
        assert_eq!(diff_captures(&with_rgba_a, &with_rgba_b), 1);
    }
}
