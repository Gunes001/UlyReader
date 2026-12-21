//! Image probing and presentation metadata shared by normalization and the
//! resource worker: EXIF orientation, safe SVG validation, and a small raster
//! classifier used to decide theme-aware blending (line art vs photograph).

use image::metadata::Orientation;
use image::{ImageDecoder, ImageReader};
use std::io::Cursor;

pub struct ProbeInfo {
    pub width: u32,
    pub height: u32,
    pub vector: bool,
}

pub enum ProbeOutcome {
    Ok(ProbeInfo),
    Invalid,
    Unknown,
}

/// Probe a raster header from a bounded prefix. EXIF orientation is applied to
/// the returned dimensions so the layout ratio matches what browsers paint.
pub fn probe_raster(prefix: &[u8]) -> ProbeOutcome {
    let Ok(reader) = ImageReader::new(Cursor::new(prefix)).with_guessed_format() else {
        return ProbeOutcome::Unknown;
    };
    let Ok(mut decoder) = reader.into_decoder() else {
        return ProbeOutcome::Unknown;
    };
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return ProbeOutcome::Invalid;
    }
    let swap = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let (width, height) = if swap { (h, w) } else { (w, h) };
    ProbeOutcome::Ok(ProbeInfo { width, height, vector: false })
}

/// Parse and validate an SVG served as an image resource. This is deliberately
/// a reject-active-content validator (not a re-serializer): scripts, event
/// handlers, foreignObject, animation, external references and `url(...)`
/// escapes are rejected outright. Valid SVG dimensions come from width/height
/// or the viewBox.
pub fn probe_svg(bytes: &[u8]) -> ProbeOutcome {
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t.strip_prefix('\u{feff}').unwrap_or(t),
        Err(_) => return ProbeOutcome::Invalid,
    };
    let lower = text.to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<!entity") {
        return ProbeOutcome::Invalid;
    }
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return ProbeOutcome::Invalid;
    };
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return ProbeOutcome::Invalid;
    }
    for node in doc.descendants() {
        if !node.is_element() {
            continue;
        }
        let name = node.tag_name().name().to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "script"
                | "foreignobject"
                | "iframe"
                | "embed"
                | "object"
                | "audio"
                | "video"
                | "canvas"
                | "style"
                | "handler"
                | "listener"
                | "set"
                | "animate"
                | "animatemotion"
                | "animatetransform"
                | "discard"
        ) {
            return ProbeOutcome::Invalid;
        }
        for attr in node.attributes() {
            let attr_name = attr.name().to_ascii_lowercase();
            let value = attr.value();
            let value_lower = value.to_ascii_lowercase();
            if attr_name.starts_with("on") {
                return ProbeOutcome::Invalid;
            }
            if attr_name == "href" || attr_name.ends_with(":href") {
                if !value.trim().starts_with('#') {
                    return ProbeOutcome::Invalid;
                }
            }
            if attr_name == "externalresourcesrequired" {
                return ProbeOutcome::Invalid;
            }
            if attr_name == "base" && attr.namespace() == Some("http://www.w3.org/XML/1998/namespace") {
                return ProbeOutcome::Invalid;
            }
            if value_lower.contains("javascript:")
                || value_lower.contains("@import")
                || value_lower.contains("expression(")
            {
                return ProbeOutcome::Invalid;
            }
            if value_lower.contains("url(") && !all_urls_are_fragment_refs(&value_lower) {
                return ProbeOutcome::Invalid;
            }
        }
    }

    let length = |name: &str| root.attribute(name).and_then(parse_svg_length);
    let width = length("width");
    let height = length("height");
    let view_box = root
        .attribute("viewBox")
        .or_else(|| root.attribute("viewbox"))
        .and_then(parse_view_box);
    let dims = match (width, height, view_box) {
        (Some(w), Some(h), _) => Some((w, h)),
        (Some(w), None, Some((_, _, vb_w, vb_h))) => Some((w, w * vb_h / vb_w)),
        (None, Some(h), Some((_, _, vb_w, vb_h))) => Some((h * vb_w / vb_h, h)),
        (None, None, Some((_, _, vb_w, vb_h))) => Some((vb_w, vb_h)),
        _ => None,
    };
    let Some((w, h)) = dims else {
        return ProbeOutcome::Unknown;
    };
    if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return ProbeOutcome::Invalid;
    }
    let width = w.ceil().clamp(1.0, 1_000_000.0) as u32;
    let height = h.ceil().clamp(1.0, 1_000_000.0) as u32;
    ProbeOutcome::Ok(ProbeInfo { width, height, vector: true })
}

