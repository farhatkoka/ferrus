use std::fs;
use std::path::{Path, PathBuf};

/// Writes the three bundled architectural sample drawings as crisp uncompressed PNGs
/// into a local cache directory so previews and system "Open in app" work offline.
pub fn ensure_example_assets() -> Result<ExampleAssetPaths, std::io::Error> {
    let dir = example_assets_dir();
    fs::create_dir_all(&dir)?;

    let section_path = dir.join("window-section.png");
    let side_a_path = dir.join("sill-side-a.png");
    let side_b_path = dir.join("sill-side-b.png");

    if !section_path.exists() {
        let bytes = render_window_section_png();
        fs::write(&section_path, bytes)?;
    }
    if !side_a_path.exists() {
        let bytes = render_sill_side_a_png();
        fs::write(&side_a_path, bytes)?;
    }
    if !side_b_path.exists() {
        let bytes = render_sill_side_b_png();
        fs::write(&side_b_path, bytes)?;
    }

    Ok(ExampleAssetPaths {
        window_section: section_path,
        sill_side_a: side_a_path,
        sill_side_b: side_b_path,
    })
}

#[derive(Debug, Clone)]
pub struct ExampleAssetPaths {
    pub window_section: PathBuf,
    pub sill_side_a: PathBuf,
    pub sill_side_b: PathBuf,
}

#[must_use]
pub fn example_assets_dir() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            home.join(".cache")
        });
    cache
        .join("productivity-workspace")
        .join("example-assets-v1")
}

struct Canvas {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(w: usize, h: usize, bg: [u8; 4]) -> Self {
        let mut rgba = vec![0u8; w * h * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&bg);
        }
        Self { w, h, rgba }
    }

    fn set_px(&mut self, x: i32, y: i32, color: [u8; 4]) {
        if x < 0 || y < 0 {
            return;
        }
        let (ux, uy) = (x as usize, y as usize);
        if ux >= self.w || uy >= self.h {
            return;
        }
        let idx = (uy * self.w + ux) * 4;
        self.rgba[idx..idx + 4].copy_from_slice(&color);
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 4]) {
        for py in y..y + h {
            for px in x..x + w {
                self.set_px(px, py, color);
            }
        }
    }

    fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, thickness: i32, color: [u8; 4]) {
        self.fill_rect(x, y, w, thickness, color);
        self.fill_rect(x, y + h - thickness, w, thickness, color);
        self.fill_rect(x, y, thickness, h, color);
        self.fill_rect(x + w - thickness, y, thickness, h, color);
    }

    fn draw_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, thick: i32, color: [u8; 4]) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        for i in 0..=steps {
            let t = i as f64 / steps as f64;
            let cx = (x0 as f64 + (x1 - x0) as f64 * t).round() as i32;
            let cy = (y0 as f64 + (y1 - y0) as f64 * t).round() as i32;
            for dy in 0..thick {
                for dx in 0..thick {
                    self.set_px(cx + dx, cy + dy, color);
                }
            }
        }
    }

    fn hatch_rect(&mut self, x: i32, y: i32, w: i32, h: i32, step: i32, color: [u8; 4]) {
        for py in y..y + h {
            for px in x..x + w {
                if (px + py) % step == 0 {
                    self.set_px(px, py, color);
                }
            }
        }
    }

    fn to_png(&self) -> Vec<u8> {
        encode_rgba_png(self.w as u32, self.h as u32, &self.rgba)
    }
}

fn render_window_section_png() -> Vec<u8> {
    let paper = [214, 198, 166, 255];
    let panel_fill = [194, 175, 138, 255];
    let ink = [52, 42, 30, 255];
    let dim_ink = [110, 92, 68, 255];
    let copper = [175, 101, 86, 255];
    let mut c = Canvas::new(640, 260, paper);

    // Subtle sheet margin border & center fold divider
    c.stroke_rect(12, 12, 616, 236, 1, dim_ink);
    c.draw_line(320, 24, 320, 236, 1, dim_ink);

    // Left: Sill / Frame cross section
    c.fill_rect(118, 42, 46, 118, panel_fill);
    c.hatch_rect(118, 42, 46, 118, 9, dim_ink);
    c.stroke_rect(118, 42, 46, 118, 2, ink);

    c.fill_rect(64, 160, 196, 38, panel_fill);
    c.hatch_rect(64, 160, 196, 38, 11, dim_ink);
    c.stroke_rect(64, 160, 196, 38, 2, ink);

    // Rebate step
    c.fill_rect(164, 126, 24, 34, panel_fill);
    c.stroke_rect(164, 126, 24, 34, 2, ink);

    // 38 mm dimension line
    c.draw_line(64, 214, 260, 214, 1, copper);
    c.draw_line(64, 204, 64, 222, 1, copper);
    c.draw_line(260, 204, 260, 222, 1, copper);

    // Right: Isometric sill / frame joint
    // Sill base polygon outline
    c.draw_line(362, 162, 488, 118, 2, ink);
    c.draw_line(488, 118, 578, 152, 2, ink);
    c.draw_line(578, 152, 452, 196, 2, ink);
    c.draw_line(452, 196, 362, 162, 2, ink);
    c.draw_line(362, 162, 362, 184, 2, ink);
    c.draw_line(452, 196, 452, 218, 2, ink);
    c.draw_line(578, 152, 578, 174, 2, ink);
    c.draw_line(362, 184, 452, 218, 2, ink);
    c.draw_line(452, 218, 578, 174, 2, ink);

    // Vertical frame jamb meeting sill
    c.draw_line(452, 62, 452, 150, 2, ink);
    c.draw_line(486, 74, 486, 162, 2, ink);
    c.draw_line(510, 64, 510, 152, 2, ink);
    c.draw_line(452, 62, 486, 74, 2, ink);
    c.draw_line(486, 74, 510, 64, 2, ink);
    c.draw_line(510, 64, 476, 52, 2, ink);
    c.draw_line(476, 52, 452, 62, 2, ink);
    c.draw_line(452, 150, 486, 162, 2, ink);
    c.draw_line(486, 162, 510, 152, 2, ink);

    c.to_png()
}

