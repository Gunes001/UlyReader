//! Conservative static-SVG validation for packaged image resources.
//!
//! Mirrors the reader's `probe_svg` policy: scripts, event handlers,
//! `foreignObject`, animation, external references and non-fragment `url(...)`
//! references are rejected. Only valid, bounded static SVG is embedded.

pub(crate) fn is_safe_svg(bytes: &[u8]) -> bool {
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t.strip_prefix('\u{feff}').unwrap_or(t),
        Err(_) => return false,
    };
    let lower = text.to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<!entity") {
        return false;
    }
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return false;
    };
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return false;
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
            return false;
        }
        for attr in node.attributes() {
            let attr_name = attr.name().to_ascii_lowercase();
            let value = attr.value();
            let value_lower = value.to_ascii_lowercase();
            if attr_name.starts_with("on") {
                return false;
            }
            if attr_name == "href" || attr_name.ends_with(":href") {
                if !value.trim().starts_with('#') {
                    return false;
                }
            }
            if attr_name == "externalresourcesrequired" {
                return false;
            }
            if attr_name == "base" && attr.namespace() == Some("http://www.w3.org/XML/1998/namespace") {
                return false;
            }
            if value_lower.contains("javascript:")
                || value_lower.contains("@import")
                || value_lower.contains("expression(")
            {
                return false;
            }
            if value_lower.contains("url(") && !all_urls_are_fragment_refs(&value_lower) {
                return false;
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
        return false;
    };
    if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return false;
    }
    let _ = (w.ceil().clamp(1.0, 1_000_000.0), h.ceil().clamp(1.0, 1_000_000.0));
    true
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
