//! AVIF pictures, which the `image` crate can't read without a C library.
//! Steam serves the pictures in store descriptions only in this format.
//! `avif-parse` opens the file and `re_rav1d` (dav1d in Rust) decodes it;
//! this module turns the decoded planes into RGBA.

use avif_parse::AvifData;
use image::{DynamicImage, RgbaImage};
use re_rav1d::dav1d::pixel::{MatrixCoefficients, YUVRange};
use re_rav1d::dav1d::{Decoder, Picture, PixelLayout, PlanarImageComponent, Plane, Settings};

/// Whether `bytes` start like an AVIF file (its brand is in the first box).
pub fn is_avif(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = size.min(bytes.len()).min(256);
    bytes.get(8..end).is_some_and(|brands| brands.chunks_exact(4).any(|b| b == b"avif" || b == b"avis"))
}

/// Decode a still picture no larger than `max_dim` a side and `max_alloc`
/// bytes as RGBA.
pub fn decode(bytes: &[u8], max_dim: u32, max_alloc: u64) -> Result<DynamicImage, String> {
    // The decoder can panic on a damaged file: that's a picture that can't be
    // read, not a reason to lose the thread.
    std::panic::catch_unwind(|| decode_rgba(bytes, max_dim, max_alloc)).unwrap_or_else(|_| Err("damaged AVIF".into())).map(DynamicImage::ImageRgba8)
}

fn decode_rgba(mut bytes: &[u8], max_dim: u32, max_alloc: u64) -> Result<RgbaImage, String> {
    let file = AvifData::from_reader(&mut bytes).map_err(|e| e.to_string())?;
    let max_pixels = u32::try_from(max_alloc / 4).unwrap_or(u32::MAX);
    let color = decode_frame(file.primary_item.to_vec(), max_pixels)?;
    let (w, h) = (color.width(), color.height());
    if w > max_dim || h > max_dim {
        return Err(format!("{w}×{h} is too large"));
    }
    let alpha = file.alpha_item.as_ref().map(|a| decode_frame(a.to_vec(), max_pixels)).transpose()?;
    if alpha.as_ref().is_some_and(|a| (a.width(), a.height()) != (w, h)) {
        return Err("the transparency has another size".into());
    }

    let to_rgb = ToRgb::new(&color);
    let alpha = alpha.as_ref().map(|a| Samples::new(a, PlanarImageComponent::Y));
    Ok(RgbaImage::from_fn(w, h, |x, y| {
        let mut rgb = to_rgb.at(x, y);
        let a = alpha.as_ref().map_or(1.0, |a| a.level(x, y).clamp(0.0, 1.0));
        if file.premultiplied_alpha && a > 0.0 {
            rgb = rgb.map(|c| c / a);
        }
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        image::Rgba([byte(rgb[0]), byte(rgb[1]), byte(rgb[2]), byte(a)])
    }))
}

/// Decode one AV1 picture. A layered one gives a picture per layer; the last
/// is the finished one.
fn decode_frame(data: Vec<u8>, max_pixels: u32) -> Result<Picture, String> {
    let mut settings = Settings::new();
    // Pictures are already decoded on several threads (sized_images.rs).
    settings.set_n_threads(1);
    settings.set_max_frame_delay(1);
    settings.set_frame_size_limit(max_pixels);
    let mut decoder = Decoder::with_settings(&settings).map_err(|e| e.to_string())?;
    let mut sent = decoder.send_data(data, None, None, None);
    let mut last = None;
    loop {
        match sent {
            Err(e) if !e.is_again() => return Err(e.to_string()),
            _ => {}
        }
        match decoder.get_picture() {
            Ok(picture) => last = Some(picture),
            Err(e) if e.is_again() => break,
            Err(e) => return Err(e.to_string()),
        }
        sent = decoder.send_pending_data();
    }
    last.ok_or_else(|| "no picture in the file".into())
}