fn all_urls_are_fragment_refs(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut idx = 0usize;
    while let Some(rel) = value[idx..].find("url(") {
        let mut i = idx + rel + 4;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'#' {
            return false;
        }
        idx = i + 1;
    }
    true
}

fn parse_svg_length(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let number = s.strip_suffix("px").unwrap_or(&s).trim();
    let value: f64 = number.parse().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

fn parse_view_box(raw: &str) -> Option<(f64, f64, f64, f64)> {
    let parts: Vec<f64> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()?;
    if parts.len() != 4 || parts.iter().any(|v| !v.is_finite()) {
        return None;
    }
    if parts[2] <= 0.0 || parts[3] <= 0.0 {
        return None;
    }
    Some((parts[0], parts[1], parts[2], parts[3]))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageMeta {
    /// `photo` | `lineart` | `transparent` | `vector`
    pub kind: &'static str,
    /// `dark` | `light` for transparent/line-art ink; `None` for photos/vectors.
    pub ink: Option<&'static str>,
    /// True when opaque pixels are essentially monochrome (neutral grayscale).
    /// Used to recolor transparent ink with a simple invert instead of a
    /// hue-preserving inversion.
    pub mono: bool,
}

impl ImageMeta {
    pub fn photo() -> Self {
        Self { kind: "photo", ink: None, mono: false }
    }
}

/// Classify a decoded image for theme presentation. Failure to decode falls
/// back to a neutral photograph; never blocks the resource from displaying.
pub fn classify_image(bytes: &[u8], media_type: &str) -> ImageMeta {
    if media_type.eq_ignore_ascii_case("image/svg+xml") {
        return ImageMeta { kind: "vector", ink: None, mono: false };
    }
    classify_raster(bytes).unwrap_or_else(ImageMeta::photo)
}

fn classify_raster(bytes: &[u8]) -> Option<ImageMeta> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    // Decoding a multi-megapixel image allocates several bytes per pixel in
    // the worker. Large images are overwhelmingly photographs; skip the full
    // decode so classification transient stays bounded (<= ~8 MiB RGBA).
    const MAX_CLASSIFY_PIXELS: u64 = 2_000_000;
    if (w as u64).saturating_mul(h as u64) > MAX_CLASSIFY_PIXELS {
        return Some(ImageMeta::photo());
    }
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let decoded = reader.decode().ok()?;
    // Decode once for correctness, then sample a small thumbnail instead of
    // walking every pixel of a multi-megapixel photograph.
    let thumb = decoded.thumbnail(96, 96).to_rgba8();
    let (tw, th) = thumb.dimensions();
    if tw == 0 || th == 0 {
        return None;
    }
    let total = (tw as usize).saturating_mul(th as usize);
    let mut transparent = 0usize;
    let mut white = 0usize;
    let mut border_total = 0usize;
    let mut border_white = 0usize;
    let mut luma_sum = 0f64;
    let mut ink_luma_sum = 0f64;
    let mut ink_pixels = 0usize;
    let mut colorful_ink = 0usize;

    for y in 0..th {
        for x in 0..tw {
            let [r, g, b, a] = thumb.get_pixel(x, y).0;
            let luma = 0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64;
            let max_c = r.max(g).max(b) as f64;
            let min_c = r.min(g).min(b) as f64;
            let chroma = max_c - min_c;
            if a < 250 {
                transparent += 1;
            }
            if a >= 128 {
                ink_luma_sum += luma;
                ink_pixels += 1;
                if chroma > 32.0 {
                    colorful_ink += 1;
                }
            }
            // Scanned/exported book figures often use a slightly warm or
            // off-white paper tint rather than pure #fff.
            let is_white = a >= 250 && luma >= 235.0 && chroma <= 28.0;
            if is_white {
                white += 1;
            }
            luma_sum += luma;
            if x == 0 || y == 0 || x + 1 == tw || y + 1 == th {
                border_total += 1;
                if is_white {
                    border_white += 1;
                }
            }
        }
    }

    let mono = ink_pixels > 0 && (colorful_ink as f64 / ink_pixels as f64) <= 0.08;
    let transparent_ratio = transparent as f64 / total as f64;
    // A meaningful transparent region is required: a photo with a few
    // rounded/alpha corners is still a photograph, not transparent artwork.
    if transparent_ratio >= 0.08 && ink_pixels > 0 {
        let ink_mean = ink_luma_sum / ink_pixels as f64;
        return Some(ImageMeta {
            kind: "transparent",
            ink: Some(if ink_mean < 140.0 { "dark" } else { "light" }),
            mono,
        });
    }

    let white_ratio = white as f64 / total as f64;
    let border_ratio = if border_total > 0 {
        border_white as f64 / border_total as f64
    } else {
        0.0
    };
    let mean_luma = luma_sum / total as f64;
    // Textbook diagrams can have a chart/figure touching one edge, so the
    // border need not be uniformly white; paper-like fill and mean brightness
    // still distinguish them from photographs.
    if border_ratio >= 0.45 && white_ratio >= 0.30 && mean_luma >= 185.0 {
        Some(ImageMeta { kind: "lineart", ink: Some("dark"), mono })
    } else {
        Some(ImageMeta::photo())
    }
}

/// Produce a display-sized derivative for a raster image at an exact device
/// pixel width. Downscaling uses Lanczos3; line art / transparent ink may be
/// upscaled (within a bounded factor) and lightly sharpened so strokes stay
/// crisp. Returns `None` when the original should be served unchanged (same
/// width, vector, invalid target, or limits exceeded).
pub fn display_derivative(
    bytes: &[u8],
    media_type: &str,
    target_w: u32,
    meta: &ImageMeta,
    limits: &uly_core::Limits,
) -> Option<(Vec<u8>, String)> {
    if target_w == 0
        || media_type.eq_ignore_ascii_case("image/svg+xml")
        || meta.kind == "vector"
        || target_w > limits.image_dimension_max
    {
        return None;
    }
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    let orig_w = img.width();
    let orig_h = img.height();
    if orig_w == 0 || orig_h == 0 || target_w == orig_w {
        return None;
    }
    if target_w > orig_w.saturating_mul(3) {
        return None;
    }
    let target_h = ((orig_h as f64) * (target_w as f64) / (orig_w as f64)).round().max(1.0);
    if target_h > limits.image_dimension_max as f64 {
        return None;
    }
    let target_h = target_h as u32;
    if (target_w as u64).saturating_mul(target_h as u64) > limits.image_pixels_max {
        return None;
    }
    let upscaling = target_w > orig_w;
    let mut resized = img.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3);
    if upscaling && matches!(meta.kind, "lineart" | "transparent") {
        resized = resized.unsharpen(0.8, 0);
    }

    let has_alpha = resized.color().has_alpha();
    let mut out = Vec::new();
    let (encoded, out_type) = if meta.kind == "photo" && !has_alpha {
        let rgb = resized.to_rgb8();
        let mut cursor = Cursor::new(&mut out);
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cursor, 92);
        encoder.encode_image(&image::DynamicImage::ImageRgb8(rgb)).ok()?;
        (true, "image/jpeg")
    } else {
        let rgba = resized.to_rgba8();
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        use image::ImageEncoder;
        PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
            .write_image(rgba.as_raw(), target_w, target_h, image::ExtendedColorType::Rgba8)
            .ok()?;
        (true, "image/png")
    };
    if !encoded || out.is_empty() || out.len() > limits.image_bytes_max {
        return None;
    }
    Some((out, out_type.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_accepts_static_artwork_and_rejects_active_content() {
        let good = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 80"><rect width="120" height="80" fill="#fff"/><use href="#a"/></svg>"##;
        match probe_svg(good) {
            ProbeOutcome::Ok(info) => {
                assert_eq!((info.width, info.height, info.vector), (120, 80, true));
            }
            _ => panic!("static svg should be accepted"),
        }
        for bad in [
            r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect onload="x()"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="https://example.com/a.png"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><foreignObject/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="fill:url(https://example.com/x)"/></svg>"#,
        ] {
            assert!(matches!(probe_svg(bad.as_bytes()), ProbeOutcome::Invalid), "should reject {bad}");
        }
        let boxed = br#"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="120" viewBox="0 0 120 60"></svg>"#;
        match probe_svg(boxed) {
            ProbeOutcome::Ok(info) => assert_eq!((info.width, info.height), (240, 120)),
            _ => panic!("explicit width/height should win"),
        }
    }

    fn png_bytes(img: &image::RgbaImage) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode png");
        cursor.into_inner()
    }

    #[test]
    fn classifies_photos_lineart_and_transparent_ink() {
        let mut white_lineart = image::RgbaImage::from_pixel(64, 64, image::Rgba([255, 255, 255, 255]));
        for x in 12..52 {
            for y in 28..36 {
                white_lineart.put_pixel(x, y, image::Rgba([20, 20, 20, 255]));
            }
        }
        let bytes = png_bytes(&white_lineart);
        assert_eq!(
            classify_image(&bytes, "image/png"),
            ImageMeta { kind: "lineart", ink: Some("dark"), mono: true }
        );
        match probe_raster(&bytes) {
            ProbeOutcome::Ok(info) => assert_eq!((info.width, info.height, info.vector), (64, 64, false)),
            _ => panic!("raster probe should succeed"),
        }

        let mut photo = image::RgbaImage::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                photo.put_pixel(x, y, image::Rgba([(x * 4) as u8, (y * 4) as u8, 120, 255]));
            }
        }
        assert_eq!(classify_image(&png_bytes(&photo), "image/png"), ImageMeta::photo());

        let mut dark_ink = image::RgbaImage::new(64, 64);
        for x in 20..44 {
            for y in 20..44 {
                dark_ink.put_pixel(x, y, image::Rgba([10, 10, 10, 255]));
            }
        }
        assert_eq!(
            classify_image(&png_bytes(&dark_ink), "image/png"),
            ImageMeta { kind: "transparent", ink: Some("dark"), mono: true }
        );

        let mut light_ink = image::RgbaImage::new(64, 64);
        for x in 20..44 {
            for y in 20..44 {
                light_ink.put_pixel(x, y, image::Rgba([250, 250, 250, 255]));
            }
        }
        assert_eq!(
            classify_image(&png_bytes(&light_ink), "image/png"),
            ImageMeta { kind: "transparent", ink: Some("light"), mono: true }
        );

        let mut colored_ink = image::RgbaImage::new(64, 64);
        for x in 20..44 {
            for y in 20..44 {
                colored_ink.put_pixel(x, y, image::Rgba([210, 40, 40, 255]));
            }
        }
        assert_eq!(
            classify_image(&png_bytes(&colored_ink), "image/png"),
            ImageMeta { kind: "transparent", ink: Some("dark"), mono: false }
        );

        // Off-white textbook figure with a chart touching an edge is still
        // line art rather than a photograph.
        let mut diagram = image::RgbaImage::from_pixel(64, 64, image::Rgba([247, 245, 238, 255]));
        for x in 6..58 {
            for y in 24..30 {
                diagram.put_pixel(x, y, image::Rgba([30, 30, 30, 255]));
            }
        }
        assert_eq!(
            classify_image(&png_bytes(&diagram), "image/png"),
            ImageMeta { kind: "lineart", ink: Some("dark"), mono: true }
        );

        // A photo with only tiny transparent corners stays a photograph.
        let mut rounded_photo = image::RgbaImage::from_pixel(64, 64, image::Rgba([90, 120, 150, 255]));
        for x in 0..3 {
            for y in 0..3 {
                rounded_photo.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            }
        }
        assert_eq!(classify_image(&png_bytes(&rounded_photo), "image/png"), ImageMeta::photo());

        assert_eq!(
            classify_image(b"<svg/>", "image/svg+xml"),
            ImageMeta { kind: "vector", ink: None, mono: false }
        );
    }

    #[test]
    fn display_derivative_resizes_to_exact_device_width() {
        let limits = uly_core::Limits::default();
        // Photo: 800x600 JPEG source downscaled to 400 device px yields a 400x300 JPEG.
        let mut src = image::RgbImage::new(800, 600);
        for y in 0..600 {
            for x in 0..800 {
                src.put_pixel(x, y, image::Rgb([(x % 256) as u8, (y % 256) as u8, 120]));
            }
        }
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(src)
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .expect("encode jpeg");
        let (out, media_type) = display_derivative(&jpeg, "image/jpeg", 400, &ImageMeta::photo(), &limits)
            .expect("photo derivative");
        assert_eq!(media_type, "image/jpeg");
        match probe_raster(&out) {
            ProbeOutcome::Ok(p) => assert_eq!((p.width, p.height), (400, 300)),
            _ => panic!("derivative failed probe"),
        }

        // Line art: small PNG upscaled 2x stays PNG with exact target width.
        let small = image::RgbaImage::from_pixel(100, 80, image::Rgba([255, 255, 255, 255]));
        let bytes = png_bytes(&small);
        let meta = ImageMeta { kind: "lineart", ink: Some("dark"), mono: true };
        let (out, media_type) = display_derivative(&bytes, "image/png", 200, &meta, &limits)
            .expect("lineart derivative");
        assert_eq!(media_type, "image/png");
        match probe_raster(&out) {
            ProbeOutcome::Ok(p) => assert_eq!((p.width, p.height), (200, 160)),
            _ => panic!("derivative failed probe"),
        }

        // Same width / SVG / excessive upscale fall back to serving the original.
        assert!(display_derivative(&bytes, "image/png", 100, &meta, &limits).is_none());
        assert!(display_derivative(&bytes, "image/png", 500, &meta, &limits).is_none());
        assert!(display_derivative(&bytes, "image/svg+xml", 200, &meta, &limits).is_none());
    }
}
