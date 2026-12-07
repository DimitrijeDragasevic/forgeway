//! Pure-Rust, zero-`unsafe` RFC 1950 (zlib) + RFC 1951 (DEFLATE) + RFC 2083 (PNG)
//! decoder, encoder, and visual pixel-diff heatmap renderer.

use std::sync::OnceLock;

use crate::BrowserError;

/// Standard 8-byte PNG file signature (`\x89PNG\r\n\x1a\n`).
pub const PNG_SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";

/// Maximum decompressed output buffer size (64 MiB) guarding against zip-bombs.
pub const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of RFC 1951 DEFLATE blocks allowed in a single compressed stream.
pub const MAX_DEFLATE_BLOCKS: usize = 100_000;

/// Maximum RFC 2083 `tRNS` chunk payload length (at most 256 palette alpha entries).
pub const MAX_TRNS_CHUNK_LEN: usize = 256;

/// Highlight RGBA color (`[255, 0, 85, 255]`) painted on differing pixels in visual diff heatmaps.
pub const DIFF_HIGHLIGHT_RGBA: [u8; 4] = [255, 0, 85, 255];

const FAST_HUFFMAN_BITS: usize = 9;
const FAST_HUFFMAN_MASK: u64 = (1 << FAST_HUFFMAN_BITS) - 1;
const MAX_HUFFMAN_BITS: usize = 15;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];

const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];