/// One plane of a decoded picture.
struct Samples {
    plane: Plane,
    stride: usize,
    /// Two bytes a sample (10 and 12 bit).
    wide: bool,
    /// Chroma planes can be half as wide and half as high.
    shift: (u32, u32),
    /// The sample value of zero, and one over the distance from it to 1.
    zero: f32,
    scale: f32,
}

impl Samples {
    fn new(p: &Picture, component: PlanarImageComponent) -> Self {
        let luma = component == PlanarImageComponent::Y;
        let shift = match p.pixel_layout() {
            _ if luma => (0, 0),
            PixelLayout::I420 => (1, 1),
            PixelLayout::I422 => (1, 0),
            PixelLayout::I444 | PixelLayout::I400 => (0, 0),
        };
        let depth = p.bit_depth() as i32;
        let unit = 2f32.powi(depth - 8);
        let (zero, range) = match (p.color_range(), luma) {
            (YUVRange::Limited, true) => (16.0 * unit, 219.0 * unit),
            (YUVRange::Limited, false) => (128.0 * unit, 224.0 * unit),
            (YUVRange::Full, true) => (0.0, 256.0 * unit - 1.0),
            (YUVRange::Full, false) => (128.0 * unit, 256.0 * unit - 1.0),
        };
        Self { plane: p.plane(component), stride: p.stride(component) as usize, wide: depth > 8, shift, zero, scale: 1.0 / range }
    }

    /// The sample for a pixel: 0..1 for brightness, -0.5..0.5 for chroma.
    fn level(&self, x: u32, y: u32) -> f32 {
        let (x, y) = ((x >> self.shift.0) as usize, (y >> self.shift.1) as usize);
        let row = y * self.stride;
        let v = if self.wide { u16::from_ne_bytes([self.plane[row + x * 2], self.plane[row + x * 2 + 1]]) } else { self.plane[row + x].into() };
        (f32::from(v) - self.zero) * self.scale
    }
}

/// A decoded picture's pixels as RGB.
struct ToRgb {
    y: Samples,
    /// None for a greyscale picture.
    uv: Option<(Samples, Samples)>,
    /// The planes are G, B and R themselves.
    identity: bool,
    /// How much of the brightness red and blue make up.
    kr: f32,
    kb: f32,
}

impl ToRgb {
    fn new(p: &Picture) -> Self {
        let matrix = p.matrix_coefficients();
        let (kr, kb) = match matrix {
            MatrixCoefficients::BT709 => (0.2126, 0.0722),
            MatrixCoefficients::BT2020NonConstantLuminance | MatrixCoefficients::BT2020ConstantLuminance => (0.2627, 0.0593),
            // BT.601, also what browsers use when the file doesn't say.
            _ => (0.299, 0.114),
        };
        let identity = matrix == MatrixCoefficients::Identity;
        // With no colour matrix, B and R have the same range as G.
        let chroma = |c| {
            let mut s = Samples::new(p, c);
            if identity {
                let g = Samples::new(p, PlanarImageComponent::Y);
                (s.zero, s.scale) = (g.zero, g.scale);
            }
            s
        };
        let uv = (p.pixel_layout() != PixelLayout::I400).then(|| (chroma(PlanarImageComponent::U), chroma(PlanarImageComponent::V)));
        Self { y: Samples::new(p, PlanarImageComponent::Y), uv, identity, kr, kb }
    }