fn render_sill_side_a_png() -> Vec<u8> {
    let paper = [211, 195, 164, 255];
    let wood = [184, 161, 124, 255];
    let ink = [46, 38, 28, 255];
    let copper = [185, 102, 82, 255];
    let mut c = Canvas::new(480, 320, paper);

    c.stroke_rect(14, 14, 452, 292, 1, [120, 102, 76, 255]);
    // Side elevation: outer sloping sill + mortise pocket
    c.fill_rect(168, 48, 62, 158, wood);
    c.hatch_rect(168, 48, 62, 158, 10, [130, 110, 82, 255]);
    c.stroke_rect(168, 48, 62, 158, 2, ink);

    // Sloped sill profile
    c.fill_rect(82, 206, 296, 48, wood);
    c.stroke_rect(82, 206, 296, 48, 2, ink);
    c.draw_line(82, 206, 168, 192, 2, ink);
    c.draw_line(168, 192, 230, 192, 2, ink);
    // Drip groove
    c.stroke_rect(108, 246, 14, 8, 2, copper);
    // Mortise callout highlight
    c.stroke_rect(164, 188, 70, 28, 2, copper);

    c.to_png()
}

fn render_sill_side_b_png() -> Vec<u8> {
    let paper = [206, 191, 162, 255];
    let wood = [176, 156, 122, 255];
    let ink = [46, 38, 28, 255];
    let accent = [98, 128, 116, 255];
    let mut c = Canvas::new(480, 320, paper);

    c.stroke_rect(14, 14, 452, 292, 1, [120, 102, 76, 255]);
    // Exploded view: jamb separated above sill tenon
    c.fill_rect(176, 38, 66, 122, wood);
    c.stroke_rect(176, 38, 66, 122, 2, ink);
    // Tenon tongue
    c.fill_rect(194, 160, 30, 22, wood);
    c.stroke_rect(194, 160, 30, 22, 2, ink);

    // Dotted assembly guides
    for y in (184..214).step_by(6) {
        c.fill_rect(194, y, 2, 3, accent);
        c.fill_rect(224, y, 2, 3, accent);
    }

    // Sill block below with capillary channel
    c.fill_rect(94, 214, 292, 52, wood);
    c.stroke_rect(94, 214, 292, 52, 2, ink);
    c.stroke_rect(194, 214, 30, 18, 2, accent);

    c.to_png()
}

/// Minimal dependency-free RGBA PNG encoder using uncompressed zlib stored blocks.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = (width as usize) * 4 + 1;
    let mut raw = Vec::with_capacity(row_bytes * (height as usize));
    for y in 0..height as usize {
        raw.push(0); // filter type 0 (None)
        let start = y * (width as usize) * 4;
        raw.extend_from_slice(&rgba[start..start + (width as usize) * 4]);
    }

    // Wrap raw scanlines in a valid zlib stream of uncompressed DEFLATE blocks (<= 65535 bytes each).
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut pos = 0;
    while pos < raw.len() {
        let end = (pos + 65535).min(raw.len());
        let is_last = if end == raw.len() { 1u8 } else { 0u8 };
        let len = (end - pos) as u16;
        let nlen = !len;
        zlib.push(is_last);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&nlen.to_le_bytes());
        zlib.extend_from_slice(&raw[pos..end]);
        pos = end;
    }
    let adler = adler32(&raw);
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    write_chunk(&mut png, b"IHDR", &ihdr);
    write_chunk(&mut png, b"IDAT", &zlib);
    write_chunk(&mut png, b"IEND", &[]);
    png
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in bytes {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

#[allow(dead_code)]
fn _assert_path_exists(p: &Path) -> bool {
    p.exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_output_has_valid_header_and_iend() {
        let bytes = render_window_section_png();
        assert_eq!(&bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&bytes[bytes.len() - 8..bytes.len() - 4], b"IEND");
    }
}