const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Decoded 8-bit RGBA image produced by [`decode_png_to_rgba`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPng {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decodes a non-interlaced 8-bit PNG image (`grayscale`, `RGB`, `indexed`, `grayscale+alpha`,
/// or `RGBA`) into tightly packed 8-bit `[R, G, B, A]` pixels.
pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<DecodedPng, BrowserError> {
    if png_bytes.len() < PNG_SIGNATURE.len() || png_bytes[..8] != PNG_SIGNATURE {
        return Err(BrowserError::PngCodec(
            "invalid PNG file signature".to_string(),
        ));
    }

    let mut cursor = 8usize;
    let mut ihdr: Option<IhdrData> = None;
    let mut palette: Option<Vec<[u8; 3]>> = None;
    let mut trns: Option<Vec<u8>> = None;
    let mut idat_compressed = Vec::new();
    let mut seen_iend = false;

    while cursor < png_bytes.len() {
        if png_bytes.len() - cursor < 12 {
            return Err(BrowserError::PngCodec(
                "truncated PNG chunk header".to_string(),
            ));
        }

        let len = u32::from_be_bytes([
            png_bytes[cursor],
            png_bytes[cursor + 1],
            png_bytes[cursor + 2],
            png_bytes[cursor + 3],
        ]) as usize;
        let chunk_type: [u8; 4] = [
            png_bytes[cursor + 4],
            png_bytes[cursor + 5],
            png_bytes[cursor + 6],
            png_bytes[cursor + 7],
        ];
        let data_start = cursor + 8;
        let data_end = data_start
            .checked_add(len)
            .ok_or_else(|| BrowserError::PngCodec("PNG chunk length overflow".to_string()))?;
        let crc_end = data_end
            .checked_add(4)
            .ok_or_else(|| BrowserError::PngCodec("PNG chunk CRC offset overflow".to_string()))?;

        if crc_end > png_bytes.len() {
            return Err(BrowserError::PngCodec(
                "truncated PNG chunk payload".to_string(),
            ));
        }

        let chunk_data = &png_bytes[data_start..data_end];
        let expected_crc = u32::from_be_bytes([
            png_bytes[data_end],
            png_bytes[data_end + 1],
            png_bytes[data_end + 2],
            png_bytes[data_end + 3],
        ]);
        let actual_crc = crc32_chunk(&chunk_type, chunk_data);
        if actual_crc != expected_crc {
            return Err(BrowserError::PngCodec(format!(
                "CRC-32 mismatch in PNG chunk '{}'",
                String::from_utf8_lossy(&chunk_type)
            )));
        }

        cursor = crc_end;

        if ihdr.is_none() && &chunk_type != b"IHDR" {
            return Err(BrowserError::PngCodec(
                "first PNG chunk must be IHDR".to_string(),
            ));
        }

        match &chunk_type {
            b"IHDR" => {
                if ihdr.is_some() {
                    return Err(BrowserError::PngCodec(
                        "duplicate IHDR chunk in PNG".to_string(),
                    ));
                }
                ihdr = Some(parse_ihdr(chunk_data)?);
            }
            b"PLTE" => {
                if chunk_data.is_empty()
                    || !chunk_data.len().is_multiple_of(3)
                    || chunk_data.len() > 256 * 3
                {
                    return Err(BrowserError::PngCodec(
                        "invalid PLTE chunk length".to_string(),
                    ));
                }
                let entries = chunk_data
                    .chunks_exact(3)
                    .map(|c| [c[0], c[1], c[2]])
                    .collect();
                palette = Some(entries);
            }
            b"tRNS" => {
                if chunk_data.len() > MAX_TRNS_CHUNK_LEN {
                    return Err(BrowserError::PngCodec(format!(
                        "tRNS chunk length {} exceeds maximum {MAX_TRNS_CHUNK_LEN}",
                        chunk_data.len()
                    )));
                }
                trns = Some(chunk_data.to_vec());
            }
            b"IDAT" => {
                if idat_compressed
                    .len()
                    .checked_add(chunk_data.len())
                    .is_none_or(|total| total > MAX_DECOMPRESSED_BYTES)
                {
                    return Err(BrowserError::PngCodec(
                        "compressed IDAT stream exceeds safety limit".to_string(),
                    ));
                }
                idat_compressed.extend_from_slice(chunk_data);
            }
            b"IEND" => {
                if !chunk_data.is_empty() {
                    return Err(BrowserError::PngCodec(
                        "IEND chunk must have zero length".to_string(),
                    ));
                }
                seen_iend = true;
                break;
            }
            _ => {
                // Ignore ancillary chunks per RFC 2083.
            }
        }
    }

    let header =
        ihdr.ok_or_else(|| BrowserError::PngCodec("PNG missing IHDR chunk".to_string()))?;
    if !seen_iend {
        return Err(BrowserError::PngCodec("PNG missing IEND chunk".to_string()));
    }
    if idat_compressed.is_empty() {
        return Err(BrowserError::PngCodec(
            "PNG contains no IDAT image data".to_string(),
        ));
    }

    let bpp = header.bytes_per_pixel();
    let width_usize = header.width as usize;
    let height_usize = header.height as usize;

    let rgba_len = width_usize
        .checked_mul(height_usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| BrowserError::PngCodec("PNG RGBA dimensions overflow".to_string()))?;
    if rgba_len > MAX_DECOMPRESSED_BYTES {
        return Err(BrowserError::PngCodec(format!(
            "decoded RGBA image ({rgba_len} bytes) exceeds MAX_DECOMPRESSED_BYTES ({MAX_DECOMPRESSED_BYTES})"
        )));
    }

    let stride = width_usize
        .checked_mul(bpp)
        .ok_or_else(|| BrowserError::PngCodec("PNG scanline stride overflow".to_string()))?;
    let raw_row_len = stride
        .checked_add(1)
        .ok_or_else(|| BrowserError::PngCodec("PNG scanline length overflow".to_string()))?;
    let expected_raw_len = raw_row_len
        .checked_mul(height_usize)
        .ok_or_else(|| BrowserError::PngCodec("PNG raw buffer size overflow".to_string()))?;
    if expected_raw_len > MAX_DECOMPRESSED_BYTES {
        return Err(BrowserError::PngCodec(format!(
            "raw PNG scanlines ({expected_raw_len} bytes) exceed MAX_DECOMPRESSED_BYTES ({MAX_DECOMPRESSED_BYTES})"
        )));
    }

    let raw_scanlines = zlib_decompress(&idat_compressed, expected_raw_len)?;
    if raw_scanlines.len() != expected_raw_len {
        return Err(BrowserError::PngCodec(format!(
            "decompressed PNG scanline byte count mismatch: expected {expected_raw_len}, got {}",
            raw_scanlines.len()
        )));
    }

    let mut rgba = Vec::with_capacity(rgba_len);
    let mut prev_row = vec![0u8; stride];
    let mut curr_row = vec![0u8; stride];

    for row_idx in 0..height_usize {
        let row_offset = row_idx * raw_row_len;
        let filter_type = raw_scanlines[row_offset];
        let filtered = &raw_scanlines[row_offset + 1..row_offset + raw_row_len];

        unfilter_scanline(filter_type, bpp, filtered, &prev_row, &mut curr_row)?;
        expand_scanline_to_rgba(
            header.color_type,
            &curr_row,
            palette.as_deref(),
            trns.as_deref(),
            &mut rgba,
        )?;

        std::mem::swap(&mut prev_row, &mut curr_row);
    }

    Ok(DecodedPng {
        width: header.width,
        height: header.height,
        rgba,
    })
}

/// Encodes tightly packed 8-bit `[R, G, B, A]` pixels into a standards-compliant PNG file
/// using CRC-32 chunk framing, RFC 1950 zlibstored blocks, and Adler-32 verification.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, BrowserError> {
    if width == 0 || height == 0 {
        return Err(BrowserError::InvalidInput(
            "PNG width and height must be non-zero".to_string(),
        ));
    }

    let width_usize = width as usize;
    let height_usize = height as usize;
    let expected_rgba_len = width_usize
        .checked_mul(height_usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| BrowserError::InvalidInput("PNG RGBA buffer size overflow".to_string()))?;

    if rgba.len() != expected_rgba_len {
        return Err(BrowserError::InvalidInput(format!(
            "RGBA buffer length ({}) does not match {}x{}x4 ({expected_rgba_len})",
            rgba.len(),
            width,
            height
        )));
    }

    let stride = width_usize * 4;
    let mut raw_scanlines = Vec::with_capacity(height_usize * (stride + 1));
    for row in rgba.chunks_exact(stride) {
        raw_scanlines.push(0u8); // Filter type 0 (None)
        raw_scanlines.extend_from_slice(row);
    }

    let zlib_stream = zlib_compress_stored(&raw_scanlines);

    let mut out = Vec::with_capacity(64 + zlib_stream.len());
    out.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth: 8-bit
    ihdr[9] = 6; // color type: 6 (RGBA)
    ihdr[10] = 0; // compression method: 0 (deflate)
    ihdr[11] = 0; // filter method: 0 (adaptive 5-filter)
    ihdr[12] = 0; // interlace method: 0 (none)
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &zlib_stream);
    write_png_chunk(&mut out, b"IEND", &[]);

    Ok(out)
}

/// Renders a visual pixel-diff heatmap PNG comparing `base_rgba` and `cand_rgba`:
/// - Identical pixels render as dimmed grayscale of `base_rgba` for structural context.
/// - Differing pixels render in bright `[255, 0, 85, 255]` (`DIFF_HIGHLIGHT_RGBA`).
///
/// Returns `(differing_pixel_count, encoded_heatmap_png_bytes)`.
pub fn render_visual_diff_png(
    width: u32,
    height: u32,
    base_rgba: &[u8],
    cand_rgba: &[u8],
) -> Result<(u64, Vec<u8>), BrowserError> {
    if width == 0 || height == 0 {
        return Err(BrowserError::InvalidInput(
            "visual diff width and height must be non-zero".to_string(),
        ));
    }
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

    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| BrowserError::InvalidInput("visual diff dimensions overflow".to_string()))?;
    if base_rgba.len() != expected_len {
        return Err(BrowserError::InvalidInput(format!(
            "RGBA length ({}) does not match {}x{}x4 ({expected_len})",
            base_rgba.len(),
            width,
            height
        )));
    }

    let mut diff_pixels = 0u64;
    let mut heatmap = Vec::with_capacity(expected_len);

    for (b_px, c_px) in base_rgba.chunks_exact(4).zip(cand_rgba.chunks_exact(4)) {
        if b_px == c_px {
            let luma =
                ((77 * u32::from(b_px[0]) + 150 * u32::from(b_px[1]) + 29 * u32::from(b_px[2]))
                    >> 8) as u8;
            let dimmed = ((u16::from(luma) * 2) / 5) as u8;
            heatmap.extend_from_slice(&[dimmed, dimmed, dimmed, 255]);
        } else {
            diff_pixels += 1;
            heatmap.extend_from_slice(&DIFF_HIGHLIGHT_RGBA);
        }
    }

    let png_bytes = encode_rgba_to_png(width, height, &heatmap)?;
    Ok((diff_pixels, png_bytes))
}