    fn at(&self, x: u32, y: u32) -> [f32; 3] {
        let l = self.y.level(x, y);
        let Some((u, v)) = &self.uv else { return [l; 3] };
        let (u, v) = (u.level(x, y), v.level(x, y));
        if self.identity {
            return [v, l, u];
        }
        let r = l + 2.0 * (1.0 - self.kr) * v;
        let b = l + 2.0 * (1.0 - self.kb) * u;
        [r, (l - self.kr * r - self.kb * b) / (1.0 - self.kr - self.kb), b]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    // 16×16: red, green / blue, white. The first one's white is transparent.
    const HALF_CHROMA_ALPHA: &str = "AAAAIGZ0eXBhdmlmAAAAAGF2aWZtaWYxbWlhZk1BMUIAAAGGbWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAcGljdAAAAAAAAAAAAAAAAAAAAAAOcGl0bQAAAAAAAQAAACxpbG9jAAAAAEQAAAIAAQAAAAEAAAHFAAAAMwACAAAAAQAAAa4AAAAXAAAAQmlpbmYAAAAAAAIAAAAaaW5mZQIAAAAAAQAAYXYwMUNvbG9yAAAAABppbmZlAgAAAAACAABhdjAxQWxwaGEAAAAAGmlyZWYAAAAAAAAADmF1eGwAAgABAAEAAADDaXBycAAAAJ1pcGNvAAAAFGlzcGUAAAAAAAAAEAAAABAAAAAQcGl4aQAAAAADCAgIAAAADGF2MUOBAAwAAAAAE2NvbHJuY2x4AAEADQAGgAAAAA5waXhpAAAAAAEIAAAADGF2MUOBABwAAAAAOGF1eEMAAAAAdXJuOm1wZWc6bXBlZ0I6Y2ljcDpzeXN0ZW1zOmF1eGlsaWFyeTphbHBoYQAAAAAeaXBtYQAAAAAAAAACAAEEAQKDBAACBAEFhgcAAABSbWRhdBIACgUYDP/YVDIMRGAAAFA2i99hBZTAEgAKCRgM/9ogIaDQgDIkRIH9/apAIIIPkAAgokvuXt6shPS+4QoR9WvuGoq7sNdsc/y4";
    const FULL_CHROMA: &str = "AAAAIGZ0eXBhdmlmAAAAAGF2aWZtaWYxbWlhZk1BMUEAAADrbWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAcGljdAAAAAAAAAAAAAAAAAAAAAAOcGl0bQAAAAAAAQAAAB5pbG9jAAAAAEQAAAEAAQAAAAEAAAETAAAAMgAAAChpaW5mAAAAAAABAAAAGmluZmUCAAAAAAEAAGF2MDFDb2xvcgAAAABqaXBycAAAAEtpcGNvAAAAFGlzcGUAAAAAAAAAEAAAABAAAAAQcGl4aQAAAAADCAgIAAAADGF2MUOBIAAAAAAAE2NvbHJuY2x4AAEADQAGgAAAABdpcG1hAAAAAAAAAAEAAQQBAoMEAAAAOm1kYXQSAAoIOAz/2kBDQaQyJESAkNKgEEEHyAAQokvuXt6shPS+4QoRvVE4bo4YAzRi6ffbwA==";

    fn file(base64: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(base64).unwrap()
    }

    fn near(got: image::Rgba<u8>, want: [u8; 4]) {
        assert!(got.0.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 12), "got {got:?}, expected {want:?}");
    }

    #[test]
    fn colours_and_transparency() {
        for (data, last_alpha) in [(HALF_CHROMA_ALPHA, 0), (FULL_CHROMA, 255)] {
            let img = decode(&file(data), 8192, 64 << 20).unwrap().to_rgba8();
            assert_eq!(img.dimensions(), (16, 16));
            near(*img.get_pixel(3, 3), [255, 0, 0, 255]);
            near(*img.get_pixel(12, 3), [0, 255, 0, 255]);
            near(*img.get_pixel(3, 12), [0, 0, 255, 255]);
            assert!(img.get_pixel(12, 12)[3].abs_diff(last_alpha) <= 12);
        }
    }

    #[test]
    fn knows_avif_from_other_files() {
        assert!(is_avif(&file(FULL_CHROMA)));
        assert!(!is_avif(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        assert!(!is_avif(b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom"));
        assert!(!is_avif(b"\0\0\0\x20ftyp"));
    }

    #[test]
    fn limits_and_damaged_files_are_errors() {
        let good = file(FULL_CHROMA);
        assert!(decode(&good, 8, 64 << 20).is_err(), "too large a side");
        assert!(decode(&good, 8192, 16 * 15 * 4).is_err(), "too much memory");
        for cut in [0, 12, 100, good.len() / 2, good.len() - 20] {
            assert!(decode(&good[..cut], 8192, 64 << 20).is_err(), "cut at {cut}");
        }
    }
}