/// Decompresses an RFC 1950 zlib stream (2-byte header + RFC 1951 DEFLATE + 4-byte Adler-32)
/// enforcing a hard `max_output` cap.
pub fn zlib_decompress(data: &[u8], max_output: usize) -> Result<Vec<u8>, BrowserError> {
    if data.len() < 6 {
        return Err(BrowserError::PngCodec(
            "zlib stream shorter than 6-byte framing minimum".to_string(),
        ));
    }

    let cmf = data[0];
    let flg = data[1];
    let cm = cmf & 0x0F;
    let cinfo = (cmf >> 4) & 0x0F;

    if cm != 8 {
        return Err(BrowserError::PngCodec(format!(
            "unsupported zlib compression method {cm} (expected 8 for DEFLATE)"
        )));
    }
    if cinfo > 7 {
        return Err(BrowserError::PngCodec(format!(
            "invalid zlib window size CINFO={cinfo} (max 7)"
        )));
    }
    if ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0 {
        return Err(BrowserError::PngCodec(
            "zlib header FCHECK integrity check failed".to_string(),
        ));
    }
    if (flg & 0x20) != 0 {
        return Err(BrowserError::PngCodec(
            "zlib preset dictionary (FDICT) is forbidden in PNG".to_string(),
        ));
    }

    let cap = max_output.min(MAX_DECOMPRESSED_BYTES);
    let (decompressed, consumed) = inflate_deflate(&data[2..], cap)?;
    let trailer_pos = 2 + consumed;
    if data.len() < trailer_pos + 4 {
        return Err(BrowserError::PngCodec(
            "truncated zlib Adler-32 trailer".to_string(),
        ));
    }

    let expected_adler = u32::from_be_bytes([
        data[trailer_pos],
        data[trailer_pos + 1],
        data[trailer_pos + 2],
        data[trailer_pos + 3],
    ]);
    let actual_adler = adler32(&decompressed);
    if actual_adler != expected_adler {
        return Err(BrowserError::PngCodec(format!(
            "zlib Adler-32 mismatch: expected 0x{expected_adler:08x}, got 0x{actual_adler:08x}"
        )));
    }

    Ok(decompressed)
}

#[derive(Debug, Clone, Copy)]
struct IhdrData {
    width: u32,
    height: u32,
    color_type: u8,
}

impl IhdrData {
    fn bytes_per_pixel(self) -> usize {
        match self.color_type {
            0 | 3 => 1,
            4 => 2,
            2 => 3,
            6 => 4,
            _ => 4,
        }
    }
}

fn parse_ihdr(data: &[u8]) -> Result<IhdrData, BrowserError> {
    if data.len() != 13 {
        return Err(BrowserError::PngCodec(format!(
            "invalid IHDR length {} (expected 13)",
            data.len()
        )));
    }

    let width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let bit_depth = data[8];
    let color_type = data[9];
    let compression = data[10];
    let filter = data[11];
    let interlace = data[12];

    if width == 0 || height == 0 {
        return Err(BrowserError::PngCodec(
            "IHDR width and height must be > 0".to_string(),
        ));
    }
    if bit_depth != 8 {
        return Err(BrowserError::PngCodec(format!(
            "unsupported PNG bit depth {bit_depth} (expected 8)"
        )));
    }
    if !matches!(color_type, 0 | 2 | 3 | 4 | 6) {
        return Err(BrowserError::PngCodec(format!(
            "unsupported PNG color type {color_type}"
        )));
    }
    if compression != 0 || filter != 0 {
        return Err(BrowserError::PngCodec(format!(
            "unsupported PNG compression ({compression}) or filter method ({filter})"
        )));
    }
    if interlace != 0 {
        return Err(BrowserError::PngCodec(
            "interlaced (Adam7) PNGs are not supported; expected interlace=0".to_string(),
        ));
    }

    Ok(IhdrData {
        width,
        height,
        color_type,
    })
}

fn unfilter_scanline(
    filter_type: u8,
    bpp: usize,
    filtered: &[u8],
    prev: &[u8],
    out: &mut [u8],
) -> Result<(), BrowserError> {
    match filter_type {
        0 => {
            out.copy_from_slice(filtered);
        }
        1 => {
            for i in 0..filtered.len() {
                let a = if i >= bpp { out[i - bpp] } else { 0 };
                out[i] = filtered[i].wrapping_add(a);
            }
        }
        2 => {
            for i in 0..filtered.len() {
                out[i] = filtered[i].wrapping_add(prev[i]);
            }
        }
        3 => {
            for i in 0..filtered.len() {
                let a = if i >= bpp { out[i - bpp] } else { 0 };
                let b = prev[i];
                let avg = ((u16::from(a) + u16::from(b)) >> 1) as u8;
                out[i] = filtered[i].wrapping_add(avg);
            }
        }
        4 => {
            for i in 0..filtered.len() {
                let a = if i >= bpp { out[i - bpp] } else { 0 };
                let b = prev[i];
                let c = if i >= bpp { prev[i - bpp] } else { 0 };
                out[i] = filtered[i].wrapping_add(paeth_predictor(a, b, c));
            }
        }
        other => {
            return Err(BrowserError::PngCodec(format!(
                "unknown PNG scanline filter type {other}"
            )));
        }
    }
    Ok(())
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a_i = i32::from(a);
    let b_i = i32::from(b);
    let c_i = i32::from(c);
    let p = a_i + b_i - c_i;
    let pa = (p - a_i).abs();
    let pb = (p - b_i).abs();
    let pc = (p - c_i).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn expand_scanline_to_rgba(
    color_type: u8,
    scanline: &[u8],
    palette: Option<&[[u8; 3]]>,
    trns: Option<&[u8]>,
    rgba_out: &mut Vec<u8>,
) -> Result<(), BrowserError> {
    match color_type {
        6 => {
            rgba_out.extend_from_slice(scanline);
        }
        2 => {
            let key_rgb = trns.and_then(|t| {
                if t.len() == 6 {
                    // 8-bit RGB tRNS stores 16-bit big-endian samples where low byte is the 8-bit sample.
                    Some([t[1], t[3], t[5]])
                } else {
                    None
                }
            });
            for px in scanline.chunks_exact(3) {
                let alpha = if key_rgb == Some([px[0], px[1], px[2]]) {
                    0
                } else {
                    255
                };
                rgba_out.extend_from_slice(&[px[0], px[1], px[2], alpha]);
            }
        }
        4 => {
            for px in scanline.chunks_exact(2) {
                rgba_out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        0 => {
            let key_gray = trns.and_then(|t| if t.len() == 2 { Some(t[1]) } else { None });
            for &g in scanline {
                let alpha = if key_gray == Some(g) { 0 } else { 255 };
                rgba_out.extend_from_slice(&[g, g, g, alpha]);
            }
        }
        3 => {
            let pal = palette.ok_or_else(|| {
                BrowserError::PngCodec("indexed PNG (color_type=3) missing PLTE chunk".to_string())
            })?;
            for &idx in scanline {
                let rgb = pal.get(idx as usize).ok_or_else(|| {
                    BrowserError::PngCodec(format!(
                        "palette index {idx} out of bounds (palette len {})",
                        pal.len()
                    ))
                })?;
                let alpha = trns
                    .and_then(|t| t.get(idx as usize).copied())
                    .unwrap_or(255);
                rgba_out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
            }
        }
        other => {
            return Err(BrowserError::PngCodec(format!(
                "unsupported PNG color type {other}"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// RFC 1951 DEFLATE Decompressor (Stored Type 0, Fixed Type 1, Dynamic Type 2)
// ---------------------------------------------------------------------------

struct BitReader<'a> {
    input: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_len: u32,
}

impl<'a> BitReader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            pos: 0,
            bit_buf: 0,
            bit_len: 0,
        }
    }

    #[inline]
    fn fill(&mut self) {
        while self.bit_len <= 56 && self.pos < self.input.len() {
            self.bit_buf |= u64::from(self.input[self.pos]) << self.bit_len;
            self.pos += 1;
            self.bit_len += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, count: u8) -> Result<u32, BrowserError> {
        if count == 0 {
            return Ok(0);
        }
        let need = u32::from(count);
        if self.bit_len < need {
            self.fill();
            if self.bit_len < need {
                return Err(BrowserError::PngCodec(
                    "unexpected EOF in DEFLATE bit stream".to_string(),
                ));
            }
        }
        let mask = (1u64 << need) - 1;
        let val = (self.bit_buf & mask) as u32;
        self.bit_buf >>= need;
        self.bit_len -= need;
        Ok(val)
    }

    #[inline]
    fn consume_bits(&mut self, count: u32) {
        self.bit_buf >>= count;
        self.bit_len -= count;
    }

    fn align_to_byte(&mut self) {
        let discard = self.bit_len % 8;
        self.bit_buf >>= discard;
        self.bit_len -= discard;
        let prefetched_bytes = (self.bit_len / 8) as usize;
        self.pos -= prefetched_bytes;
        self.bit_buf = 0;
        self.bit_len = 0;
    }

    fn read_exact_aligned(&mut self, count: usize) -> Result<&'a [u8], BrowserError> {
        debug_assert_eq!(self.bit_len, 0);
        let end = self.pos.checked_add(count).ok_or_else(|| {
            BrowserError::PngCodec("stored block length overflow in DEFLATE".to_string())
        })?;
        if end > self.input.len() {
            return Err(BrowserError::PngCodec(
                "unexpected EOF in DEFLATE stored block".to_string(),
            ));
        }
        let slice = &self.input[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn byte_position(&self) -> usize {
        debug_assert_eq!(self.bit_len, 0);
        self.pos
    }
}

struct HuffmanTable {
    fast: [u16; 1 << FAST_HUFFMAN_BITS],
    bl_count: [u32; MAX_HUFFMAN_BITS + 1],
    first_code: [u32; MAX_HUFFMAN_BITS + 1],
    first_sym_idx: [u32; MAX_HUFFMAN_BITS + 1],
    sorted_symbols: Vec<u16>,
}

impl HuffmanTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, BrowserError> {
        let mut bl_count = [0u32; MAX_HUFFMAN_BITS + 1];
        let mut total_assigned = 0usize;

        for &len in lengths {
            let l = len as usize;
            if l > MAX_HUFFMAN_BITS {
                return Err(BrowserError::PngCodec(format!(
                    "Huffman code length {l} exceeds maximum 15"
                )));
            }
            if l > 0 {
                bl_count[l] += 1;
                total_assigned += 1;
            }
        }

        let mut fast = [0u16; 1 << FAST_HUFFMAN_BITS];
        let mut first_code = [0u32; MAX_HUFFMAN_BITS + 1];
        let mut first_sym_idx = [0u32; MAX_HUFFMAN_BITS + 1];

        if total_assigned == 0 {
            return Ok(Self {
                fast,
                bl_count,
                first_code,
                first_sym_idx,
                sorted_symbols: Vec::new(),
            });
        }

        // Verify tree is not oversubscribed.
        let mut left = 1i32;
        for &cnt in &bl_count[1..=MAX_HUFFMAN_BITS] {
            left = (left << 1) - (cnt as i32);
            if left < 0 {
                return Err(BrowserError::PngCodec(
                    "oversubscribed DEFLATE Huffman tree".to_string(),
                ));
            }
        }

        let mut code = 0u32;
        let mut next_code = [0u32; MAX_HUFFMAN_BITS + 1];
        let mut sym_offset = 0u32;
        let mut next_sym_idx = [0u32; MAX_HUFFMAN_BITS + 1];

        for bits in 1..=MAX_HUFFMAN_BITS {
            code = (code + bl_count[bits - 1]) << 1;
            first_code[bits] = code;
            next_code[bits] = code;
            first_sym_idx[bits] = sym_offset;
            next_sym_idx[bits] = sym_offset;
            sym_offset += bl_count[bits];
        }

        let mut sorted_symbols = vec![0u16; total_assigned];

        for (sym, &len_u8) in lengths.iter().enumerate() {
            let len = len_u8 as usize;
            if len == 0 {
                continue;
            }
            let msb_code = next_code[len];
            next_code[len] += 1;

            let slot = next_sym_idx[len] as usize;
            next_sym_idx[len] += 1;
            sorted_symbols[slot] = sym as u16;

            if len <= FAST_HUFFMAN_BITS {
                let rev = reverse_bits(msb_code, len) as usize;
                let entry = ((len as u16) << 9) | (sym as u16);
                let step = 1usize << len;
                let mut idx = rev;
                while idx < (1 << FAST_HUFFMAN_BITS) {
                    fast[idx] = entry;
                    idx += step;
                }
            }
        }

        Ok(Self {
            fast,
            bl_count,
            first_code,
            first_sym_idx,
            sorted_symbols,
        })
    }

    fn fixed_literal_length() -> Result<Self, BrowserError> {
        let mut lengths = [0u8; 288];
        lengths[0..=143].fill(8);
        lengths[144..=255].fill(9);
        lengths[256..=279].fill(7);
        lengths[280..=287].fill(8);
        Self::from_lengths(&lengths)
    }

    fn fixed_distance() -> Result<Self, BrowserError> {
        let lengths = [5u8; 32];
        Self::from_lengths(&lengths)
    }

    #[inline]
    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, BrowserError> {
        if reader.bit_len < MAX_HUFFMAN_BITS as u32 {
            reader.fill();
        }

        let entry = self.fast[(reader.bit_buf & FAST_HUFFMAN_MASK) as usize];
        if entry != 0 {
            let len = u32::from(entry >> 9);
            if reader.bit_len < len {
                return Err(BrowserError::PngCodec(
                    "unexpected EOF decoding fast Huffman symbol".to_string(),
                ));
            }
            reader.consume_bits(len);
            return Ok(entry & 0x01FF);
        }

        let max_avail = (reader.bit_len as usize).min(MAX_HUFFMAN_BITS);
        let mut msb_code = 0u32;
        for bits in 1..=max_avail {
            let next_bit = ((reader.bit_buf >> (bits - 1)) & 1) as u32;
            msb_code = (msb_code << 1) | next_bit;
            let count = self.bl_count[bits];
            let first = self.first_code[bits];
            if count > 0 && msb_code >= first && msb_code - first < count {
                let idx = (self.first_sym_idx[bits] + (msb_code - first)) as usize;
                reader.consume_bits(bits as u32);
                return Ok(self.sorted_symbols[idx]);
            }
        }

        Err(BrowserError::PngCodec(
            "invalid or truncated Huffman codeword in DEFLATE stream".to_string(),
        ))
    }
}

#[inline]
fn reverse_bits(mut code: u32, len: usize) -> u32 {
    let mut rev = 0u32;
    for _ in 0..len {
        rev = (rev << 1) | (code & 1);
        code >>= 1;
    }
    rev
}

struct FixedHuffmanTables {
    lit_len: HuffmanTable,
    dist: HuffmanTable,
}

fn fixed_huffman_tables() -> &'static FixedHuffmanTables {
    static FIXED_TABLES: OnceLock<FixedHuffmanTables> = OnceLock::new();
    FIXED_TABLES.get_or_init(|| {
        let lit_len = HuffmanTable::fixed_literal_length()
            .expect("RFC 1951 fixed literal/length Huffman table is valid");
        let dist = HuffmanTable::fixed_distance()
            .expect("RFC 1951 fixed distance Huffman table is valid");
        FixedHuffmanTables { lit_len, dist }
    })
}

fn inflate_deflate(input: &[u8], max_output: usize) -> Result<(Vec<u8>, usize), BrowserError> {
    let mut reader = BitReader::new(input);
    let mut out = Vec::with_capacity(max_output.min(64 * 1024));
    let mut block_count = 0usize;

    loop {
        block_count += 1;
        if block_count > MAX_DEFLATE_BLOCKS {
            return Err(BrowserError::PngCodec(format!(
                "DEFLATE block count exceeds safety limit ({MAX_DEFLATE_BLOCKS})"
            )));
        }

        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;

        match btype {
            0 => {
                reader.align_to_byte();
                let hdr = reader.read_exact_aligned(4)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]);
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if len != !nlen {
                    return Err(BrowserError::PngCodec(
                        "DEFLATE stored block LEN/NLEN complement mismatch".to_string(),
                    ));
                }
                let block_len = len as usize;
                if out
                    .len()
                    .checked_add(block_len)
                    .is_none_or(|total| total > max_output)
                {
                    return Err(BrowserError::PngCodec(format!(
                        "DEFLATE output exceeds cap ({max_output} bytes)"
                    )));
                }
                let slice = reader.read_exact_aligned(block_len)?;
                out.extend_from_slice(slice);
            }
            1 => {
                let fixed = fixed_huffman_tables();
                decode_huffman_block(
                    &mut reader,
                    &fixed.lit_len,
                    &fixed.dist,
                    &mut out,
                    max_output,
                )?;
            }
            2 => {
                let (lit_table, dist_table) = read_dynamic_tables(&mut reader)?;
                decode_huffman_block(&mut reader, &lit_table, &dist_table, &mut out, max_output)?;
            }
            _ => {
                return Err(BrowserError::PngCodec(
                    "invalid DEFLATE block type 3 (reserved)".to_string(),
                ));
            }
        }

        if bfinal == 1 {
            break;
        }
    }

    reader.align_to_byte();
    Ok((out, reader.byte_position()))
}

fn read_dynamic_tables(
    reader: &mut BitReader<'_>,
) -> Result<(HuffmanTable, HuffmanTable), BrowserError> {
    let hlit = reader.read_bits(5)? as usize + 257;
    let hdist = reader.read_bits(5)? as usize + 1;
    let hclen = reader.read_bits(4)? as usize + 4;

    if hlit > 286 || hdist > 32 {
        return Err(BrowserError::PngCodec(
            "dynamic DEFLATE HLIT/HDIST out of range".to_string(),
        ));
    }

    let mut cl_lengths = [0u8; 19];
    for &slot in &CODE_LENGTH_ORDER[..hclen] {
        cl_lengths[slot] = reader.read_bits(3)? as u8;
    }
    let cl_table = HuffmanTable::from_lengths(&cl_lengths)?;

    let total_codes = hlit + hdist;
    let mut lengths = Vec::with_capacity(total_codes);

    while lengths.len() < total_codes {
        let sym = cl_table.decode(reader)?;
        match sym {
            0..=15 => {
                lengths.push(sym as u8);
            }
            16 => {
                let prev = *lengths.last().ok_or_else(|| {
                    BrowserError::PngCodec(
                        "DEFLATE code-length repeat (16) with no previous length".to_string(),
                    )
                })?;
                let repeat = reader.read_bits(2)? as usize + 3;
                if lengths.len() + repeat > total_codes {
                    return Err(BrowserError::PngCodec(
                        "DEFLATE code-length repeat (16) overflows HLIT+HDIST".to_string(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, prev);
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                if lengths.len() + repeat > total_codes {
                    return Err(BrowserError::PngCodec(
                        "DEFLATE zero repeat (17) overflows HLIT+HDIST".to_string(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                if lengths.len() + repeat > total_codes {
                    return Err(BrowserError::PngCodec(
                        "DEFLATE zero repeat (18) overflows HLIT+HDIST".to_string(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            other => {
                return Err(BrowserError::PngCodec(format!(
                    "unexpected code-length symbol {other}"
                )));
            }
        }
    }

    if lengths.get(256).copied().unwrap_or(0) == 0 {
        return Err(BrowserError::PngCodec(
            "dynamic DEFLATE table missing end-of-block symbol 256".to_string(),
        ));
    }

    let lit_table = HuffmanTable::from_lengths(&lengths[..hlit])?;
    let dist_table = HuffmanTable::from_lengths(&lengths[hlit..])?;
    Ok((lit_table, dist_table))
}

fn decode_huffman_block(
    reader: &mut BitReader<'_>,
    lit_table: &HuffmanTable,
    dist_table: &HuffmanTable,
    out: &mut Vec<u8>,
    max_output: usize,
) -> Result<(), BrowserError> {
    loop {
        let sym = lit_table.decode(reader)?;
        match sym {
            0..=255 => {
                if out.len() >= max_output {
                    return Err(BrowserError::PngCodec(format!(
                        "DEFLATE output exceeds cap ({max_output} bytes)"
                    )));
                }
                out.push(sym as u8);
            }
            256 => break,
            257..=285 => {
                let len_idx = (sym - 257) as usize;
                let extra_len_bits = LENGTH_EXTRA[len_idx];
                let length =
                    usize::from(LENGTH_BASE[len_idx]) + reader.read_bits(extra_len_bits)? as usize;

                let dist_sym = dist_table.decode(reader)? as usize;
                if dist_sym >= 30 {
                    return Err(BrowserError::PngCodec(format!(
                        "invalid DEFLATE distance symbol {dist_sym}"
                    )));
                }
                let extra_dist_bits = DIST_EXTRA[dist_sym];
                let distance =
                    usize::from(DIST_BASE[dist_sym]) + reader.read_bits(extra_dist_bits)? as usize;

                if distance == 0 || distance > out.len() {
                    return Err(BrowserError::PngCodec(format!(
                        "DEFLATE back-reference distance ({distance}) exceeds output history ({})",
                        out.len()
                    )));
                }
                if out
                    .len()
                    .checked_add(length)
                    .is_none_or(|total| total > max_output)
                {
                    return Err(BrowserError::PngCodec(format!(
                        "DEFLATE output exceeds cap ({max_output} bytes)"
                    )));
                }

                let start = out.len() - distance;
                for i in 0..length {
                    let b = out[start + i];
                    out.push(b);
                }
            }
            other => {
                return Err(BrowserError::PngCodec(format!(
                    "invalid DEFLATE literal/length symbol {other}"
                )));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Zlib Stored Compression, CRC-32 & Adler-32
// ---------------------------------------------------------------------------

fn zlib_compress_stored(raw: &[u8]) -> Vec<u8> {
    let max_block = usize::from(u16::MAX);
    let num_blocks = if raw.is_empty() {
        1
    } else {
        raw.len().div_ceil(max_block)
    };

    let mut out = Vec::with_capacity(2 + num_blocks * 5 + raw.len() + 4);
    // CMF = 0x78 (DEFLATE, 32 KiB window), FLG = 0x01 (no dict, FCHECK makes 0x7801 % 31 == 0)
    out.push(0x78);
    out.push(0x01);

    if raw.is_empty() {
        out.push(0x01); // BFINAL=1, BTYPE=00
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    } else {
        let chunks: Vec<&[u8]> = raw.chunks(max_block).collect();
        for (idx, chunk) in chunks.iter().enumerate() {
            let is_last = idx + 1 == chunks.len();
            out.push(u8::from(is_last)); // BFINAL in bit 0, BTYPE=00 in bits 1..=2
            let len = chunk.len() as u16;
            let nlen = !len;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }

    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    let len = data.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_chunk(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

pub(crate) fn crc32_chunk(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in chunk_type.iter().chain(data.iter()) {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

pub(crate) fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;

    for chunk in bytes.chunks(5552) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= MOD_ADLER;
        s2 %= MOD_ADLER;
    }

    (s2 << 16) | s1
}

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_encode_decode_roundtrip_and_visual_diff_heatmap() {
        let width = 4;
        let height = 3;
        let mut base_rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                base_rgba.extend_from_slice(&[
                    (x * 60) as u8,
                    (y * 80) as u8,
                    ((x + y) * 40) as u8,
                    255,
                ]);
            }
        }

        let encoded = encode_rgba_to_png(width, height, &base_rgba).expect("encode valid PNG");
        assert!(encoded.starts_with(&PNG_SIGNATURE));

        let decoded = decode_png_to_rgba(&encoded).expect("decode valid PNG");
        assert_eq!(decoded.width, width);
        assert_eq!(decoded.height, height);
        assert_eq!(decoded.rgba, base_rgba);

        let mut cand_rgba = base_rgba.clone();
        // Mutate exactly 2 pixels: (1, 0) and (3, 2)
        cand_rgba[4] = 250;
        cand_rgba[(11 * 4) + 1] = 10;

        let (diff_count, diff_png) =
            render_visual_diff_png(width, height, &base_rgba, &cand_rgba).expect("render heatmap");
        assert_eq!(diff_count, 2);

        let decoded_heatmap = decode_png_to_rgba(&diff_png).expect("heatmap is valid PNG");
        assert_eq!(&decoded_heatmap.rgba[4..8], &DIFF_HIGHLIGHT_RGBA);
        assert_eq!(&decoded_heatmap.rgba[44..48], &DIFF_HIGHLIGHT_RGBA);
        // Unchanged pixel (0, 0) is dimmed grayscale
        assert_eq!(decoded_heatmap.rgba[0], decoded_heatmap.rgba[1]);
        assert_eq!(decoded_heatmap.rgba[1], decoded_heatmap.rgba[2]);
    }

    #[test]
    fn fixed_huffman_tables_are_cached_in_oncelock() {
        let first = fixed_huffman_tables();
        let second = fixed_huffman_tables();
        assert!(
            std::ptr::eq(first, second),
            "fixed Huffman tables must be initialized once and reused via OnceLock"
        );
    }

    #[test]
    fn deflate_rejects_excessive_block_count() {
        // Pack `MAX_DEFLATE_BLOCKS + 1` empty Fixed Huffman blocks (`BFINAL=0, BTYPE=01, EOB=0000000`
        // = 10 bits per block = 0b0000000_01_0 = 0x002 in LSB-first order).
        let total_blocks = MAX_DEFLATE_BLOCKS + 1;
        let mut zlib = Vec::with_capacity(2 + (total_blocks * 10).div_ceil(8) + 4);
        zlib.push(0x78);
        zlib.push(0x01);

        let mut bit_buf = 0u64;
        let mut bit_len = 0u32;
        for idx in 0..total_blocks {
            let bfinal = u64::from(idx + 1 == total_blocks);
            // 1 bit BFINAL, 2 bits BTYPE=01, 7 bits EOB=0 -> value = bfinal | (1 << 1)
            let block_bits = bfinal | (1u64 << 1);
            bit_buf |= block_bits << bit_len;
            bit_len += 10;
            while bit_len >= 8 {
                zlib.push((bit_buf & 0xFF) as u8);
                bit_buf >>= 8;
                bit_len -= 8;
            }
        }
        if bit_len > 0 {
            zlib.push((bit_buf & 0xFF) as u8);
        }
        zlib.extend_from_slice(&adler32(&[]).to_be_bytes());

        let err = zlib_decompress(&zlib, 1024)
            .expect_err("DEFLATE stream with > MAX_DEFLATE_BLOCKS must be rejected");
        match err {
            BrowserError::PngCodec(msg) => assert!(
                msg.contains("block count"),
                "expected block count error message, got: {msg}"
            ),
            other => panic!("expected BrowserError::PngCodec, got {other:?}"),
        }
    }

    #[test]
    fn png_decoder_caps_trns_chunk_length_at_256_bytes() {
        fn build_indexed_png_with_trns(trns_len: usize) -> Vec<u8> {
            let mut png = Vec::new();
            png.extend_from_slice(&PNG_SIGNATURE);

            let mut ihdr = [0u8; 13];
            ihdr[0..4].copy_from_slice(&1u32.to_be_bytes());
            ihdr[4..8].copy_from_slice(&1u32.to_be_bytes());
            ihdr[8] = 8; // 8-bit
            ihdr[9] = 3; // indexed color
            write_png_chunk(&mut png, b"IHDR", &ihdr);

            let plte = vec![120u8, 130, 140]; // 1-entry palette
            write_png_chunk(&mut png, b"PLTE", &plte);

            let trns = vec![200u8; trns_len];
            write_png_chunk(&mut png, b"tRNS", &trns);

            let idat = zlib_compress_stored(&[0u8, 0u8]); // filter=0, pixel index=0
            write_png_chunk(&mut png, b"IDAT", &idat);
            write_png_chunk(&mut png, b"IEND", &[]);
            png
        }

        // Exactly 256 bytes is allowed by RFC 2083.
        let valid_256 = build_indexed_png_with_trns(MAX_TRNS_CHUNK_LEN);
        let decoded = decode_png_to_rgba(&valid_256).expect("256-byte tRNS chunk must decode");
        assert_eq!(decoded.rgba, vec![120, 130, 140, 200]);

        // 257 bytes exceeds MAX_TRNS_CHUNK_LEN and must be rejected cleanly.
        let oversized_257 = build_indexed_png_with_trns(MAX_TRNS_CHUNK_LEN + 1);
        let err = decode_png_to_rgba(&oversized_257)
            .expect_err("257-byte tRNS chunk must be rejected");
        match err {
            BrowserError::PngCodec(msg) => assert!(
                msg.contains("tRNS"),
                "expected tRNS length error message, got: {msg}"
            ),
            other => panic!("expected BrowserError::PngCodec, got {other:?}"),
        }
    }
}
