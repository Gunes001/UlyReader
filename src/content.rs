//! Content pipeline: HTML allowlist sanitization, media-protocol rewriting,
//! image placeholder probing, and a conservative publisher CSS policy.

use crate::core::*;
use crate::media::{probe_raster, probe_svg, ProbeOutcome};
use ammonia::{Builder as AmmoniaBuilder, UrlRelative};
use lol_html::{element, rewrite_str, RewriteStrSettings};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

pub struct LazyResource {
    pub id: ResourceId,
    pub media_type: String,
    pub width: u32,
    pub height: u32,
}

pub struct NormalizedSection {
    pub document: SectionDocument,
    pub lazy: Vec<LazyResource>,
}

struct RewriteCtx<'a> {
    source: &'a mut dyn PublicationSource,
    base: ResourceBase,
    limits: &'a Limits,
    token: String,
    resources: Vec<ResourceInfo>,
    lazy: Vec<LazyResource>,
    seen_resources: HashSet<u32>,
}

pub fn normalize_section(
    raw: RawSection,
    source: &mut dyn PublicationSource,
    limits: &Limits,
    token: &str,
) -> Result<NormalizedSection, ContentError> {
    let mut raw_text = String::from_utf8(raw.bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
    if raw_text.starts_with('\u{feff}') {
        raw_text.drain(..'\u{feff}'.len_utf8());
    }
    if raw.media_type.eq_ignore_ascii_case("image/svg+xml") {
        raw_text = wrap_standalone_svg_document(&raw_text);
    }

    // Fixed-layout pages declare their source canvas in `<meta name="viewport">`.
    // Inline SVG cover pages (common in older fixed-layout EPUBs) are converted
    // to ordinary image placeholders; other static inline SVG is sanitized and
    // kept as a placeholder until after the HTML allowlist pass.
    let fixed_page = extract_viewport_dims(&raw_text).map(|(width, height)| crate::core::FixedPage { width, height });
    let fixed = fixed_page.is_some();
    let svg_pre = preprocess_inline_svgs(&raw_text, source, &raw.base, limits, token);
    let preprocessed_html = normalize_math_prefixes(&svg_pre.html);
    let preprocessed_html = simplify_mathml_maction(&preprocessed_html);
    let preprocessed_html = flatten_mathml_token_children(&preprocessed_html);
    let preprocessed_html = expand_mathml_mfenced(&preprocessed_html);
    let preprocessed_html = crate::core::normalize_mathml_tables(&preprocessed_html);

    // --- collect CSS before HTML sanitization strips <style>/<link> ---
    let mut css_inputs: Vec<(String, ResourceBase)> = Vec::new();
    for href in extract_link_stylesheets(&raw_text) {
        if let ResolveOutcome::Resource(res) = source.resolve_reference(&raw.base, &href) {
            if res.kind == ResourceKind::Stylesheet {
                if let Ok(bytes) = source.read_resource_prefix(&res, limits.css_sheet_bytes_max, true) {
                    css_inputs.push((String::from_utf8_lossy(&bytes).into_owned(), res.base.clone()));
                }
            }
        }
    }
    for block in extract_style_blocks(&raw_text) {
        css_inputs.push((block, raw.base.clone()));
    }

    // --- HTML allowlist sanitize ---
    let lang = extract_html_lang(&raw_text).or_else(|| raw.language.clone());
    let dir = extract_html_dir(&raw_text).unwrap_or_else(|| "ltr".into());
    let normalized_html = normalize_xhtml_self_closing(&preprocessed_html);
    let numbered_html = number_image_footnote_markers(&normalized_html);
    let mapped_html = map_semantic_attrs(&numbered_html);
    let cleaned_html = sanitize_html_with_layout(&mapped_html, fixed)?;
    // The raw XHTML buffers are no longer needed once sanitized and scanned;
    // release them before rewriting so peak transient memory stays bounded.
    drop(raw_text);
    drop(preprocessed_html);

    // --- rewrite images and links against the archive manifest ---
    let ctx = RefCell::new(RewriteCtx {
        source,
        base: raw.base.clone(),
        limits,
        token: token.to_string(),
        resources: svg_pre.resources,
        lazy: svg_pre.lazy,
        seen_resources: svg_pre.seen,
    });

    let mut fonts_ready: Vec<ResourceId> = Vec::new();
    let mut seen_fonts: HashSet<u32> = HashSet::new();
    let mut css_out = String::new();
    let mut css_total = 0usize;
    for (text, css_base) in css_inputs {
        if css_total + text.len() > limits.css_total_bytes_max {
            continue;
        }
        css_total += text.len();
        let cleaned = {
            let mut c = ctx.borrow_mut();
            let mut fonts_tmp = std::mem::take(&mut fonts_ready);
            let mut seen_tmp = std::mem::take(&mut seen_fonts);
            let out = sanitize_css_with_resources_for_layout(&text, c.source, &css_base, token, &mut fonts_tmp, &mut seen_tmp, fixed);
            fonts_ready = fonts_tmp;
            seen_fonts = seen_tmp;
            out
        };
        css_out.push_str(&cleaned);
        css_out.push('\n');
    }
    let img_ctx = &ctx;
    let link_ctx = &ctx;
    let settings = RewriteStrSettings::new()
        .append_element_content_handler(element!("img", move |el| {
            let mut ctx = img_ctx.borrow_mut();
            let Some(src) = el.get_attribute("src") else {
                el.remove_attribute("style");
                el.remove_attribute("width");
                el.remove_attribute("height");
                return Ok(());
            };
            let base = ctx.base.clone();
            let outcome = ctx.source.resolve_reference(&base, &src);
            let ResolveOutcome::Resource(res) = outcome else {
                el.remove();
                return Ok(());
            };
            if res.kind != ResourceKind::Image {
                el.remove();
                return Ok(());
            }
            // Capture publisher layout intent before replacing the placeholder.
            // HTML width/height and safe inline width/height are CSS px hints
            // (or percentages); they are kept as data attributes and clamped in
            // the frontend against the column, page budget and source pixels.
            let style_attr = el.get_attribute("style");
            let preserved_layout_style = if fixed { style_attr.clone() } else { None };
            let style_w = style_attr
                .as_deref()
                .and_then(|s| parse_style_dimension(s, "width"));
            let style_h = style_attr
                .as_deref()
                .and_then(|s| parse_style_dimension(s, "height"));
            let hint_w = style_w.clone().or_else(|| {
                el.get_attribute("width")
                    .as_deref()
                    .and_then(parse_dimension_hint)
            });
            let hint_h = style_h.clone().or_else(|| {
                el.get_attribute("height")
                    .as_deref()
                    .and_then(parse_dimension_hint)
            });

            let probe_limits = *ctx.limits;
            let is_svg = res.media_type.eq_ignore_ascii_case("image/svg+xml");
            let outcome = if is_svg {
                match ctx
                    .source
                    .read_resource_prefix(&res, probe_limits.image_bytes_max, true)
                {
                    Ok(bytes) => probe_svg(&bytes),
                    Err(_) => ProbeOutcome::Unknown,
                }
            } else {
                match ctx
                    .source
                    .read_resource_prefix(&res, probe_limits.image_probe_prefix_max, false)
                {
                    Ok(prefix) => probe_raster(&prefix),
                    Err(_) => ProbeOutcome::Unknown,
                }
            };
            let (w, h, vector) = match outcome {
                ProbeOutcome::Ok(info) => {
                    if !info.vector && !valid_dims(info.width, info.height, &probe_limits) {
                        el.remove();
                        return Ok(());
                    }
                    (info.width, info.height, info.vector)
                }
                ProbeOutcome::Invalid => {
                    el.remove();
                    return Ok(());
                }
                // Unknown/truncated header: bounded 3:2 fallback box, but use a
                // sensible intrinsic scale so the Retina sizing rule stays sane.
                ProbeOutcome::Unknown => (600, 400, false),
            };
            let inline_note_icon = is_inline_note_icon(&src, w, h);
            let alt = el.get_attribute("alt").unwrap_or_default();
            // Legacy EPUBs often ship formulas as low-resolution raster images
            // whose alt text carries the TeX/math source. Keep those at native
            // device-pixel density in the reader instead of upscaling them into
            // a soft derivative (which also lets the frontend keep inline
            // formulas in the text flow).
            let math_image = !fixed && !vector && !inline_note_icon && is_math_image_alt(&alt);
            let id = res.id;
            el.remove_attribute("src");
            el.remove_attribute("width");
            el.remove_attribute("height");
            let _ = el.set_attribute("data-uly-res", &id.0.to_string());
            let _ = el.set_attribute(
                "data-uly-src",
                &format!("reader://localhost/book/{}/r/{}", ctx.token, id.0),
            );
            let _ = el.set_attribute("data-uly-nw", &w.to_string());
            let _ = el.set_attribute("data-uly-nh", &h.to_string());
            if inline_note_icon {
                let _ = el.set_attribute("data-uly-note-ref", "1");
            }
            if math_image {
                let _ = el.set_attribute("data-uly-math", "1");
            }
            if vector {
                let _ = el.set_attribute("data-uly-svg", "1");
                let _ = el.set_attribute("data-uly-media", "vector");
            }
            if let Some(v) = hint_w {
                let _ = el.set_attribute("data-uly-aw", &v);
            }
            if let Some(v) = hint_h {
                let _ = el.set_attribute("data-uly-ah", &v);
            }
            let generated = format!(
                "--uly-nw: {w}; --uly-nh: {h}; aspect-ratio: {w} / {h}; object-fit: contain;"
            );
            let combined_style = if inline_note_icon {
                // Keep note glyphs attached to the annotated text at character
                // size; the frontend also skips block-image layout for them.
                format!(
                    "width: 1em; height: 1em; vertical-align: -0.15em; object-fit: contain; --uly-nw: {w}; --uly-nh: {h};"
                )
            } else if fixed {
                // Preserve publisher layout declarations and HTML width/height
                // attributes after our hydration variables so the publisher's
                // inline style wins on equal specificity.
                let mut parts: Vec<String> = vec![format!("--uly-nw: {w}"), format!("--uly-nh: {h}")];
                let attr_w = el
                    .get_attribute("width")
                    .as_deref()
                    .and_then(parse_dimension_hint);
                let attr_h = el
                    .get_attribute("height")
                    .as_deref()
                    .and_then(parse_dimension_hint);
                if style_w.is_none() {
                    if let Some(v) = attr_w {
                        parts.push(format!("width: {v}"));
                    }
                }
                if style_h.is_none() {
                    if let Some(v) = attr_h {
                        parts.push(format!("height: {v}"));
                    }
                }
                let layout = preserved_layout_style.unwrap_or_default();
                let layout = layout.trim().trim_end_matches(';').trim();
                if !layout.is_empty() {
                    parts.push(layout.to_string());
                } else {
                    parts.push(format!("aspect-ratio: {w} / {h}"));
                    parts.push("object-fit: contain".to_string());
                }
                parts.join("; ") + ";"
            } else {
                match preserved_layout_style {
                    Some(layout) if !layout.trim().is_empty() => {
                        format!("{}; {generated}", layout.trim().trim_end_matches(';'))
                    }
                    _ => generated,
                }
            };
            let _ = el.set_attribute("style", &combined_style);
            if ctx.seen_resources.insert(id.0) {
                ctx.resources.push(ResourceInfo {
                    id,
                    kind: ResourceKind::Image,
                    media_type: res.media_type.clone(),
                    width: Some(w),
                    height: Some(h),
                });
                ctx.lazy.push(LazyResource { id, media_type: res.media_type, width: w, height: h });
            }
            Ok(())
        }))
        .append_element_content_handler(element!("a[href]", move |el| {
            let mut ctx = link_ctx.borrow_mut();
            let href = el.get_attribute("href").unwrap_or_default();
            let base = ctx.base.clone();
            match ctx.source.resolve_link(&base, &href) {
                LinkOutcome::Section { section, fragment } => {
                    el.remove_attribute("href");
                    let _ = el.set_attribute("data-uly-section", &section.0.to_string());
                    if let Some(frag) = fragment {
                        let _ = el.set_attribute("data-uly-fragment", &frag);
                    }
                }
                LinkOutcome::External => {
                    el.remove_attribute("href");
                    let _ = el.set_attribute("data-uly-external", "1");
                }
                LinkOutcome::Missing => {
                    el.remove_attribute("href");
                }
            }
            Ok(())
        }));
    let mut html = rewrite_str(&cleaned_html, settings)
        .map_err(|e| ContentError::Malformed(format!("html rewrite: {e}")))?;
    // Restore sanitized inline SVG after the HTML allowlist/rewrite passes so
    // ammonia does not strip the SVG subtree and lol_html never rewrites it.
    for (id, svg) in svg_pre.svgs {
        let placeholder = format!("<span id=\"{id}\"></span>");
        if let Some(pos) = html.find(&placeholder) {
            html.replace_range(pos..pos + placeholder.len(), &svg);
        }
    }

    let ctx = ctx.into_inner();
    let document = SectionDocument {
        section: raw.section,
        html,
        css: css_out.trim().to_string(),
        lang,
        dir,
        resources: ctx.resources,
        fonts_ready,
        fixed_page,
    };
    Ok(NormalizedSection { document, lazy: ctx.lazy })
}

/// Normalize a publisher dimension hint. Unitless values and `px` are CSS px
/// (bounded to a sane range); percentages stay percentages for the frontend.
fn parse_dimension_hint(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some(pct) = s.strip_suffix('%') {
        let n: f64 = pct.trim().parse().ok()?;
        if n.is_finite() && n > 0.0 && n <= 100.0 {
            return Some(format!("{}%", format_number(n)));
        }
        return None;
    }
    let number = s.strip_suffix("px").unwrap_or(&s).trim();
    let n: f64 = number.parse().ok()?;
    if n.is_finite() && n >= 1.0 && n <= 10_000.0 {
        return Some(format_number(n));
    }
    None
}

fn format_number(n: f64) -> String {
    if (n - n.round()).abs() < 1e-6 {
        format!("{}", n.round() as i64)
    } else {
        let s = format!("{n:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn parse_style_dimension(style: &str, wanted: &str) -> Option<String> {
    for decl in style.split(';') {
        let Some((prop, value)) = decl.split_once(':') else { continue };
        if prop.trim().eq_ignore_ascii_case(wanted) {
            return parse_dimension_hint(value);
        }
    }
    None
}

/// Keep only safe width/height hints from a book's inline image style; all
/// other inline CSS is discarded before it can reach the DOM.
fn sanitize_semantic_attr(value: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    for tok in value.split_whitespace() {
        let clean: String = tok.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':')).collect();
        if clean.is_empty() { continue; }
        let lower = clean.to_ascii_lowercase();
        if out.iter().any(|s: &String| s == &lower) { continue; }
        out.push(lower);
        if out.len() >= 8 { break; }
    }
    if out.is_empty() { None } else { Some(out.join(" ")) }
}

/// SVG presentation properties that publisher CSS may set on fixed-layout
/// pages (for example Illustrator-style `.st0 { fill: ...; stroke: ... }`
/// rules emitted by standalone SVG spine documents). Their values are
/// validated separately because fragment-only `url(#id)` paint references are
/// legitimate and do not leave the archive.
const SVG_PRESENTATION_PROPS: &[&str] = &[
    "fill", "fill-opacity", "fill-rule", "stroke", "stroke-width", "stroke-linecap",
    "stroke-linejoin", "stroke-miterlimit", "stroke-dasharray", "stroke-dashoffset",
    "stroke-opacity", "marker", "marker-start", "marker-mid", "marker-end", "stop-color",
    "stop-opacity", "clip-rule", "clip-path", "mask", "color-interpolation",
    "color-rendering", "paint-order", "shape-rendering", "text-rendering",
    "image-rendering", "vector-effect", "dominant-baseline", "alignment-baseline",
    "baseline-shift", "font-variant", "font-stretch", "text-anchor", "text-decoration",
    "direction", "unicode-bidi", "writing-mode", "isolation",
];

const FIXED_LAYOUT_PROPS: &[&str] = &[
    "position", "top", "right", "bottom", "left", "inset", "width", "height",
    "min-width", "min-height", "max-width", "max-height", "z-index", "overflow",
    "overflow-x", "overflow-y", "box-sizing", "display", "float", "clear",
    "transform", "transform-origin", "opacity", "visibility",
    "color", "background", "background-color", "background-position", "background-size",
    "background-repeat", "border", "border-top", "border-right", "border-bottom", "border-left",
    "border-width", "border-style", "border-color", "border-radius", "border-collapse",
    "border-spacing", "border-top-width", "border-right-width", "border-bottom-width",
    "border-left-width", "border-top-style", "border-right-style", "border-bottom-style",
    "border-left-style", "border-top-color", "border-right-color", "border-bottom-color",
    "border-left-color", "border-top-left-radius", "border-top-right-radius",
    "border-bottom-left-radius", "border-bottom-right-radius",
    "font-family", "font-size", "font-weight", "font-style", "line-height",
    "letter-spacing", "word-spacing", "text-align", "text-indent", "text-transform",
    "text-decoration", "vertical-align", "white-space", "white-space-collapse",
    "flex", "flex-direction", "flex-wrap", "justify-content", "align-items", "align-self",
    "align-content", "gap", "row-gap", "column-gap", "order", "flex-grow", "flex-shrink",
    "flex-basis", "grid-template-columns", "grid-template-rows", "grid-column", "grid-row",
    "grid-area", "grid-auto-flow", "justify-items", "justify-self",
    "object-fit", "object-position", "mix-blend-mode",
    "margin", "margin-top", "margin-right", "margin-bottom", "margin-left",
    "padding", "padding-top", "padding-right", "padding-bottom", "padding-left",
    "list-style-type", "list-style-position",
];

fn fixed_value_forbidden(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    value.contains('\\')
        || value.contains('{')
        || value.contains('}')
        || value.contains(';')
        || value.contains('<')
        || value.contains('>')
        || lower.contains("url(")
        || lower.contains("expression")
        || lower.contains("javascript:")
        || lower.contains("behavior")
        || lower.contains('@')
        || lower.contains("var(")
        || lower.contains("env(")
        || lower.contains("attr(")
}

fn fixed_chars_safe(value: &str, allow_quotes: bool) -> bool {
    value.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '#' | ' ' | ',' | '.' | '%' | '(' | ')' | '-' | '+' | '_' | '/' | '*')
            || (allow_quotes && matches!(c, '\'' | '"'))
    })
}

fn fixed_balanced_parens(value: &str) -> bool {
    let mut depth = 0i32;
    for c in value.chars() {
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth < 0 {
                return false;
            }
        }
    }
    depth == 0
}

fn fixed_single_length(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "0" | "auto" | "none" | "inherit" | "initial" | "unset" | "fit-content"
            | "max-content" | "min-content" | "normal"
    ) {
        return true;
    }
    let idx = lower
        .find(|c: char| c.is_ascii_alphabetic() || c == '%')
        .unwrap_or(lower.len());
    let (num, unit) = lower.split_at(idx);
    if num.is_empty() || num == "-" || num == "+" || num == "." {
        return false;
    }
    let Ok(n) = num.parse::<f64>() else { return false; };
    if !n.is_finite() || n.abs() > 20_000.0 {
        return false;
    }
    match unit {
        "" | "%" | "px" | "pt" | "pc" | "em" | "rem" | "ex" | "ch" | "cm" | "mm" | "in"
        | "vw" | "vh" | "vmin" | "vmax" | "fr" => true,
        _ => false,
    }
}

fn fixed_length_value_safe(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if lower.contains('(') {
        return fixed_balanced_parens(&lower)
            && fixed_chars_safe(&lower, true)
            && !lower.contains("calc((") // harmless guard; balanced already checked
            && lower.matches('(').count() <= 4;
    }
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.is_empty() || parts.len() > 4 {
        return false;
    }
    parts.iter().all(|t| fixed_single_length(t))
}

fn fixed_layout_value_safe(prop: &str, value: &str) -> bool {
    if value.is_empty() || value.len() > 512 || fixed_value_forbidden(value) {
        return false;
    }
    let lower = value.trim().to_ascii_lowercase();
    match prop {
        "position" => matches!(lower.as_str(), "absolute" | "relative" | "static"),
        "display" => matches!(
            lower.as_str(),
            "block" | "inline" | "inline-block" | "flex" | "inline-flex" | "grid"
                | "inline-grid" | "table" | "table-row" | "table-cell" | "table-caption"
                | "list-item" | "none" | "contents"
        ),
        "overflow" | "overflow-x" | "overflow-y" => {
            matches!(lower.as_str(), "visible" | "hidden" | "clip" | "auto")
        }
        "z-index" => lower == "auto" || lower.parse::<i32>().map(|n| n.abs() <= 10_000).unwrap_or(false),
        "float" => matches!(lower.as_str(), "left" | "right" | "none"),
        "clear" => matches!(lower.as_str(), "left" | "right" | "both" | "none"),
        "box-sizing" => matches!(lower.as_str(), "border-box" | "content-box"),
        "font-family" => value.len() <= 256 && fixed_chars_safe(value, true),
        "font-size" => matches!(
            lower.as_str(),
            "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large"
                | "smaller" | "larger" | "inherit" | "initial"
        ) || fixed_length_value_safe(value),
        "object-fit" => matches!(lower.as_str(), "fill" | "contain" | "cover" | "none" | "scale-down"),
        "object-position" | "mix-blend-mode" => {
            fixed_chars_safe(value, false) && fixed_balanced_parens(value)
        }
        "opacity" => {
            lower == "inherit"
                || value
                    .parse::<f64>()
                    .map(|n| n.is_finite() && (0.0..=1.0).contains(&n))
                    .unwrap_or(false)
        }
        "transform" | "transform-origin" | "background-position" | "background-size"
        | "background-repeat" | "flex" | "flex-direction" | "flex-wrap" | "justify-content"
        | "align-items" | "align-self" | "align-content" | "flex-grow" | "flex-shrink"
        | "flex-basis" | "order" | "gap" | "row-gap" | "column-gap" => {
            fixed_chars_safe(value, false) && fixed_balanced_parens(value)
        }
        "color" | "background" | "background-color" | "border-color" | "border-top-color"
        | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            if lower == "transparent" || lower == "currentcolor" || lower.starts_with('#')
                || lower.starts_with("rgb(") || lower.starts_with("rgba(")
                || lower.starts_with("hsl(") || lower.starts_with("hsla(")
                || lower.starts_with("linear-gradient(") || lower.starts_with("radial-gradient(")
                || lower.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
            {
                fixed_chars_safe(value, true) && fixed_balanced_parens(value)
            } else {
                false
            }
        }
        "line-height" | "letter-spacing" | "word-spacing" | "text-indent"
        | "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height"
        | "top" | "right" | "bottom" | "left" | "inset" | "margin" | "margin-top"
        | "margin-right" | "margin-bottom" | "margin-left" | "padding" | "padding-top"
        | "padding-right" | "padding-bottom" | "padding-left" | "border-width"
        | "border-top-width" | "border-right-width" | "border-bottom-width"
        | "border-left-width" | "border-radius" | "border-top-left-radius"
        | "border-top-right-radius" | "border-bottom-left-radius"
        | "border-bottom-right-radius" | "grid-template-columns" | "grid-template-rows"
        | "grid-column" | "grid-row" | "grid-area" => fixed_length_value_safe(value),
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
        | "border-style" | "border-top-style" | "border-right-style"
        | "border-bottom-style" | "border-left-style" => {
            fixed_chars_safe(value, false) && fixed_balanced_parens(value)
        }
        "visibility" => matches!(lower.as_str(), "visible" | "hidden" | "collapse"),
        "white-space" | "white-space-collapse" => {
            matches!(lower.as_str(), "normal" | "nowrap" | "pre" | "pre-wrap" | "pre-line" | "collapse" | "preserve" | "break-spaces")
        }
        "text-transform" => matches!(lower.as_str(), "none" | "capitalize" | "uppercase" | "lowercase" | "full-width" | "full-size-kana"),
        "vertical-align" => fixed_chars_safe(value, false),
        "font-weight" => {
            lower.chars().all(|c| c.is_ascii_digit()) || matches!(lower.as_str(), "normal" | "bold" | "bolder" | "lighter" | "inherit")
        }
        "font-style" => matches!(lower.as_str(), "normal" | "italic" | "oblique" | "inherit"),
        "text-align" => matches!(lower.as_str(), "left" | "right" | "center" | "justify" | "start" | "end" | "inherit"),
        "list-style-type" | "list-style-position" => fixed_chars_safe(value, false),
        _ => fixed_chars_safe(value, true) && fixed_balanced_parens(value),
    }
}

fn fixed_svg_style_value_safe(value: &str) -> bool {
    if value.is_empty() || value.len() > 512 {
        return false;
    }
    if value.chars().any(|c| c.is_control() || matches!(c, '\\' | '{' | '}' | ';' | '<' | '>')) {
        return false;
    }
    if svg_value_has_bad_tokens(value) {
        return false;
    }
    value.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '#' | ' ' | ',' | '.' | '%' | '(' | ')' | '-' | '+' | '_' | '/' | '\'' | '"' | '*')
    })
}

fn color_keyword_pass_through(lower: &str) -> bool {
    matches!(
        lower,
        "transparent" | "currentcolor" | "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    )
}

fn color_value_safe(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || v.len() > 64 {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    for bad in ["url(", "var(", "env(", "expression", "javascript:", "behavior", "calc(", "attr("] {
        if lower.contains(bad) {
            return false;
        }
    }
    if let Some(hex) = lower.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit());
    }
    for prefix in ["rgb(", "rgba(", "hsl(", "hsla("] {
        if lower.starts_with(prefix) {
            if !lower.ends_with(')') {
                return false;
            }
            let inner = &lower[prefix.len()..lower.len() - 1];
            return !inner.is_empty()
                && inner.len() <= 60
                && inner
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, ' ' | ',' | '.' | '%' | '/' | '+' | '-'));
        }
    }
    color_keyword_pass_through(&lower)
        || (lower.len() <= 32 && lower.chars().all(|c| c.is_ascii_alphabetic() || c == '-'))
}

fn transform_color(value: &str, var_name: &str, fixed: bool) -> Option<String> {
    if !color_value_safe(value) {
        return None;
    }
    let v = value.trim();
    if fixed || color_keyword_pass_through(&v.to_ascii_lowercase()) {
        return Some(v.to_string());
    }
    Some(format!("var({var_name}, {v})"))
}

fn split_css_value_tokens(value: &str) -> Option<Vec<&str>> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth = 0i32;
    for (i, ch) in value.char_indices() {
        if ch.is_control() || matches!(ch, '\\' | '{' | '}' | ';' | '"' | '\'') {
            return None;
        }
        match ch {
            '(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
                if start.is_none() {
                    start = Some(i);
                }
            }
            c if c.is_whitespace() && depth == 0 => {
                if let Some(s) = start.take() {
                    tokens.push(&value[s..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if depth != 0 {
        return None;
    }
    if let Some(s) = start {
        tokens.push(&value[s..]);
    }
    if tokens.is_empty() || tokens.len() > 8 {
        return None;
    }
    Some(tokens)
}

fn token_number_unit(token: &str) -> Option<(f64, String)> {
    let lower = token.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let mut num = String::new();
    let mut unit = String::new();
    for (i, ch) in lower.char_indices() {
        if ch.is_ascii_digit() || ch == '.' || (ch == '-' && i == 0) {
            num.push(ch);
        } else {
            unit = lower[i..].to_string();
            break;
        }
    }
    if num.is_empty() || num == "-" || num == "." {
        return None;
    }
    let n = num.parse::<f64>().ok()?;
    if !n.is_finite() {
        return None;
    }
    Some((n, unit))
}

fn bounded_length_token(token: &str, allow_negative: bool, max_em: f64, max_px: f64, max_pct: f64) -> bool {
    let lower = token.trim().to_ascii_lowercase();
    if lower == "0" {
        return true;
    }
    let Some((n, unit)) = token_number_unit(&lower) else {
        return false;
    };
    if n < 0.0 && !allow_negative {
        return false;
    }
    let abs = n.abs();
    match unit.as_str() {
        "em" | "rem" => abs <= max_em,
        "px" => abs <= max_px,
        "%" => max_pct > 0.0 && abs <= max_pct,
        _ => false,
    }
}

fn border_style_keyword(lower: &str) -> bool {
    matches!(
        lower,
        "none" | "hidden" | "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset"
    )
}

fn border_width_token_safe(token: &str) -> bool {
    let lower = token.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "thin" | "medium" | "thick" | "0") {
        return true;
    }
    let Some((n, unit)) = token_number_unit(&lower) else {
        return false;
    };
    if n < 0.0 {
        return false;
    }
    match unit.as_str() {
        "px" => n <= 16.0,
        "em" | "rem" => n <= 2.0,
        "pt" => n <= 12.0,
        _ => false,
    }
}

fn sanitize_border_color_list(value: &str, fixed: bool) -> Option<String> {
    let tokens = split_css_value_tokens(value)?;
    if tokens.len() > 4 {
        return None;
    }
    let mut out = Vec::new();
    for token in tokens {
        out.push(transform_color(token, "--uly-pub-border", fixed)?);
    }
    Some(out.join(" "))
}

fn sanitize_border_shorthand(value: &str, fixed: bool) -> Option<String> {
    let tokens = split_css_value_tokens(value)?;
    if tokens.len() > 5 {
        return None;
    }
    let mut out = Vec::new();
    let (mut has_style, mut has_width, mut has_color) = (false, false, false);
    for token in tokens {
        let lower = token.to_ascii_lowercase();
        if border_style_keyword(&lower) {
            if has_style {
                return None;
            }
            has_style = true;
            out.push(token.to_string());
        } else if border_width_token_safe(token) {
            if has_width {
                return None;
            }
            has_width = true;
            out.push(token.to_string());
        } else if color_value_safe(token) {
            if has_color {
                return None;
            }
            has_color = true;
            out.push(transform_color(token, "--uly-pub-border", fixed)?);
        } else {
            return None;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out.join(" "))
    }
}

fn border_style_list_safe(value: &str) -> bool {
    let Some(tokens) = split_css_value_tokens(value) else {
        return false;
    };
    tokens.len() <= 4 && tokens.iter().all(|token| border_style_keyword(&token.to_ascii_lowercase()))
}

fn border_width_list_safe(value: &str) -> bool {
    let Some(tokens) = split_css_value_tokens(value) else {
        return false;
    };
    tokens.len() <= 4 && tokens.iter().all(|token| border_width_token_safe(token))
}

fn border_radius_safe(value: &str) -> bool {
    let Some(tokens) = split_css_value_tokens(value) else {
        return false;
    };
    tokens.len() <= 4
        && tokens
            .iter()
            .all(|token| bounded_length_token(token, false, 8.0, 72.0, 50.0))
}

fn display_value_safe(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "block"
            | "inline"
            | "inline-block"
            | "list-item"
            | "table"
            | "inline-table"
            | "table-row"
            | "table-row-group"
            | "table-header-group"
            | "table-footer-group"
            | "table-cell"
            | "table-caption"
            | "table-column"
            | "table-column-group"
    )
}

fn font_size_value_safe(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "xx-small"
            | "x-small"
            | "small"
            | "medium"
            | "large"
            | "x-large"
            | "xx-large"
            | "xxx-large"
            | "smaller"
            | "larger"
            | "inherit"
            | "initial"
            | "unset"
    ) {
        return true;
    }
    let Some((n, unit)) = token_number_unit(&lower) else {
        return false;
    };
    if n <= 0.0 {
        return false;
    }
    match unit.as_str() {
        "em" | "rem" | "ex" | "ch" => n <= 10.0,
        "px" => n <= 96.0,
        "pt" => n <= 72.0,
        "%" => n <= 400.0,
        _ => false,
    }
}

fn size_value_safe(value: &str, max_width: bool) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "auto" | "inherit" | "initial" | "unset") {
        return true;
    }
    if max_width && lower == "none" {
        return true;
    }
    let Some(tokens) = split_css_value_tokens(value) else {
        return false;
    };
    tokens.len() == 1 && bounded_length_token(tokens[0], false, 12.0, 300.0, 100.0)
}

/// Validate and, for reflow books, wrap publisher colors in reader-owned custom
/// properties so the theme-dominant color mode can remap them without touching
/// the sanitized stylesheet again. In default publisher mode the fallback is
/// the original color.
fn sanitize_reflow_value(prop: &str, value: &str) -> Option<String> {
    match prop {
        "color" | "text-decoration-color" => transform_color(value, "--uly-pub-color", false),
        "background-color" => transform_color(value, "--uly-pub-bg", false),
        "background" => {
            let lower = value.trim().to_ascii_lowercase();
            if matches!(lower.as_str(), "none" | "inherit" | "initial" | "unset") {
                Some(value.trim().to_string())
            } else {
                transform_color(value, "--uly-pub-bg", false)
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            sanitize_border_shorthand(value, false)
        }
        "border-color" | "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            sanitize_border_color_list(value, false)
        }
        "border-style" | "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            border_style_list_safe(value).then(|| value.trim().to_string())
        }
        "border-width" | "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            border_width_list_safe(value).then(|| value.trim().to_string())
        }
        "border-radius" | "border-top-left-radius" | "border-top-right-radius"
        | "border-bottom-left-radius" | "border-bottom-right-radius" => {
            border_radius_safe(value).then(|| value.trim().to_string())
        }
        "display" => display_value_safe(value).then(|| value.trim().to_string()),
        "font-size" => font_size_value_safe(value).then(|| value.trim().to_string()),
        "width" | "height" => size_value_safe(value, false).then(|| value.trim().to_string()),
        "max-width" => size_value_safe(value, true).then(|| value.trim().to_string()),
        "text-indent" => {
            (value.len() <= 80
                && split_css_value_tokens(value)
                    .map(|t| t.len() == 1 && bounded_length_token(t[0], true, 8.0, 72.0, 20.0))
                    .unwrap_or(false))
            .then(|| value.trim().to_string())
        }
        "margin" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left"
        | "padding" | "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => {
            spacing_value_safe(prop, value).then(|| value.trim().to_string())
        }
        "text-decoration" => text_decoration_value_safe(value).then(|| value.trim().to_string()),
        _ => Some(value.trim().to_string()),
    }
}

fn sanitize_inline_style_with_layout(style: &str, fixed: bool) -> Option<String> {
    let mut out = Vec::new();
    let max_decls = if fixed { 24 } else { 16 };
    for decl in style.split(';') {
        let Some((prop, raw_value)) = decl.split_once(':') else { continue; };
        let prop = prop.trim().to_ascii_lowercase();
        let value_owned = strip_important(raw_value);
        let value = value_owned.trim();
        if value.is_empty() || value.len() > 256 { continue; }
        let lower_val = value.to_ascii_lowercase();
        if value.contains('\\')
            || value.contains('{')
            || value.contains('}')
            || lower_val.contains("url(")
            || lower_val.contains("expression")
            || lower_val.contains("javascript:")
            || lower_val.contains("behavior")
            || lower_val.contains('@')
            || lower_val.contains("var(")
            || lower_val.contains("env(")
        {
            continue;
        }
        if fixed && FIXED_LAYOUT_PROPS.contains(&prop.as_str()) {
            if !fixed_layout_value_safe(&prop, value) {
                continue;
            }
            out.push(format!("{prop}: {value}"));
            if out.len() >= max_decls { break; }
            continue;
        }
        let allowed = matches!(
            prop.as_str(),
            "font-style" | "font-weight" | "font-variant" | "font-variant-caps" | "font-variant-numeric" | "font-variant-ligatures" | "font-variant-east-asian"
                | "font-family" | "font-size" | "text-transform"
                | "text-align" | "text-indent" | "text-decoration" | "text-decoration-line" | "text-decoration-style" | "text-decoration-thickness"
                | "text-decoration-color" | "text-decoration-skip-ink" | "text-underline-offset" | "text-underline-position"
                | "vertical-align" | "letter-spacing" | "word-spacing" | "line-height"
                | "white-space-collapse" | "word-break" | "line-break" | "overflow-wrap" | "hyphens"
                | "ruby-position" | "ruby-align"
                | "color" | "background" | "background-color"
                | "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
                | "border-color" | "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color"
                | "border-style" | "border-width" | "border-radius"
                | "border-top-left-radius" | "border-top-right-radius" | "border-bottom-left-radius" | "border-bottom-right-radius"
                | "display" | "width" | "height" | "max-width"
                | "margin" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left"
                | "padding" | "padding-top" | "padding-right" | "padding-bottom" | "padding-left"
        );
        if !allowed { continue; }
        if prop == "text-align" {
            let v = lower_val.as_str();
            if !matches!(v, "left" | "right" | "center" | "justify" | "start" | "end") { continue; }
        }
        let output_value = if fixed {
            value.to_string()
        } else {
            match sanitize_reflow_value(&prop, value) {
                Some(v) => v,
                None => continue,
            }
        };
        out.push(format!("{prop}: {output_value}"));
        if out.len() >= max_decls { break; }
    }
    if out.is_empty() { None } else { Some(out.join("; ")) }
}

fn sanitize_math_style(style: &str) -> Option<String> {
    fn safe_math_value(value: &str) -> bool {
        let v = value.trim();
        if v.is_empty() || v.len() > 128 { return false; }
        let lower = v.to_ascii_lowercase();
        if lower.contains("url(")
            || lower.contains("expression")
            || lower.contains("javascript:")
            || lower.contains("behavior")
            || lower.contains("var(")
            || v.contains('\\')
            || v.contains('{')
            || v.contains('}')
            || v.contains(';')
            || v.contains('@')
        {
            return false;
        }
        v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | ' ' | ',' | '.' | '%' | '(' | ')' | '-' | '+' | '_' | '/'))
    }
    let mut out = Vec::new();
    for decl in style.split(';') {
        let Some((prop, raw_value)) = decl.split_once(':') else { continue; };
        let prop = prop.trim().to_ascii_lowercase();
        let value_owned = strip_important(raw_value);
        let value = value_owned.trim();
        if !safe_math_value(value) { continue; }
        let lower_val = value.to_ascii_lowercase();
        match prop.as_str() {
            "font-size" => {
                let valid = matches!(
                    lower_val.as_str(),
                    "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large" | "smaller" | "larger"
                ) || {
                    let (num, unit) = lower_val.split_at(lower_val.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(lower_val.len()));
                    let n: f64 = num.parse().unwrap_or(f64::NAN);
                    n.is_finite() && n > 0.0 && match unit {
                        "em" | "rem" | "ex" => n <= 6.0,
                        "px" => n <= 96.0,
                        "%" => n <= 400.0,
                        _ => false,
                    }
                };
                if valid { out.push(format!("font-size: {value}")); }
            }
            "color" | "background-color" | "border-color" => {
                if lower_val == "transparent" || lower_val == "currentcolor" || lower_val.starts_with('#')
                    || lower_val.starts_with("rgb(") || lower_val.starts_with("rgba(")
                    || lower_val.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
                {
                    out.push(format!("{prop}: {value}"));
                }
            }
            "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
            | "border-style" | "border-width" => {
                out.push(format!("{prop}: {value}"));
            }
            "vertical-align" | "text-align" | "line-height" | "padding" | "margin" => {
                if prop == "text-align" {
                    if !matches!(lower_val.as_str(), "left" | "right" | "center" | "start" | "end") { continue; }
                }
                out.push(format!("{prop}: {value}"));
            }
            _ => {}
        }
        if out.len() >= 8 { break; }
    }
    if out.is_empty() { None } else { Some(out.join("; ")) }
}

fn sanitize_img_style_hints(style: &str) -> Option<String> {
    let mut out = Vec::new();
    for wanted in ["width", "height"] {
        if let Some(value) = parse_style_dimension(style, wanted) {
            out.push(format!("{wanted}: {value}"));
        }
    }
    (!out.is_empty()).then(|| out.join("; "))
}

fn valid_dims(w: u32, h: u32, limits: &Limits) -> bool {
    w <= limits.image_dimension_max
        && h <= limits.image_dimension_max
        && (w as u64).saturating_mul(h as u64) <= limits.image_pixels_max
}

/// Publishers often use a tiny raster glyph (`note.png`, `footnote.gif`, …) as
/// an inline footnote marker inside `<sup><a class="duokan-footnote">…</a></sup>`.
/// Publisher `width` rules are dropped by the CSS policy, so the generic image
/// path would size this 48×48 icon from its natural pixels and turn it into a
/// line-breaking illustration. Tag compact note-icon assets so the reader can
/// render them as text-sized inline markers instead.
fn is_note_icon_src(src: &str) -> bool {
    let file = src.split(['?', '#']).next().unwrap_or(src);
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    stem == "note"
        || stem.starts_with("note_")
        || stem.starts_with("note-")
        || stem.ends_with("_note")
        || stem.ends_with("-note")
        || stem.contains("footnote")
        || stem.contains("endnote")
        || stem.contains("noteref")
}

fn is_inline_note_icon(src: &str, w: u32, h: u32) -> bool {
    if w == 0 || h == 0 || w > 128 || h > 128 {
        return false;
    }
    is_note_icon_src(src)
}

fn ascii_starts_with_ci(haystack: &str, at: usize, needle: &[u8]) -> bool {
    let b = haystack.as_bytes();
    if at + needle.len() > b.len() {
        return false;
    }
    needle
        .iter()
        .enumerate()
        .all(|(i, c)| b[at + i].to_ascii_lowercase() == c.to_ascii_lowercase())
}

fn tag_name_boundary_ok(html: &str, at: usize) -> bool {
    let b = html.as_bytes();
    at < b.len() && (b[at].is_ascii_whitespace() || b[at] == b'/' || b[at] == b'>')
}

fn find_html_tag_end(html: &str, start: usize) -> usize {
    let b = html.as_bytes();
    let mut i = start;
    let mut quote = 0u8;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'>' {
            return i + 1;
        }
        i += 1;
    }
    b.len()
}

/// Nearest still-open `<a>` before `limit`. A `</a>` encountered first means
/// any earlier anchor has already closed and cannot enclose the image.
fn last_open_anchor_before(html: &str, limit: usize) -> Option<usize> {
    let b = html.as_bytes();
    let mut i = limit;
    while i >= 2 {
        i -= 1;
        if b[i] != b'<' {
            continue;
        }
        if ascii_starts_with_ci(html, i, b"</a") && tag_name_boundary_ok(html, i + 3) {
            return None;
        }
        if ascii_starts_with_ci(html, i, b"<a") && tag_name_boundary_ok(html, i + 2) {
            return Some(i);
        }
    }
    None
}

fn next_anchor_close_after(html: &str, from: usize) -> Option<usize> {
    let b = html.as_bytes();
    let mut i = from;
    while i + 2 < b.len() {
        if b[i] == b'<' && ascii_starts_with_ci(html, i, b"</a") && tag_name_boundary_ok(html, i + 3) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn footnote_ref_number(value: &str) -> Option<String> {
    let v = value.trim().trim_start_matches('#');
    let lower = v.to_ascii_lowercase();
    if !lower.contains("footnote") && !lower.contains("endnote") && !lower.contains("noteref") {
        return None;
    }
    let tail = v.rsplit('_').next().unwrap_or("");
    if tail.is_empty() || tail.len() > 4 || !tail.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if tail == "0" {
        return None;
    }
    Some(tail.to_string())
}

fn is_note_anchor_tag(tag: &str) -> bool {
    let attrs = parse_tag_attrs(tag);
    let class = attrs.get("class").map(String::as_str).unwrap_or("").to_ascii_lowercase();
    let href = attrs.get("href").map(String::as_str).unwrap_or("").to_ascii_lowercase();
    let id = attrs.get("id").map(String::as_str).unwrap_or("").to_ascii_lowercase();
    class
        .split_whitespace()
        .any(|c| c == "duokan-footnote" || c == "noteref" || c.contains("footnote"))
        || href.contains("footnotebookmark")
        || id.contains("footnotebookmark")
}

/// Some publishers draw note markers as a shared image glyph and rely only on
/// the link ID/href for numbering. Synthesize the visible ordinal inside that
/// same anchor so readers can match it to the chapter-end numbered note list.
fn number_image_footnote_markers(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 64);
    let mut i = 0usize;
    while i < bytes.len() {
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..].find("-->").map(|p| i + 4 + p + 3).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if html[i..].starts_with("<![CDATA[") {
            let end = html[i + 9..].find("]]>").map(|p| i + 9 + p + 3).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            let end = html[i..].find('>').map(|p| i + p + 1).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'<' && ascii_starts_with_ci(html, i, b"<img") && tag_name_boundary_ok(html, i + 4) {
            let tag_end = find_html_tag_end(html, i);
            let tag = &html[i..tag_end];
            let attrs = parse_tag_attrs(tag);
            let src = attrs.get("src").map(String::as_str).unwrap_or("");
            if is_note_icon_src(src) {
                if let Some(a_start) = last_open_anchor_before(html, i) {
                    let a_end = find_html_tag_end(html, a_start);
                    let a_tag = &html[a_start..a_end];
                    if is_note_anchor_tag(a_tag) {
                        let a_attrs = parse_tag_attrs(a_tag);
                        let number = a_attrs
                            .get("href")
                            .and_then(|v| footnote_ref_number(v))
                            .or_else(|| a_attrs.get("id").and_then(|v| footnote_ref_number(v)));
                        if let Some(number) = number {
                            let close = next_anchor_close_after(html, tag_end).unwrap_or(html.len());
                            if !html[a_end..close].contains("ul-note-number") {
                                out.push_str(tag);
                                out.push_str("<span class=\"ul-note-number\">");
                                out.push_str(&number);
                                out.push_str("</span>");
                                i = tag_end;
                                continue;
                            }
                        }
                    }
                }
            }
            out.push_str(tag);
            i = tag_end;
            continue;
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
fn sanitize_html(raw: &str) -> Result<String, ContentError> {
    sanitize_html_with_layout(raw, false)
}

fn sanitize_html_with_layout(raw: &str, fixed: bool) -> Result<String, ContentError> {
    let mut clean_content: HashSet<&'static str> = HashSet::new();
    for tag in [
        "script", "style", "iframe", "object", "embed", "form", "svg", "template", "noscript", "title",
        "head", "meta", "link", "base", "audio", "video", "source", "track", "input", "button",
        "select", "textarea", "option", "frameset", "frame", "applet", "portal",
        // Drop MathML annotations (may contain TeX/HTML payloads) entirely.
        "annotation", "annotation-xml",
    ] {
        clean_content.insert(tag);
    }
    // Keep <canvas> fallback content (the tag is stripped by allowlist), so
    // books that provide "canvas not supported" text remain readable.

    let mut attr_map: HashMap<&'static str, HashSet<&'static str>> = HashMap::new();
    attr_map.insert("a", ["href"].into_iter().collect());
    attr_map.insert(
        "img",
        ["src", "alt", "width", "height", "style"].into_iter().collect(),
    );
    attr_map.insert("td", ["colspan", "rowspan"].into_iter().collect());
    attr_map.insert("th", ["colspan", "rowspan", "scope"].into_iter().collect());
    attr_map.insert("ol", ["start", "reversed", "type"].into_iter().collect());
    attr_map.insert("col", ["span"].into_iter().collect());
    attr_map.insert("colgroup", ["span"].into_iter().collect());
    attr_map.insert("time", ["datetime"].into_iter().collect());
    attr_map.insert("del", ["datetime"].into_iter().collect());
    attr_map.insert("ins", ["datetime"].into_iter().collect());
    attr_map.insert("details", ["open"].into_iter().collect());
    // MathML attributes (presentation subset). `xmlns` is required for MathML
    // rendering in HTML; `alttext` is common in EPUB math.
    let math_attrs: HashSet<&'static str> = [
        "xmlns", "display", "dir", "mathbackground", "mathcolor", "mathsize",
        "mathvariant", "scriptlevel", "displaystyle", "scriptsizemultiplier",
        "scriptminsize",
        "columnalign", "columnspacing", "columnlines", "columnwidth", "equalcolumns",
        "equalrows", "framespacing", "rowalign", "rowlines", "rowspacing", "frame",
        "width", "height", "depth", "voffset", "lspace", "rspace", "minsize",
        "maxsize", "stretchy", "symmetric", "fence", "separator", "separators",
        "accent", "accentunder", "movablelimits", "largeop", "linethickness",
        "numalign", "denomalign", "bevelled", "notation", "open", "close",
        "form", "side", "minlabelspacing", "columnspan", "rowspan", "border",
        "alttext", "encoding",
        // MathML 3 / Core line-breaking and alignment attributes
        "linebreak", "linebreakstyle", "linebreakmultchar", "indentalign",
        "indentalignfirst", "indentalignlast", "indentshift", "indentshiftfirst",
        "indentshiftlast", "indenttarget", "prefix", "postfix", "infix",
        "integer", "alignmentscope", "charalign", "charspacing", "groupalign",
        "shift", "stackalign", "scriptalign", "lquote", "rquote",
        "actiontype", "selection",
    ]
    .into_iter()
    .collect();
    for tag in [
        "math", "mrow", "mi", "mn", "mo", "mtext", "mspace", "ms", "mfrac", "msqrt", "mroot",
        "mstyle", "merror", "mpadded", "mphantom", "menclose", "msub", "msup", "msubsup",
        "munder", "mover", "munderover", "mmultiscripts", "mprescripts", "none",
        "mtable", "mtr", "mtd", "mlabeledtr", "mfenced", "semantics", "maction",
    ] {
        attr_map.insert(tag, math_attrs.clone());
    }

    let mut builder = AmmoniaBuilder::default();
    builder
        .tags(allowed_tags())
        .clean_content_tags(clean_content)
        .generic_attributes(["id", "class", "lang", "dir", "title", "style", "hidden", "data-epub-type", "data-role"].into_iter().collect())
        .tag_attributes(attr_map)
        // Absolute URLs on a/img pass through ammonia only so the post-pass can
        // classify them (external links are made inert; remote images are removed).
        // Both handlers always remove href/src; no URL attribute from the book survives.
        .url_schemes(["http", "https", "mailto", "tel"].into_iter().collect())
        .url_relative(UrlRelative::PassThrough)
        .link_rel(None)
        .strip_comments(true)
        .attribute_filter(move |element, attribute, value| {
            if attribute == "style" {
                if is_mathml_tag(&element.to_ascii_lowercase()) {
                    return sanitize_math_style(value).map(Cow::Owned);
                }
                if element == "img" && !fixed {
                    return sanitize_img_style_hints(value).map(Cow::Owned);
                }
                return sanitize_inline_style_with_layout(value, fixed).map(Cow::Owned);
            }
            if matches!(attribute, "href" | "src") {
                let lower = value.trim().to_ascii_lowercase();
                if lower.starts_with("javascript:")
                    || lower.starts_with("data:")
                    || lower.starts_with("vbscript:")
                    || lower.starts_with("file:")
                    || lower.contains("javascript:")
                {
                    return None;
                }
            }
            if attribute == "data-epub-type" || attribute == "data-role" {
                let cleaned = sanitize_semantic_attr(value);
                return cleaned.map(Cow::Owned);
            }
            Some(Cow::Borrowed(value))
        });
    let doc = builder.clean(raw);
    Ok(doc.to_string())
}

// ---------------------------------------------------------------------------
// Raw HTML pre-scans for CSS (not security boundaries; ammonia removes leftovers)
// ---------------------------------------------------------------------------

fn extract_html_dir(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<html")?;
    let after = start + 5;
    if after >= html.len() { return None; }
    let b = html.as_bytes();
    if !(b[after] == b'>' || b[after].is_ascii_whitespace() || b[after] == b'/') { return None; }
    let end_rel = html[after..].find('>')?;
    let attrs = parse_tag_attrs(&html[after..after + end_rel]);
    let v = attrs.get("dir")?.trim().to_ascii_lowercase();
    match v.as_str() {
        "ltr" | "rtl" | "auto" => Some(v),
        _ => None,
    }
}

fn extract_html_lang(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<html")?;
    let after = start + 5;
    if after >= html.len() {
        return None;
    }
    let b = html.as_bytes();
    if !(b[after] == b'>' || b[after].is_ascii_whitespace() || b[after] == b'/') {
        return None;
    }
    let end_rel = html[after..].find('>')?;
    let attrs = parse_tag_attrs(&html[after..after + end_rel]);
    for key in ["lang", "xml:lang"] {
        if let Some(v) = attrs.get(key) {
            let v = v.trim();
            if !v.is_empty() && v.len() <= 64 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn extract_style_blocks(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while let Some(rel) = lower[idx..].find("<style") {
        let start = idx + rel;
        let after_name = start + 6;
        if after_name >= bytes.len() {
            break;
        }
        let next = bytes[after_name];
        if !(next == b'>' || next.is_ascii_whitespace()) {
            idx = after_name;
            continue;
        }
        let Some(open_rel) = lower[after_name..].find('>') else { break };
        let content_start = after_name + open_rel + 1;
        let Some(close_rel) = lower[content_start..].find("</style") else { break };
        let content_end = content_start + close_rel;
        out.push(html[content_start..content_end].to_string());
        idx = content_end + 8;
    }
    out
}

fn extract_link_stylesheets(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while let Some(rel) = lower[idx..].find("<link") {
        let start = idx + rel;
        let after_name = start + 5;
        if after_name >= bytes.len() {
            break;
        }
        let next = bytes[after_name];
        if !(next == b'>' || next == b'/' || next.is_ascii_whitespace()) {
            idx = after_name;
            continue;
        }
        let Some(end_rel) = html[after_name..].find('>') else { break };
        let tag = &html[after_name..after_name + end_rel];
        let attrs = parse_tag_attrs(tag);
        let rel_val = attrs.get("rel").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        if rel_val.split_whitespace().any(|r| r == "stylesheet") {
            if let Some(href) = attrs.get("href") {
                if out.len() < 16 {
                    out.push(href.clone());
                }
            }
        }
        idx = after_name + end_rel + 1;
    }
    out
}

fn find_tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn svg_root_viewport(root: roxmltree::Node<'_, '_>) -> Option<(u32, u32)> {
    let parse_dim = |raw: &str| -> Option<u32> {
        let s = raw.trim().trim_end_matches("px").trim();
        let n: f64 = s.parse().ok()?;
        if !n.is_finite() || n <= 0.0 || n > 10_000.0 {
            return None;
        }
        Some((n.round() as u32).max(1))
    };
    if let Some(viewbox) = root.attribute("viewBox").or_else(|| root.attribute("viewbox")) {
        let nums: Vec<f64> = viewbox
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse::<f64>().ok())
            .collect();
        if nums.len() == 4
            && nums[0].is_finite()
            && nums[1].is_finite()
            && nums[2].is_finite()
            && nums[3].is_finite()
            && nums[2] > 0.0
            && nums[3] > 0.0
            && nums[2] <= 10_000.0
            && nums[3] <= 10_000.0
        {
            return Some(((nums[2].round() as u32).max(1), (nums[3].round() as u32).max(1)));
        }
    }
    let w = root.attribute("width").and_then(parse_dim);
    let h = root.attribute("height").and_then(parse_dim);
    match (w, h) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    }
}

/// Standalone SVG spine documents are wrapped in a minimal XHTML shell with a
/// viewport so the normal fixed-layout + inline-SVG sanitizer handles them.
fn wrap_standalone_svg_document(raw: &str) -> String {
    let parsed = roxmltree::Document::parse(raw).ok();
    let Some(root) = parsed.as_ref().map(|doc| doc.root_element()) else {
        return "<html><body></body></html>".to_string();
    };
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return "<html><body></body></html>".to_string();
    }
    let svg = {
        let range = root.range();
        raw[range].to_string()
    };
    let meta = svg_root_viewport(root)
        .map(|(w, h)| format!("<meta name=\"viewport\" content=\"width={w}, height={h}\"/>"))
        .unwrap_or_default();
    format!("<html><head>{meta}</head><body>{svg}</body></html>")
}

/// Extract the intrinsic page dimensions from `<meta name="viewport"
/// content="width=1747, height=2479">`.
fn extract_viewport_dims(html: &str) -> Option<(u32, u32)> {
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut idx = 0usize;
    while let Some(rel) = lower[idx..].find("<meta") {
        let start = idx + rel;
        let after_name = start + 5;
        let Some(next) = bytes.get(after_name).copied() else { break };
        if !(next == b'>' || next == b'/' || next.is_ascii_whitespace()) {
            idx = after_name;
            continue;
        }
        let Some(end) = find_tag_end(html, start) else { break };
        let tag_end = end - 1;
        let attrs = parse_tag_attrs(&html[after_name..tag_end]);
        let is_viewport = attrs
            .get("name")
            .map(|n| n.trim().eq_ignore_ascii_case("viewport"))
            .unwrap_or(false);
        if is_viewport {
            if let Some(content) = attrs.get("content") {
                if let Some(dims) = parse_viewport_dims(content) {
                    return Some(dims);
                }
            }
        }
        idx = end;
    }
    None
}

fn parse_viewport_dims(content: &str) -> Option<(u32, u32)> {
    let parse_value = |raw: &str| -> Option<u32> {
        let s = raw.trim().trim_end_matches("px").trim();
        let n: f64 = s.parse().ok()?;
        if !n.is_finite() || n < 1.0 || n > 10_000.0 {
            return None;
        }
        Some(n.round() as u32)
    };
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut rest = content;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq]
            .trim()
            .trim_matches(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .to_ascii_lowercase();
        let after = rest[eq + 1..].trim_start();
        let value_end = after
            .find(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .unwrap_or(after.len());
        let value = &after[..value_end];
        if key == "width" {
            width = parse_value(value);
        } else if key == "height" {
            height = parse_value(value);
        }
        rest = &after[value_end..];
        if rest.is_empty() {
            break;
        }
    }
    match (width, height) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    }
}

fn escape_attr_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

#[allow(dead_code)]
fn decode_basic_entities(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

// ---------------------------------------------------------------------------
// Inline static SVG preservation
// ---------------------------------------------------------------------------

struct SvgPrep {
    svgs: Vec<(String, String)>,
    resources: Vec<ResourceInfo>,
    lazy: Vec<LazyResource>,
    seen: HashSet<u32>,
}

struct PreprocessedSvgs {
    html: String,
    svgs: Vec<(String, String)>,
    resources: Vec<ResourceInfo>,
    lazy: Vec<LazyResource>,
    seen: HashSet<u32>,
}

fn find_svg_boundary(html: &str, lower: &str, from: usize, needle: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut idx = from;
    while idx < lower.len() {
        let rel = lower[idx..].find(needle)?;
        let pos = idx + rel;
        let after = pos + needle.len();
        let ok = if needle == "<svg" {
            bytes.get(after).map(|b| *b == b'>' || *b == b'/' || b.is_ascii_whitespace()).unwrap_or(false)
        } else {
            bytes.get(after).map(|b| *b == b'>' || b.is_ascii_whitespace()).unwrap_or(false)
        };
        if ok {
            return Some(pos);
        }
        idx = after;
    }
    None
}

fn find_svg_block(html: &str, lower: &str, start: usize) -> Option<(usize, usize, usize)> {
    // Returns (open_end, close_start, close_end).
    let open_end = find_tag_end(html, start)?;
    let open_tag = &lower[start..open_end];
    if open_tag.trim_end().ends_with("/>") {
        return Some((open_end, open_end, open_end));
    }
    let mut depth = 1usize;
    let mut scan = open_end;
    loop {
        let next_open = find_svg_boundary(html, lower, scan, "<svg");
        let next_close = find_svg_boundary(html, lower, scan, "</svg")?;
        if let Some(open) = next_open {
            if open < next_close {
                let open_end2 = find_tag_end(html, open)?;
                let tag = &lower[open..open_end2];
                if !tag.trim_end().ends_with("/>") {
                    depth += 1;
                }
                scan = open_end2;
                continue;
            }
        }
        let close_end = find_tag_end(html, next_close)?;
        depth -= 1;
        if depth == 0 {
            return Some((open_end, next_close, close_end));
        }
        scan = close_end;
    }
}

fn svg_attr_named(node: roxmltree::Node<'_, '_>, wanted: &str) -> Option<String> {
    for attr in node.attributes() {
        if attr.name().eq_ignore_ascii_case(wanted) {
            return Some(attr.value().to_string());
        }
    }
    None
}

/// Inline SVG blocks are parsed in isolation, so namespace declarations that
/// lived on an ancestor `<html>` element (commonly `xmlns:xlink`) are missing.
/// Add the standard XLink declaration when the block relies on it.
fn prepare_inline_svg_xml(block: &str) -> String {
    let lower = block.to_ascii_lowercase();
    if !lower.contains("xlink:") || lower.contains("xmlns:xlink") {
        return block.to_string();
    }
    let Some(open_end) = find_tag_end(block, 0) else { return block.to_string(); };
    let mut out = String::with_capacity(block.len() + 48);
    let tag = &block[..open_end];
    let insert_at = if tag.ends_with("/>") { open_end - 2 } else { open_end - 1 };
    out.push_str(&block[..insert_at]);
    out.push_str(" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
    out.push_str(&block[insert_at..]);
    out
}

/// Older fixed-layout covers wrap a single raster image in `<svg><image/></svg>`.
/// Keep those as ordinary `<img>` placeholders so cover pages render identically.
fn pure_svg_images(block: &str) -> Option<String> {
    let prepared = prepare_inline_svg_xml(block);
    let doc = roxmltree::Document::parse(&prepared).ok()?;
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return None;
    }
    let mut images = Vec::new();
    for node in root.descendants().skip(1) {
        if node.is_element() {
            if node.tag_name().name().eq_ignore_ascii_case("image") {
                images.push(node);
            } else {
                return None;
            }
        } else if node.is_comment() {
            continue;
        } else if node.is_text() && !node.text().unwrap_or("").trim().is_empty() {
            return None;
        }
    }
    if images.is_empty() {
        return None;
    }
    let mut replacement = String::new();
    for node in images {
        let href = svg_attr_named(node, "href").unwrap_or_default();
        let href = href.trim();
        let lower = href.to_ascii_lowercase();
        let unsafe_href = href.is_empty()
            || lower.starts_with("javascript:")
            || lower.starts_with("data:")
            || lower.starts_with("vbscript:")
            || lower.starts_with("file:");
        if unsafe_href {
            continue;
        }
        let mut tag = String::from("<img src=\"");
        tag.push_str(&escape_attr_value(href));
        tag.push('"');
        for name in ["width", "height"] {
            if let Some(v) = svg_attr_named(node, name).and_then(|raw| parse_dimension_hint(&raw)) {
                tag.push(' ');
                tag.push_str(name);
                tag.push_str("=\"");
                tag.push_str(&escape_attr_value(&v));
                tag.push('"');
            }
        }
        tag.push_str(" alt=\"\"/>");
        replacement.push_str(&tag);
    }
    Some(replacement)
}

struct SvgSanitizer<'a> {
    source: &'a mut dyn PublicationSource,
    base: &'a ResourceBase,
    limits: &'a Limits,
    token: &'a str,
    prep: &'a mut SvgPrep,
}

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

fn svg_element_canonical(lower: &str) -> Option<&'static str> {
    match lower {
        "svg" => Some("svg"),
        "g" => Some("g"),
        "defs" => Some("defs"),
        "symbol" => Some("symbol"),
        "use" => Some("use"),
        "switch" => Some("switch"),
        "title" => Some("title"),
        "desc" => Some("desc"),
        "path" => Some("path"),
        "rect" => Some("rect"),
        "circle" => Some("circle"),
        "ellipse" => Some("ellipse"),
        "line" => Some("line"),
        "polyline" => Some("polyline"),
        "polygon" => Some("polygon"),
        "text" => Some("text"),
        "tspan" => Some("tspan"),
        "textpath" => Some("textPath"),
        "lineargradient" => Some("linearGradient"),
        "radialgradient" => Some("radialGradient"),
        "stop" => Some("stop"),
        "pattern" => Some("pattern"),
        "clippath" => Some("clipPath"),
        "mask" => Some("mask"),
        "marker" => Some("marker"),
        "image" => Some("image"),
        _ => None,
    }
}

fn svg_attr_canonical(lower: &str) -> Option<String> {
    let canonical = match lower {
        "viewbox" => "viewBox",
        "preserveaspectratio" => "preserveAspectRatio",
        "gradientunits" => "gradientUnits",
        "gradienttransform" => "gradientTransform",
        "spreadmethod" => "spreadMethod",
        "patternunits" => "patternUnits",
        "patterncontentunits" => "patternContentUnits",
        "patterntransform" => "patternTransform",
        "clippathunits" => "clipPathUnits",
        "maskunits" => "maskUnits",
        "maskcontentunits" => "maskContentUnits",
        "markerwidth" => "markerWidth",
        "markerheight" => "markerHeight",
        "markerunits" => "markerUnits",
        "refx" => "refX",
        "refy" => "refY",
        "startoffset" => "startOffset",
        "textlength" => "textLength",
        "lengthadjust" => "lengthAdjust",
        "pathlength" => "pathLength",
        "baseline-shift" => "baseline-shift",
        _ => {
            const ALLOWED: &[&str] = &[
                "fill", "fill-opacity", "fill-rule", "stroke", "stroke-width", "stroke-linecap",
                "stroke-linejoin", "stroke-miterlimit", "stroke-dasharray", "stroke-dashoffset",
                "stroke-opacity", "opacity", "color", "display", "visibility", "overflow",
                "font-family", "font-size", "font-weight", "font-style", "font-variant",
                "font-stretch", "letter-spacing", "word-spacing", "text-anchor", "text-decoration",
                "direction", "unicode-bidi", "dominant-baseline", "alignment-baseline",
                "writing-mode", "paint-order", "vector-effect", "shape-rendering", "text-rendering",
                "image-rendering", "color-interpolation", "color-rendering", "clip-rule",
                "clip-path", "mask", "marker-start", "marker-mid", "marker-end", "marker",
                "stop-color", "stop-opacity", "transform", "transform-origin", "mix-blend-mode",
                "isolation", "x", "y", "width", "height", "rx", "ry", "cx", "cy", "r", "x1", "y1",
                "x2", "y2", "points", "d", "version", "offset", "fx", "fy", "fr", "orient",
                "method", "spacing", "dx", "dy", "rotate", "side", "xml:space",
            ];
            if ALLOWED.contains(&lower) {
                lower
            } else {
                return None;
            }
        }
    };
    Some(canonical.to_string())
}

fn svg_urls_are_fragment_refs(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut idx = 0usize;
    while let Some(rel) = lower[idx..].find("url(") {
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

fn svg_value_has_bad_tokens(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("javascript:")
        || lower.contains("@import")
        || lower.contains("expression(")
        || lower.contains("behavior:")
        || lower.contains("-moz-binding")
        || lower.contains("var(")
        || lower.contains("env(")
        || lower.contains("attr(")
        || (lower.contains("url(") && !svg_urls_are_fragment_refs(value))
}

fn svg_attr_value_safe(value: &str) -> bool {
    if value.is_empty() || value.len() > 8192 {
        return false;
    }
    if value.chars().any(|c| c.is_control() || matches!(c, ';' | '\\' | '{' | '}')) {
        return false;
    }
    if svg_value_has_bad_tokens(value) {
        return false;
    }
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | ' ' | ',' | '.' | '%' | '(' | ')' | '-' | '+' | '_' | '/' | '\'' | '"' | '*'))
}

fn svg_fragment_id_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

fn svg_simple_token_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.' | ' '))
}

/// Returns Ok(Some(clean)) when declarations survive, Ok(None) when the style
/// contained only unsupported declarations (drop the attribute, keep the
/// element), and Err(()) when the style contains an unsafe token (drop the
/// whole SVG).
fn sanitize_svg_style(style: &str) -> Result<Option<String>, ()> {
    let mut out = Vec::new();
    for decl in style.split(';') {
        let Some((prop, raw_value)) = decl.split_once(':') else { continue; };
        let prop = prop.trim().to_ascii_lowercase();
        let value_owned = strip_important(raw_value);
        let value = value_owned.trim();
        if value.is_empty() || value.len() > 512 {
            continue;
        }
        if svg_value_has_bad_tokens(value) || value.chars().any(|c| c.is_control() || matches!(c, ';' | '\\' | '{' | '}')) {
            return Err(());
        }
        let allowed = matches!(
            prop.as_str(),
            "fill" | "fill-opacity" | "fill-rule" | "stroke" | "stroke-width" | "stroke-linecap"
                | "stroke-linejoin" | "stroke-miterlimit" | "stroke-dasharray" | "stroke-dashoffset"
                | "stroke-opacity" | "opacity" | "color" | "stop-color" | "stop-opacity"
                | "font-family" | "font-size" | "font-weight" | "font-style" | "font-variant"
                | "font-stretch" | "letter-spacing" | "word-spacing" | "text-anchor"
                | "text-decoration" | "direction" | "unicode-bidi" | "dominant-baseline"
                | "alignment-baseline" | "baseline-shift" | "writing-mode" | "paint-order"
                | "vector-effect" | "shape-rendering" | "text-rendering" | "image-rendering"
                | "color-interpolation" | "color-rendering" | "clip-rule" | "clip-path" | "mask"
                | "marker-start" | "marker-mid" | "marker-end" | "marker" | "transform"
                | "transform-origin" | "mix-blend-mode" | "isolation" | "display" | "visibility"
                | "white-space" | "overflow"
        );
        if !allowed {
            continue;
        }
        if !value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | ' ' | ',' | '.' | '%' | '(' | ')' | '-' | '+' | '_' | '/' | '\'' | '"' | '*')) {
            continue;
        }
        out.push(format!("{prop}: {value}"));
        if out.len() >= 16 {
            break;
        }
    }
    Ok((!out.is_empty()).then(|| out.join("; ")))
}

fn escape_svg_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn register_svg_image(s: &mut SvgSanitizer<'_>, href: &str) -> Option<Vec<(String, String)>> {
    let href = href.trim();
    let lower = href.to_ascii_lowercase();
    if href.is_empty()
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("//")
    {
        return None;
    }
    let outcome = s.source.resolve_reference(s.base, href);
    let ResolveOutcome::Resource(res) = outcome else { return None; };
    if res.kind != ResourceKind::Image {
        return None;
    }
    let probe_limits = *s.limits;
    let is_svg = res.media_type.eq_ignore_ascii_case("image/svg+xml");
    let outcome = if is_svg {
        match s.source.read_resource_prefix(&res, probe_limits.image_bytes_max, true) {
            Ok(bytes) => probe_svg(&bytes),
            Err(_) => ProbeOutcome::Unknown,
        }
    } else {
        match s.source.read_resource_prefix(&res, probe_limits.image_probe_prefix_max, false) {
            Ok(prefix) => probe_raster(&prefix),
            Err(_) => ProbeOutcome::Unknown,
        }
    };
    let (w, h, vector) = match outcome {
        ProbeOutcome::Ok(info) => {
            if !info.vector && !valid_dims(info.width, info.height, &probe_limits) {
                return None;
            }
            (info.width, info.height, info.vector)
        }
        ProbeOutcome::Invalid => return None,
        ProbeOutcome::Unknown => (600, 400, false),
    };
    let id = res.id;
    let mut attrs = vec![
        ("data-uly-res".to_string(), id.0.to_string()),
        ("data-uly-src".to_string(), format!("reader://localhost/book/{}/r/{}", s.token, id.0)),
        ("data-uly-nw".to_string(), w.to_string()),
        ("data-uly-nh".to_string(), h.to_string()),
    ];
    if vector {
        attrs.push(("data-uly-svg".to_string(), "1".to_string()));
        attrs.push(("data-uly-media".to_string(), "vector".to_string()));
    }
    if s.prep.seen.insert(id.0) {
        s.prep.resources.push(ResourceInfo {
            id,
            kind: ResourceKind::Image,
            media_type: res.media_type.clone(),
            width: Some(w),
            height: Some(h),
        });
        s.prep.lazy.push(LazyResource { id, media_type: res.media_type, width: w, height: h });
    }
    Some(attrs)
}

fn write_svg_node(
    node: roxmltree::Node<'_, '_>,
    is_root: bool,
    s: &mut SvgSanitizer<'_>,
    out: &mut String,
    depth: usize,
) -> Option<()> {
    if depth > 32 {
        return None;
    }
    s.prep.seen.len();
    let lower = node.tag_name().name().to_ascii_lowercase();
    // Non-rendering metadata / CSS / filter-definition elements are dropped
    // with their contents; dropping a filter definition must not discard the
    // rest of an otherwise static illustration.
    if matches!(lower.as_str(), "metadata" | "style" | "filter") {
        return Some(());
    }
    if matches!(
        lower.as_str(),
        "script" | "foreignobject" | "iframe" | "embed" | "object" | "audio" | "video"
            | "canvas" | "handler" | "listener" | "animate" | "animatemotion"
            | "animatetransform" | "set" | "discard" | "a"
    ) {
        return None;
    }
    let canonical = svg_element_canonical(&lower)?;
    if let Some(ns) = node.tag_name().namespace() {
        if ns != SVG_NS {
            return None;
        }
    }
    let mut attrs: Vec<(String, String)> = Vec::new();
    if is_root {
        attrs.push(("xmlns".into(), SVG_NS.into()));
    }
    let mut image_href: Option<String> = None;
    for attr in node.attributes() {
        let attr_full = attr.name().to_ascii_lowercase();
        if attr_full == "xmlns" || attr.name().starts_with("xmlns:") || attr.namespace() == Some("http://www.w3.org/2000/xmlns/") {
            continue;
        }
        if attr.namespace().is_some()
            && attr.namespace() != Some(XLINK_NS)
            && attr.namespace() != Some(XML_NS)
        {
            continue;
        }
        if attr_full.starts_with("on") {
            return None;
        }
        let value = attr.value();
        if attr_full == "href" {
            if canonical == "image" {
                image_href = Some(value.to_string());
                continue;
            }
            if matches!(canonical, "use" | "linearGradient" | "radialGradient" | "pattern" | "textPath") {
                let v = value.trim();
                if !v.starts_with('#') || !svg_fragment_id_valid(&v[1..]) {
                    return None;
                }
                if let Some(pos) = attrs.iter().position(|(n, _)| n == "href") {
                    attrs[pos].1 = v.to_string();
                } else {
                    attrs.push(("href".into(), v.to_string()));
                }
                continue;
            }
            return None;
        }
        if attr_full == "style" {
            match sanitize_svg_style(value) {
                Ok(Some(cleaned)) => attrs.push(("style".into(), cleaned)),
                Ok(None) => {}
                Err(()) => return None,
            }
            continue;
        }
        if attr_full == "id" {
            if !svg_fragment_id_valid(value) {
                return None;
            }
            attrs.push(("id".into(), value.to_string()));
            continue;
        }
        if attr_full == "class" {
            if !svg_simple_token_value(value) {
                continue;
            }
            attrs.push(("class".into(), value.to_string()));
            continue;
        }
        if attr_full == "xml:lang" || attr_full == "lang" {
            if !svg_simple_token_value(value) {
                continue;
            }
            attrs.push(("lang".into(), value.trim().to_string()));
            continue;
        }
        if attr_full == "aria-label" || attr_full == "aria-hidden" || attr_full == "role" {
            if svg_simple_token_value(value) {
                attrs.push((attr_full, value.trim().to_string()));
            }
            continue;
        }
        let Some(name) = svg_attr_canonical(&attr_full) else { continue; };
        if !svg_attr_value_safe(value) {
            return None;
        }
        attrs.push((name, value.to_string()));
    }
    if canonical == "image" {
        let Some(href) = image_href else { return Some(()); };
        let Some(res_attrs) = register_svg_image(s, &href) else { return Some(()); };
        let has_w = attrs.iter().any(|(n, _)| n == "width");
        let has_h = attrs.iter().any(|(n, _)| n == "height");
        attrs.extend(res_attrs);
        if !has_w && !has_h {
            if let Some((_, w)) = attrs.iter().find(|(n, _)| n == "data-uly-nw") {
                let w = w.clone();
                attrs.push(("width".into(), w));
            }
            if let Some((_, h)) = attrs.iter().find(|(n, _)| n == "data-uly-nh") {
                let h = h.clone();
                attrs.push(("height".into(), h));
            }
        }
    }
    out.push('<');
    out.push_str(canonical);
    for (name, value) in &attrs {
        out.push(' ');
        out.push_str(name);
        out.push_str("=\"");
        out.push_str(&escape_attr_value(value));
        out.push('"');
    }
    let children: Vec<_> = node.children().collect();
    if children.is_empty() {
        out.push_str("/>");
        return Some(());
    }
    out.push('>');
    for child in children {
        if child.is_element() {
            write_svg_node(child, false, s, out, depth + 1)?;
        } else if child.is_text() {
            let text = child.text().unwrap_or("");
            if text.len() > 256 * 1024 {
                return None;
            }
            out.push_str(&escape_svg_text(text));
        }
        if out.len() > 512 * 1024 {
            return None;
        }
    }
    out.push_str("</");
    out.push_str(canonical);
    out.push('>');
    Some(())
}

fn sanitize_inline_svg(
    block: &str,
    source: &mut dyn PublicationSource,
    base: &ResourceBase,
    limits: &Limits,
    token: &str,
    prep: &mut SvgPrep,
) -> Option<String> {
    if block.len() > limits.image_bytes_max.min(512 * 1024) {
        return None;
    }
    let lower = block.to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<!entity") {
        return None;
    }
    let prepared = prepare_inline_svg_xml(block);
    let doc = roxmltree::Document::parse(&prepared).ok()?;
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return None;
    }
    let mut sanitizer = SvgSanitizer { source, base, limits, token, prep };
    let mut out = String::new();
    write_svg_node(root, true, &mut sanitizer, &mut out, 0)?;
    Some(out)
}

fn preprocess_inline_svgs(
    html: &str,
    source: &mut dyn PublicationSource,
    base: &ResourceBase,
    limits: &Limits,
    token: &str,
) -> PreprocessedSvgs {
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;
    let mut search = 0usize;
    let mut placeholder_prefix = "uly-inline-svg-".to_string();
    while lower.contains(&placeholder_prefix) {
        placeholder_prefix.push('x');
    }
    let mut prep = SvgPrep { svgs: Vec::new(), resources: Vec::new(), lazy: Vec::new(), seen: HashSet::new() };
    while let Some(start) = find_svg_boundary(html, &lower, search, "<svg") {
        let Some((open_end, close_start, close_end)) = find_svg_block(html, &lower, start) else { break; };
        let block = &html[start..close_end];
        out.push_str(&html[cursor..start]);
        let replacement = if let Some(imgs) = pure_svg_images(block) {
            imgs
        } else if let Some(svg) = sanitize_inline_svg(block, source, base, limits, token, &mut prep) {
            if svg.is_empty() {
                String::new()
            } else {
                let id = format!("{placeholder_prefix}{}", prep.svgs.len());
                prep.svgs.push((id.clone(), svg));
                format!("<span id=\"{id}\"></span>")
            }
        } else {
            String::new()
        };
        out.push_str(&replacement);
        cursor = close_end;
        search = close_end;
        let _ = open_end;
        let _ = close_start;
        let _ = bytes;
    }
    out.push_str(&html[cursor..]);
    PreprocessedSvgs {
        html: out,
        svgs: prep.svgs,
        resources: prep.resources,
        lazy: prep.lazy,
        seen: prep.seen,
    }
}

fn parse_tag_attrs(tag: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let trimmed = tag.trim();
    let had_open = trimmed.starts_with('<');
    let trimmed = trimmed.strip_prefix('<').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('>').unwrap_or(trimmed);
    let b = trimmed.as_bytes();
    let mut i = 0;
    if had_open {
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'/' && b[i] != b'>' {
            i += 1;
        }
    }
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() || b[i] == b'>' {
            break;
        }
        let name_start = i;
        // Always consume at least one byte so malformed input cannot spin.
        i += 1;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'>' && b[i] != b'/' {
            i += 1;
        }
        let name = trimmed[name_start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let v_start = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                value = trimmed[v_start..i].to_string();
                if i < b.len() {
                    i += 1;
                }
            } else {
                let v_start = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                value = trimmed[v_start..i].to_string();
            }
        }
        if !name.is_empty() {
            map.entry(name).or_insert(value);
        }
    }
    map
}

// ---------------------------------------------------------------------------
// CSS policy: bounded token/rule scan, fail-closed allowlist.
// Output is always wrapped in @layer publisher.
// ---------------------------------------------------------------------------

pub fn insert_attr_into_tag(tag: &str, name: &str, value: &str) -> String {
    // insert before final '>' or '/>'
    let mut end = tag.len();
    if tag.ends_with("/>") { end = tag.len() - 2; }
    else if tag.ends_with('>') { end = tag.len() - 1; }
    let mut v = String::new();
    for c in value.chars() {
        match c {
            '&' => v.push_str("&amp;"),
            '"' => v.push_str("&quot;"),
            '<' => v.push_str("&lt;"),
            '>' => v.push_str("&gt;"),
            _ => v.push(c),
        }
    }
    let mut out = String::with_capacity(tag.len() + name.len() + v.len() + 8);
    out.push_str(&tag[..end]);
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    out.push_str(&v);
    out.push('"');
    out.push_str(&tag[end..]);
    out
}

fn extract_attr_value_from_tag(tag: &str, name: &str) -> Option<String> {
    // ASCII-only tag scanning; return slices from original `tag` using byte indices on ASCII boundaries.
    let lower = tag.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let nbytes = needle.as_bytes();
    let mut i = 1usize; // skip '<'
    while i + nbytes.len() <= bytes.len() {
        if !lower.is_char_boundary(i) { i += 1; continue; }
        if lower[i..].starts_with(&needle) {
            let before = bytes[i - 1];
            let after_idx = i + nbytes.len();
            let after = bytes.get(after_idx).copied().unwrap_or(b'>');
            let before_ok = before.is_ascii_whitespace() || before == b'<';
            let after_ok = after.is_ascii_whitespace() || after == b'=' || after == b'>' || after == b'/';
            if before_ok && after_ok {
                let mut j = after_idx;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() { j += 1; }
                if j >= bytes.len() || bytes[j] != b'=' { return Some(String::new()); }
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() { j += 1; }
                if j >= bytes.len() { return None; }
                if bytes[j] == b'"' || bytes[j] == b'\'' {
                    let q = bytes[j];
                    j += 1;
                    let start = j;
                    while j < bytes.len() && bytes[j] != q { j += 1; }
                    let end = j.min(tag.len());
                    return tag.get(start..end).map(|s| s.to_string());
                } else {
                    let start = j;
                    while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' && bytes[j] != b'/' { j += 1; }
                    let end = j.min(tag.len());
                    return tag.get(start..end).map(|s| s.to_string());
                }
            }
        }
        i += 1;
    }
    None
}

fn extract_namespaced_epub_type(tag: &str) -> Option<String> {
    // Support epub:type and namespaced variants like ns1:type (common in EPUB3 XHTML).
    // Only accept attributes whose local name is exactly "type" and whose qualified
    // name contains a namespace prefix (prefix:type), to avoid HTML's plain type attr.
    if let Some(v) = extract_attr_value_from_tag(tag, "epub:type") {
        return Some(v);
    }
    let lower = tag.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 1usize; // skip '<'
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() { i += 1; }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' { break; }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let name_end = i;
        let name = &lower[name_start..name_end];
        // parse value
        while i < bytes.len() && bytes[i].is_ascii_whitespace() { i += 1; }
        let mut value: Option<String> = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() { i += 1; }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != q { i += 1; }
                value = tag.get(vstart..i.min(tag.len())).map(|s| s.to_string());
                if i < bytes.len() { i += 1; }
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' { i += 1; }
                value = tag.get(vstart..i.min(tag.len())).map(|s| s.to_string());
            }
        }
        if let Some(colon) = name.rfind(':') {
            let prefix = &name[..colon];
            let local = &name[colon + 1..];
            if local == "type" && !prefix.is_empty() && prefix != "xml" {
                if let Some(v) = value {
                    return Some(v);
                }
            }
        }
        if i == name_start { i += 1; }
    }
    None
}

fn is_mathml_token_tag(name: &str) -> bool {
    matches!(name, "mi" | "mn" | "mo" | "ms" | "mtext")
}

/// MathML token elements (`mi`, `mn`, `mo`, `ms`, `mtext`) may only contain
/// text (plus `mglyph`/`malignmark`). Some EPUBs wrap a token's content in
/// `<mrow>`/`<mi>`; HTML5 parsing treats those nested tags as breaking out of
/// the token element and silently drops the text. Flatten nested markup inside
/// token elements, keeping the text, before handing XHTML to the HTML5 parser.
fn flatten_mathml_token_children(html: &str) -> String {
    let bytes = html.as_bytes();
    if !html.contains("<mi")
        && !html.contains("<mn")
        && !html.contains("<mo")
        && !html.contains("<ms")
        && !html.contains("<mtext")
    {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    let mut math_depth = 0i32;
    let mut token_stack: Vec<String> = Vec::new();
    let mut suppressed_stack: Vec<String> = Vec::new();
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = html[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..].find("-->").map(|p| i + 4 + p + 3).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if html[i..].starts_with("<![CDATA[") {
            let end = html[i + 9..].find("]]>").map(|p| i + 9 + p + 3).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            let end = html[i..].find('>').map(|p| i + p + 1).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        let start = i;
        i += 1;
        let mut quote: Option<u8> = None;
        let mut close: Option<usize> = None;
        while i < bytes.len() {
            let c = bytes[i];
            if let Some(q) = quote {
                if c == q { quote = None; }
            } else if c == b'"' || c == b'\'' {
                quote = Some(c);
            } else if c == b'>' {
                close = Some(i);
                i += 1;
                break;
            }
            i += 1;
        }
        let Some(gt) = close else {
            out.push_str(&html[start..]);
            break;
        };
        let tag = &html[start..=gt];
        if tag.starts_with("</") {
            let name: String = tag[2..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == ':')
                .collect::<String>()
                .to_ascii_lowercase();
            if !token_stack.is_empty() {
                if token_stack.last().map(String::as_str) == Some(name.as_str()) {
                    suppressed_stack.clear();
                    out.push_str(tag);
                    token_stack.pop();
                } else if suppressed_stack.last().map(String::as_str) == Some(name.as_str()) {
                    suppressed_stack.pop();
                }
                // else: drop stray closing tag inside token element
                continue;
            }
            if name == "math" {
                math_depth = (math_depth - 1).max(0);
            }
            out.push_str(tag);
            continue;
        }
        let inner = &tag[1..tag.len() - 1];
        let trimmed = inner.trim_end();
        let self_closing = trimmed.ends_with('/');
        let before_slash = if self_closing { trimmed[..trimmed.len() - 1].trim_end() } else { trimmed };
        let name: String = before_slash
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == ':')
            .collect::<String>()
            .to_ascii_lowercase();
        if !token_stack.is_empty() {
            if !self_closing {
                suppressed_stack.push(name);
            }
            // Drop nested start tags inside MathML token elements; keep text.
            continue;
        }
        if math_depth > 0 && is_mathml_token_tag(&name) && !self_closing {
            token_stack.push(name.clone());
        }
        if name == "math" && !self_closing {
            math_depth += 1;
        }
        out.push_str(tag);
    }
    out
}

struct MfencedState {
    close_fence: String,
    separators: Vec<char>,
    child_count: usize,
    child_depth: usize,
}

fn escape_math_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn decode_math_attr_entities(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let decoded = after[1..].find(';').and_then(|rel| {
            let semi = rel + 1;
            let ent = &after[1..semi];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => {
                    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(dec) = ent.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            ch.map(|c| (c, semi))
        });
        if let Some((ch, semi)) = decoded {
            out.push(ch);
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

fn push_math_fence(out: &mut String, fence: &str) {
    if fence.is_empty() {
        return;
    }
    out.push_str("<mo fence=\"true\" stretchy=\"true\">");
    out.push_str(&escape_math_text(fence));
    out.push_str("</mo>");
}

fn push_math_separator(out: &mut String, sep: char) {
    if sep == ' ' {
        out.push_str("<mspace width=\"0.25em\"></mspace>");
        return;
    }
    out.push_str("<mo>");
    out.push_str(&escape_math_text(&sep.to_string()));
    out.push_str("</mo>");
}

fn mfenced_separator_for(ctx: &MfencedState) -> Option<char> {
    if ctx.separators.is_empty() || ctx.child_count == 0 {
        return None;
    }
    let idx = (ctx.child_count - 1).min(ctx.separators.len() - 1);
    Some(ctx.separators[idx])
}

/// Expand obsolete MathML `<mfenced>` into an equivalent `<mrow>` with
/// explicit fence `<mo>` tokens and separators. Browsers that implement
/// MathML Core ignore `mfenced` (or treat an explicit `open=""` as the
/// default `(`), which renders missing or extra brackets (common in TeX4ht
/// EPUBs such as FCLA). Expanding here also keeps text extraction and saved
/// EPUB3 output faithful to the source formula.
fn expand_mathml_mfenced(html: &str) -> String {
    if !html.to_ascii_lowercase().contains("<mfenced") {
        return html.to_string();
    }
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 64);
    let mut stack: Vec<MfencedState> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = html[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..].find("-->").map(|p| i + 4 + p + 3).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if html[i..].starts_with("<![CDATA[") {
            let end = html[i + 9..].find("]]>").map(|p| i + 9 + p + 3).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            let end = html[i..].find('>').map(|p| i + p + 1).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        let start = i;
        i += 1;
        let mut quote: Option<u8> = None;
        let mut close: Option<usize> = None;
        while i < bytes.len() {
            let c = bytes[i];
            if let Some(q) = quote {
                if c == q { quote = None; }
            } else if c == b'"' || c == b'\'' {
                quote = Some(c);
            } else if c == b'>' {
                close = Some(i);
                i += 1;
                break;
            }
            i += 1;
        }
        let Some(gt) = close else {
            out.push_str(&html[start..]);
            break;
        };
        let tag = &html[start..=gt];
        if tag.starts_with("</") {
            let name: String = tag[2..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == ':')
                .collect::<String>()
                .to_ascii_lowercase();
            if name == "mfenced" {
                if let Some(ctx) = stack.pop() {
                    push_math_fence(&mut out, &ctx.close_fence);
                    out.push_str("</mrow>");
                    if let Some(parent) = stack.last_mut() {
                        parent.child_depth = parent.child_depth.saturating_sub(1);
                    }
                }
                continue;
            }
            if let Some(ctx) = stack.last_mut() {
                ctx.child_depth = ctx.child_depth.saturating_sub(1);
            }
            out.push_str(tag);
            continue;
        }
        let inner = &tag[1..tag.len() - 1];
        let trimmed = inner.trim_end();
        let self_closing = trimmed.ends_with('/');
        let before_slash = if self_closing { trimmed[..trimmed.len() - 1].trim_end() } else { trimmed };
        let name: String = before_slash
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == ':')
            .collect::<String>()
            .to_ascii_lowercase();
        if name == "mfenced" {
            let attrs = parse_tag_attrs(&tag[1..tag.len() - 1]);
            let open = attrs
                .get("open")
                .map(|v| decode_math_attr_entities(v))
                .unwrap_or_else(|| "(".to_string());
            let close = attrs
                .get("close")
                .map(|v| decode_math_attr_entities(v))
                .unwrap_or_else(|| ")".to_string());
            let separators = attrs
                .get("separators")
                .map(|v| decode_math_attr_entities(v))
                .unwrap_or_else(|| ",".to_string());
            if let Some(parent) = stack.last_mut() {
                if parent.child_depth == 0 {
                    if let Some(sep) = mfenced_separator_for(parent) {
                        push_math_separator(&mut out, sep);
                    }
                    parent.child_count += 1;
                    if !self_closing {
                        parent.child_depth = 1;
                    }
                } else if !self_closing {
                    parent.child_depth += 1;
                }
            }
            out.push_str("<mrow>");
            push_math_fence(&mut out, &open);
            if self_closing {
                push_math_fence(&mut out, &close);
                out.push_str("</mrow>");
            } else {
                stack.push(MfencedState {
                    close_fence: close,
                    separators: separators.chars().collect(),
                    child_count: 0,
                    child_depth: 0,
                });
            }
            continue;
        }
        if let Some(ctx) = stack.last_mut() {
            if ctx.child_depth == 0 {
                if let Some(sep) = mfenced_separator_for(ctx) {
                    push_math_separator(&mut out, sep);
                }
                ctx.child_count += 1;
                if !self_closing {
                    ctx.child_depth = 1;
                }
            } else if !self_closing {
                ctx.child_depth += 1;
            }
        }
        out.push_str(tag);
    }
    while let Some(ctx) = stack.pop() {
        push_math_fence(&mut out, &ctx.close_fence);
        out.push_str("</mrow>");
    }
    out
}

fn is_mathml_tag(name: &str) -> bool {
    matches!(
        name,
        "math" | "mrow" | "mi" | "mn" | "mo" | "mtext" | "mspace" | "ms" | "mfrac"
            | "msqrt" | "mroot" | "mstyle" | "merror" | "mpadded" | "mphantom"
            | "menclose" | "msub" | "msup" | "msubsup" | "munder" | "mover"
            | "munderover" | "mmultiscripts" | "mprescripts" | "none" | "mtable"
            | "mtr" | "mtd" | "mlabeledtr" | "mfenced" | "semantics" | "mglyph"
            | "maction"
    )
}

/// Some EPUB producers emit MathML with a namespace prefix (`<m:mi>` with
/// `xmlns:m="http://www.w3.org/1998/Math/MathML"` or `<mml:mi>`). HTML5 only
/// understands unprefixed MathML elements, so normalize known MathML prefixed
/// tags using the namespace declarations present in the document.
/// Pick the statically displayed child of MathML `<maction>`. DAISY and W3C
/// books use `actiontype="statusline"`/`"toggle"` to attach hidden status or
/// alternate expressions; leaving every child in the flow exposes the status
/// text and concatenates the alternatives. Keep the first element child (the
/// default selection) and drop the wrapper plus the remaining children.
fn simplify_mathml_maction(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("<maction") && !lower.contains("</maction") {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;
    let mut search = 0usize;
    while let Some(tag) = next_math_markup(html, search) {
        if tag.special || tag.closing || tag.self_closing || !tag.name.eq_ignore_ascii_case("maction") {
            search = tag.end;
            continue;
        }
        // Copy everything before the opening tag.
        if tag.start > cursor {
            out.push_str(&html[cursor..tag.start]);
        }
        let inner_start = tag.end;
        let mut depth = 1usize;
        let mut scan = tag.end;
        let mut close: Option<MathMarkup<'_>> = None;
        while let Some(t) = next_math_markup(html, scan) {
            if !t.special && t.name.eq_ignore_ascii_case("maction") {
                if t.closing {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(t);
                        break;
                    }
                } else if !t.self_closing {
                    depth += 1;
                }
            }
            scan = t.end;
        }
        if let Some(close) = close {
            let inner = &html[inner_start..close.start];
            if let Some(child) = first_mathml_element_child(inner) {
                out.push_str(&simplify_mathml_maction(child));
            }
            cursor = close.end;
            search = close.end;
        } else {
            // Unclosed maction: drop just the opening tag, keep scanning inside.
            cursor = tag.end;
            search = tag.end;
        }
    }
    if cursor < html.len() {
        out.push_str(&html[cursor..]);
    }
    out
}

fn first_mathml_element_child(inner: &str) -> Option<&str> {
    let mut depth = 0usize;
    let mut child_start: Option<usize> = None;
    let mut pos = 0usize;
    while let Some(t) = next_math_markup(inner, pos) {
        pos = t.end;
        if t.special {
            continue;
        }
        if depth == 0 {
            if t.closing {
                continue;
            }
            if t.self_closing {
                return Some(&inner[t.start..t.end]);
            }
            child_start = Some(t.start);
            depth = 1;
        } else if t.closing {
            depth -= 1;
            if depth == 0 {
                return Some(&inner[child_start?..t.end]);
            }
        } else if !t.self_closing {
            depth += 1;
        }
    }
    child_start.map(|start| &inner[start..])
}

#[derive(Clone, Copy)]
struct MathMarkup<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    closing: bool,
    self_closing: bool,
    special: bool,
}

fn next_math_markup(html: &str, from: usize) -> Option<MathMarkup<'_>> {
    let bytes = html.as_bytes();
    let mut i = from;
    while i < bytes.len() && bytes[i] != b'<' {
        i += html[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
    }
    if i >= bytes.len() {
        return None;
    }
    let start = i;
    let rest = &html[i..];
    if rest.starts_with("<!--") {
        let end = rest[4..].find("-->").map(|p| start + 4 + p + 3).unwrap_or(html.len());
        return Some(MathMarkup { start, end, name: "", closing: false, self_closing: false, special: true });
    }
    if rest.starts_with("<![CDATA[") {
        let end = rest[9..].find("]]>").map(|p| start + 9 + p + 3).unwrap_or(html.len());
        return Some(MathMarkup { start, end, name: "", closing: false, self_closing: false, special: true });
    }
    if rest.starts_with("<!") || rest.starts_with("<?") {
        let end = rest.find('>').map(|p| start + p + 1).unwrap_or(html.len());
        return Some(MathMarkup { start, end, name: "", closing: false, self_closing: false, special: true });
    }
    // Find the tag end, respecting quoted attribute values.
    let mut j = start + 1;
    let mut quote: Option<u8> = None;
    while j < bytes.len() {
        let c = bytes[j];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if c == b'"' || c == b'\'' {
            quote = Some(c);
        } else if c == b'>' {
            j += 1;
            break;
        }
        j += 1;
    }
    if j == start + 1 {
        // No closing '>' found; treat the remainder as plain text.
        return None;
    }
    let tag_end = j;
    let mut inner_end = tag_end - 1; // exclude '>'
    if inner_end > start && bytes[inner_end - 1] == b'/' {
        inner_end -= 1;
    }
    let body_start = start + 1;
    let body = &html[body_start..inner_end];
    let closing = body.starts_with('/');
    let name_src = if closing { &body[1..] } else { body };
    let name_end = name_src
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':'))
        .unwrap_or(name_src.len());
    let name = &name_src[..name_end];
    let self_closing = !closing && inner_end > start && bytes[inner_end] == b'/' || body.trim_end().ends_with('/');
    Some(MathMarkup { start, end: tag_end, name, closing, self_closing, special: name.is_empty() })
}

fn normalize_math_prefixes(html: &str) -> String {
    let mut prefixes: Vec<String> = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("xmlns:") {
        let start = search + rel + 6;
        let Some(eq_rel) = lower[start..].find('=') else { break; };
        let prefix_end = start + eq_rel;
        let prefix = lower[start..prefix_end].trim().to_string();
        let mut quote_start = prefix_end + 1;
        let bytes = lower.as_bytes();
        while quote_start < bytes.len() && bytes[quote_start].is_ascii_whitespace() {
            quote_start += 1;
        }
        if quote_start >= bytes.len() { break; }
        let quote = bytes[quote_start];
        if quote != b'"' && quote != b'\'' {
            search = prefix_end + 1;
            continue;
        }
        let val_start = quote_start + 1;
        let Some(val_end_rel) = lower[val_start..].find(quote as char) else { break; };
        let value = &lower[val_start..val_start + val_end_rel];
        if !prefix.is_empty()
            && value.ends_with("/1998/math/mathml")
            && !prefixes.iter().any(|p| *p == prefix)
        {
            prefixes.push(prefix);
        }
        search = val_start + val_end_rel + 1;
    }
    if !prefixes.iter().any(|p| p == "m")
        && (html.contains("<m:") || html.contains("</m:"))
    {
        prefixes.push("m".to_string());
    }
    if prefixes.is_empty()
        || !prefixes.iter().any(|p| html.contains(&format!("<{p}:")) || html.contains(&format!("</{p}:")))
    {
        return html.to_string();
    }
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let mut handled = false;
            let closing = html[i..].starts_with("</");
            let name_abs = if closing { i + 2 } else { i + 1 };
            if name_abs < bytes.len() {
                let rest = &html[name_abs..];
                if let Some(colon) = rest.find(':') {
                    let prefix_candidate = &rest[..colon];
                    if !prefix_candidate.is_empty()
                        && prefix_candidate.len() <= 16
                        && prefix_candidate.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                    {
                        let prefix_lower = prefix_candidate.to_ascii_lowercase();
                        if prefixes.iter().any(|p| *p == prefix_lower) {
                            let name_start = name_abs + colon + 1;
                            let mut j = name_start;
                            while j < bytes.len()
                                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b'_')
                            {
                                j += 1;
                            }
                            let name = &html[name_start..j];
                            if is_mathml_tag(&name.to_ascii_lowercase()) {
                                out.push('<');
                                if closing {
                                    out.push('/');
                                }
                                out.push_str(name);
                                i = j;
                                handled = true;
                            }
                        }
                    }
                }
            }
            if handled {
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// HTML5 ignores the XML self-closing flag on non-void elements. In XHTML
/// books, `<title/>` or `<script src="..."/>` would therefore leave the HTML
/// parser inside a raw-text/RCDATA element and swallow the entire body. Expand
/// those tags into explicit open/close pairs before handing the markup to the
/// HTML5 sanitizer. Void elements are left untouched.
fn normalize_xhtml_self_closing(html: &str) -> String {
    fn is_void(name: &str) -> bool {
        matches!(
            name,
            "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input"
                | "link" | "meta" | "param" | "source" | "track" | "wbr"
                | "command" | "keygen" | "menuitem"
        )
    }

    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 32);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = html[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        // Preserve comments, CDATA, declarations and processing instructions verbatim.
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..].find("-->").map(|p| i + 4 + p + 3).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if html[i..].starts_with("<![CDATA[") {
            let end = html[i + 9..].find("]]>").map(|p| i + 9 + p + 3).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            let end = html[i..].find('>').map(|p| i + p + 1).unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }

        let start = i;
        i += 1;
        let mut quote: Option<u8> = None;
        let mut close: Option<usize> = None;
        while i < bytes.len() {
            let c = bytes[i];
            if let Some(q) = quote {
                if c == q { quote = None; }
            } else if c == b'"' || c == b'\'' {
                quote = Some(c);
            } else if c == b'>' {
                close = Some(i);
                i += 1;
                break;
            }
            i += 1;
        }
        let Some(gt) = close else {
            out.push_str(&html[start..]);
            break;
        };
        let tag = &html[start..=gt];
        if tag.starts_with("</") {
            out.push_str(tag);
            continue;
        }
        let inner = &tag[1..tag.len() - 1];
        let trimmed = inner.trim_end();
        if !trimmed.ends_with('/') {
            out.push_str(tag);
            continue;
        }
        let before_slash = trimmed[..trimmed.len() - 1].trim_end();
        let name_part = before_slash.trim_start();
        let name_end = name_part
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(name_part.len());
        let name = &name_part[..name_end];
        if name.is_empty() || is_void(&name.to_ascii_lowercase()) {
            out.push_str(tag);
            continue;
        }
        out.push('<');
        out.push_str(before_slash);
        out.push_str("></");
        out.push_str(name);
        out.push('>');
    }
    out
}

fn map_semantic_attrs(html: &str) -> String {
    // Best-effort mapping for EPUB semantics before ammonia strips unknown attrs.
    // Handles epub:type and namespaced variants like ns1:type (prefix:type).
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 32);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = html[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        i += 1;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let c = bytes[i];
            if let Some(q) = quote {
                if c == b'\\' { i += 2; continue; }
                if c == q { quote = None; }
                i += 1; continue;
            }
            if c == b'"' || c == b'\'' { quote = Some(c); i += 1; continue; }
            if c == b'>' { i += 1; break; }
            i += 1;
        }
        let tag = &html[start..i];
        let lower = tag.to_ascii_lowercase();
        if lower.starts_with("</") || lower.starts_with("<!") || lower.starts_with("<?") {
            out.push_str(tag);
            continue;
        }
        let epub_val = extract_namespaced_epub_type(tag);
        let role_val = extract_attr_value_from_tag(tag, "role");
        let mut patched = tag.to_string();
        if let Some(v) = epub_val {
            if let Some(cleaned) = sanitize_semantic_attr(&v) {
                if extract_attr_value_from_tag(&patched, "data-epub-type").is_none() {
                    patched = insert_attr_into_tag(&patched, "data-epub-type", &cleaned);
                }
            }
        }
        if let Some(v) = role_val {
            if let Some(cleaned) = sanitize_semantic_attr(&v) {
                if extract_attr_value_from_tag(&patched, "data-role").is_none() {
                    patched = insert_attr_into_tag(&patched, "data-role", &cleaned);
                }
            }
        }
        out.push_str(&patched);
    }
    out
}

pub fn sanitize_css(input: &str) -> String {
    let stripped = strip_css_comments(input);
    let inner = sanitize_css_block(&stripped, 0, None, false);
    let inner = inner.trim();
    if inner.is_empty() {
        String::new()
    } else {
        format!("@layer publisher {{\n{inner}\n}}")
    }
}

struct CssRewriteCtx<'a> {
    source: &'a mut dyn PublicationSource,
    base: &'a ResourceBase,
    token: &'a str,
    fonts: &'a mut Vec<ResourceId>,
    seen_fonts: &'a mut HashSet<u32>,
}

#[cfg(test)]
fn sanitize_css_with_resources(
    input: &str,
    source: &mut dyn PublicationSource,
    base: &ResourceBase,
    token: &str,
    fonts: &mut Vec<ResourceId>,
    seen_fonts: &mut HashSet<u32>,
) -> String {
    sanitize_css_with_resources_for_layout(input, source, base, token, fonts, seen_fonts, false)
}

fn sanitize_css_with_resources_for_layout(
    input: &str,
    source: &mut dyn PublicationSource,
    base: &ResourceBase,
    token: &str,
    fonts: &mut Vec<ResourceId>,
    seen_fonts: &mut HashSet<u32>,
    fixed: bool,
) -> String {
    let stripped = strip_css_comments(input);
    let mut ctx = CssRewriteCtx { source, base, token, fonts, seen_fonts };
    let inner = sanitize_css_block(&stripped, 0, Some(&mut ctx), fixed);
    let inner = inner.trim();
    if inner.is_empty() {
        String::new()
    } else {
        format!("@layer publisher {{\n{inner}\n}}")
    }
}

fn strip_css_comments(input: &str) -> String {
    let b = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut copied = 0usize;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = Some(c);
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            out.push_str(&input[copied..i]);
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            out.push(' ');
            copied = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&input[copied..]);
    out
}

fn scan_until_top_level(bytes: &[u8], mut i: usize, stops: &[u8]) -> (usize, Option<u8>) {
    let mut quote: Option<u8> = None;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = Some(c);
            i += 1;
            continue;
        }
        if c == b'(' {
            paren += 1;
        } else if c == b')' {
            paren = (paren - 1).max(0);
        } else if c == b'[' {
            bracket += 1;
        } else if c == b']' {
            bracket = (bracket - 1).max(0);
        } else if paren == 0 && bracket == 0 && stops.contains(&c) {
            return (i, Some(c));
        }
        i += 1;
    }
    (bytes.len(), None)
}

fn find_matching_brace(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = open;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = Some(c);
        } else if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn sanitize_css_block(css: &str, depth: usize, mut ctx: Option<&mut CssRewriteCtx<'_>>, fixed: bool) -> String {
    if depth > 4 {
        return String::new();
    }
    let bytes = css.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let (stop, found) = scan_until_top_level(bytes, i, b"{;}");
        match found {
            Some(b'{') => {
                let prelude = css[start..stop].trim();
                let Some(close) = find_matching_brace(bytes, stop) else {
                    break; // unbalanced: fail closed for the rest of the sheet
                };
                let body = &css[stop + 1..close];
                i = close + 1;
                if prelude.starts_with('@') {
                    let lower = prelude.to_ascii_lowercase();
                    let at_name: String = lower
                        .chars()
                        .skip(1)
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect();
                    if at_name == "media" || at_name == "supports" {
                        if prelude.contains('{') || prelude.contains('}') || prelude.to_ascii_lowercase().contains("url(") {
                            continue;
                        }
                        let inner = match ctx.as_deref_mut() {
                            Some(c) => sanitize_css_block(body, depth + 1, Some(c), fixed),
                            None => sanitize_css_block(body, depth + 1, None, fixed),
                        };
                        let inner = inner.trim();
                        if !inner.is_empty() {
                            out.push_str(&format!("{prelude} {{ {inner} }}\n"));
                        }
                    } else if at_name == "font-face" {
                        if let Some(c) = ctx.as_deref_mut() {
                            let decls = sanitize_font_face_declarations(body, c);
                            if !decls.is_empty() {
                                out.push_str(&format!("@font-face {{ {decls} }}\n"));
                            }
                        }
                        // No context (tests / legacy) means no safe URL rewriting: drop.
                    }
                    // Other at-rules (@import, @keyframes, @layer, @page, ...) are dropped.
                } else {
                    let qualified = prelude.contains('.') || prelude.contains('#') || prelude.contains('[');
                    let Some(selector) = sanitize_selector(prelude, fixed) else { continue };
                    let decls = sanitize_declarations(body, qualified, &selector, fixed);
                    if !decls.is_empty() {
                        out.push_str(&format!("{selector} {{ {decls} }}\n"));
                    }
                }
            }
            Some(b';') => {
                // Top-level at-rule statement such as @charset/@import: drop.
                i = stop + 1;
            }
            Some(b'}') => {
                // Stray closing brace: skip it.
                i = stop + 1;
            }
            _ => break,
        }
    }
    out
}

fn sanitize_selector(prelude: &str, fixed: bool) -> Option<String> {
    if prelude.is_empty() || prelude.len() > 4096 {
        return None;
    }
    let lower = prelude.to_ascii_lowercase();
    for bad in [":host", "::slotted", "::part", ":root", "@", "\\", "javascript:", "expression("] {
        if lower.contains(bad) {
            return None;
        }
    }
    let rewritten = rewrite_type_selectors(prelude);
    if fixed {
        Some(scope_selector_to_flow(&rewritten))
    } else {
        Some(rewritten)
    }
}

fn scope_selector_to_flow(selector: &str) -> String {
    let bytes = selector.as_bytes();
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = Some(c);
        } else if c == b'(' {
            paren += 1;
        } else if c == b')' {
            paren = (paren - 1).max(0);
        } else if c == b'[' {
            bracket += 1;
        } else if c == b']' {
            bracket = (bracket - 1).max(0);
        } else if c == b',' && paren == 0 && bracket == 0 {
            parts.push(selector[start..i].trim().to_string());
            start = i + 1;
        }
        i += 1;
    }
    parts.push(selector[start..].trim().to_string());
    let mut out = Vec::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if part.starts_with(".ul-flow") {
            out.push(part);
        } else {
            out.push(format!(".ul-flow {part}"));
        }
    }
    out.join(", ")
}

fn sanitize_font_face_declarations(body: &str, ctx: &mut CssRewriteCtx<'_>) -> String {
    let mut out: Vec<String> = Vec::new();
    let b = body.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        let start = i;
        let (semi, _) = scan_until_top_level(b, i, b";");
        let decl = body[start..semi].trim();
        i = (semi + 1).min(b.len());
        if decl.is_empty() { continue; }
        let (colon, _) = scan_until_top_level(decl.as_bytes(), 0, b":");
        if colon >= decl.len() { continue; }
        let prop = decl[..colon].trim().to_ascii_lowercase();
        let raw_value = decl[colon + 1..].trim();
        if !prop.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { continue; }
        let value = strip_important(raw_value).trim().to_string();
        if value.is_empty() || value.len() > 2048 { continue; }
        let lower_val = value.to_ascii_lowercase();
        if value.contains('\\') || value.contains('{') || value.contains('}') || value.contains(';')
            || lower_val.contains("expression") || lower_val.contains("javascript:") || lower_val.contains("behavior") || lower_val.contains('@')
        {
            continue;
        }
        match prop.as_str() {
            "font-family" | "font-style" | "font-weight" | "font-stretch" | "font-display" | "unicode-range" | "font-feature-settings" | "font-variation-settings" => {
                if lower_val.contains("url(") { continue; }
                out.push(format!("{prop}: {value}"));
            }
            "src" => {
                if let Some(rewritten) = rewrite_font_src_value(&value, ctx) {
                    out.push(format!("src: {rewritten}"));
                }
            }
            _ => {}
        }
    }
    // Require both family and a resolved src.
    let has_family = out.iter().any(|d| d.starts_with("font-family:"));
    let has_src = out.iter().any(|d| d.starts_with("src:"));
    if has_family && has_src { out.join("; ") } else { String::new() }
}

fn rewrite_font_src_value(value: &str, ctx: &mut CssRewriteCtx<'_>) -> Option<String> {
    // Split top-level commas.
    let bytes = value.as_bytes();
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut paren = 0i32;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' { i += 2; continue; }
            if c == q { quote = None; }
            i += 1; continue;
        }
        if c == b'"' || c == b'\'' { quote = Some(c); i += 1; continue; }
        if c == b'(' { paren += 1; i += 1; continue; }
        if c == b')' { paren = (paren - 1).max(0); i += 1; continue; }
        if c == b',' && paren == 0 {
            parts.push(value[start..i].trim().to_string());
            start = i + 1;
        }
        i += 1;
    }
    parts.push(value[start..].trim().to_string());

    let mut kept: Vec<String> = Vec::new();
    for part in parts {
        if part.is_empty() { continue; }
        let lower = part.to_ascii_lowercase();
        if lower.starts_with("local(") {
            // local() is safe (no network/resource fetch).
            if !lower.contains("url(") && !lower.contains("javascript:") && !lower.contains('\\') {
                kept.push(part);
            }
            continue;
        }
        let Some(url_start) = lower.find("url(") else { continue; };
        // Only allow a single url(...) per part.
        if lower[url_start + 4..].contains("url(") { continue; }
        let after = &part[url_start + 4..];
        let Some(close_rel) = after.find(')') else { continue; };
        let raw_inner = after[..close_rel].trim();
        let inner = trim_css_quotes(raw_inner);
        if inner.is_empty() || inner.contains('\\') || inner.contains('"') || inner.contains('\'') || inner.contains('(') || inner.contains(')') {
            continue;
        }
        let lower_inner = inner.to_ascii_lowercase();
        if lower_inner.starts_with("data:") || lower_inner.starts_with("javascript:") || lower_inner.starts_with("http:") || lower_inner.starts_with("https:") || lower_inner.starts_with("//") || lower_inner.starts_with("file:") {
            continue;
        }
        let outcome = ctx.source.resolve_reference(ctx.base, inner);
        let ResolveOutcome::Resource(res) = outcome else { continue; };
        if res.kind != ResourceKind::Font { continue; }
        if !font_mime_allowed(&res.media_type) { continue; }
        let id = res.id;
        if ctx.seen_fonts.insert(id.0) {
            ctx.fonts.push(id);
        }
        let rewritten = format!("url(\"reader://localhost/book/{}/r/{}\")", ctx.token, id.0);
        // Preserve format(...) / tech(...) hints after url().
        let suffix = after[close_rel + 1..].trim();
        let mut rebuilt = rewritten;
        if !suffix.is_empty() {
            let lower_suffix = suffix.to_ascii_lowercase();
            if lower_suffix.starts_with("format(") || lower_suffix.starts_with("tech(") || lower_suffix.starts_with("format(") {
                // keep suffix but sanitize characters
                if suffix.chars().all(|c| c.is_ascii_alphanumeric() || " ()'\",.-_".contains(c)) {
                    rebuilt.push(' ');
                    rebuilt.push_str(suffix);
                }
            }
        }
        kept.push(rebuilt);
    }
    if kept.is_empty() { None } else { Some(kept.join(", ")) }
}

fn trim_css_quotes(s: &str) -> &str {
    let s = s.trim();
    if s.len() >= 2 {
        let bytes = s.as_bytes();
        let first = bytes[0];
        let last = bytes[s.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &s[1..s.len() - 1];
        }
    }
    s
}

fn rewrite_type_selectors(selector: &str) -> String {
    let chars: Vec<char> = selector.chars().collect();
    let mut out = String::with_capacity(selector.len() + 16);
    let mut i = 0usize;
    let mut quote: Option<char> = None;
    let mut bracket = 0i32;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        if c == '[' {
            bracket += 1;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ']' {
            bracket = (bracket - 1).max(0);
            out.push(c);
            i += 1;
            continue;
        }
        if bracket == 0 && (c.is_ascii_alphabetic() || c == '_') {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '-' || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let prev = if start == 0 { '\0' } else { chars[start - 1] };
            if (word.eq_ignore_ascii_case("html") || word.eq_ignore_ascii_case("body"))
                && !matches!(prev, '.' | '#' | ':' | '-')
            {
                out.push_str(".ul-flow");
            } else {
                out.push_str(&word);
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn sanitize_declarations(body: &str, qualified: bool, selector: &str, fixed: bool) -> String {
    let mut out = Vec::new();
    let b = body.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        let start = i;
        let (semi, _) = scan_until_top_level(b, i, b";");
        let decl = body[start..semi].trim();
        i = (semi + 1).min(b.len());
        if decl.is_empty() {
            continue;
        }
        // Split at the first top-level ':'
        let (colon, _) = scan_until_top_level(decl.as_bytes(), 0, b":");
        if colon >= decl.len() {
            continue;
        }
        let prop = decl[..colon].trim().to_ascii_lowercase();
        let raw_value = decl[colon + 1..].trim();
        if !prop.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            continue;
        }
        let value = strip_important(raw_value);
        let value = value.trim();
        if value.is_empty() || value.len() > 1024 {
            continue;
        }
        let lower_val = value.to_ascii_lowercase();
        let is_fixed_svg_prop = fixed && SVG_PRESENTATION_PROPS.contains(&prop.as_str());
        if value.contains('\\')
            || value.contains('{')
            || value.contains('}')
            || value.contains(';')
            || (lower_val.contains("url(") && !is_fixed_svg_prop)
            || lower_val.contains("expression")
            || lower_val.contains("javascript:")
            || lower_val.contains("behavior")
            || lower_val.contains('@')
            || (fixed && (lower_val.contains("var(") || lower_val.contains("env(")))
        {
            continue;
        }
        if !property_allowed(&prop, qualified, selector, fixed) {
            continue;
        }
        if prop == "text-decoration" && !text_decoration_value_safe(value) {
            continue;
        }
        if is_fixed_svg_prop {
            if !fixed_svg_style_value_safe(value) {
                continue;
            }
            out.push(format!("{prop}: {value}"));
        } else if fixed && FIXED_LAYOUT_PROPS.contains(&prop.as_str()) {
            if !fixed_layout_value_safe(&prop, value) {
                continue;
            }
            out.push(format!("{prop}: {value}"));
        } else if !fixed {
            let Some(transformed) = sanitize_reflow_value(&prop, value) else {
                continue;
            };
            out.push(format!("{prop}: {transformed}"));
        } else {
            out.push(format!("{prop}: {value}"));
        }
    }
    out.join("; ")
}

fn strip_important(value: &str) -> String {
    let mut v = value.to_string();
    loop {
        let lower = v.to_ascii_lowercase();
        if let Some(pos) = lower.find("!important") {
            v.replace_range(pos..pos + "!important".len(), "");
        } else {
            break;
        }
    }
    v.trim().to_string()
}

fn text_decoration_value_safe(value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    for token in value.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        let keyword = matches!(
            lower.as_str(),
            "none" | "underline" | "overline" | "line-through" | "solid" | "double" | "dotted" | "dashed" | "wavy" | "auto" | "from-font" | "blink" | "currentcolor" | "transparent"
        );
        let numeric = lower.chars().next().map(|c| c.is_ascii_digit() || c == '.' || c == '-').unwrap_or(false)
            && lower.chars().all(|c| c.is_ascii_digit() || c == '.' || c.is_ascii_alphabetic() || c == '%' || c == '-');
        if !keyword && !numeric {
            return false;
        }
    }
    true
}

fn spacing_value_safe(prop: &str, value: &str) -> bool {
    // Allow bounded margins/paddings used for typography. Small negative
    // margins are legitimate book layout (decorative labels, hanging marks);
    // padding stays non-negative.
    if value.is_empty() || value.len() > 80 {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if lower.contains("calc(")
        || lower.contains("var(")
        || lower.contains("env(")
        || lower.contains("url(")
        || lower.contains("expression")
    {
        return false;
    }
    let Some(parts) = split_css_value_tokens(value) else {
        return false;
    };
    if parts.is_empty() || parts.len() > 4 {
        return false;
    }
    let is_padding = prop.starts_with("padding");
    for p in parts {
        let pl = p.trim().to_ascii_lowercase();
        if pl == "0" {
            continue;
        }
        if !is_padding && pl == "auto" {
            continue;
        }
        if !bounded_length_token(p, !is_padding, 8.0, 72.0, 20.0) {
            return false;
        }
    }
    true
}

fn is_typographic_text_selector(selector: &str) -> bool {
    // Allow bare common document elements (and the rewritten body/html
    // selector `.ul-flow`) for book typography. Wildcard/:root selectors stay
    // excluded so publisher CSS cannot escape the content wrapper.
    let lower = selector.to_ascii_lowercase();
    if lower.contains(":root") || lower.contains('*') {
        return false;
    }
    lower
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | '>' | '+' | '~'))
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .any(|part| {
            matches!(
                part,
                ".ul-flow"
                    | "p"
                    | "li"
                    | "ul"
                    | "ol"
                    | "dl"
                    | "dd"
                    | "dt"
                    | "blockquote"
                    | "pre"
                    | "code"
                    | "kbd"
                    | "samp"
                    | "figcaption"
                    | "figure"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "section"
                    | "article"
                    | "aside"
                    | "header"
                    | "footer"
                    | "main"
                    | "nav"
                    | "div"
                    | "span"
                    | "a"
                    | "em"
                    | "strong"
                    | "small"
                    | "sup"
                    | "sub"
                    | "table"
                    | "thead"
                    | "tbody"
                    | "tfoot"
                    | "tr"
                    | "th"
                    | "td"
                    | "caption"
            )
        })
}

fn property_allowed(prop: &str, qualified: bool, selector: &str, fixed: bool) -> bool {
    if fixed && (FIXED_LAYOUT_PROPS.contains(&prop) || SVG_PRESENTATION_PROPS.contains(&prop)) {
        return true;
    }
    let typography_selector = is_typographic_text_selector(selector);
    let qualified_only = matches!(
        prop,
        "font-family"
            | "font-size"
            | "line-height"
            | "letter-spacing"
            | "word-spacing"
            | "text-align"
            | "text-transform"
            | "text-indent"
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
    );
    if qualified_only && !fixed && !(qualified || typography_selector) {
        return false;
    }
    matches!(
        prop,
        "color"
            | "background"
            | "background-color"
            | "border"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-left-radius"
            | "border-bottom-right-radius"
            | "display"
            | "width"
            | "height"
            | "max-width"
            | "font-family"
            | "font-size"
            | "line-height"
            | "letter-spacing"
            | "word-spacing"
            | "text-align"
            | "text-indent"
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "font-weight"
            | "font-style"
            | "font-variant"
            | "font-variant-caps"
            | "font-variant-numeric"
            | "font-variant-ligatures"
            | "font-variant-east-asian"
            | "text-transform"
            | "text-decoration"
            | "text-decoration-line"
            | "text-decoration-style"
            | "text-decoration-thickness"
            | "text-decoration-color"
            | "text-decoration-skip-ink"
            | "text-underline-offset"
            | "text-underline-position"
            | "vertical-align"
            | "list-style-type"
            | "list-style-position"
            | "border-collapse"
            | "border-spacing"
            | "table-layout"
            | "empty-cells"
            | "caption-side"
            | "border-style"
            | "border-width"
            | "border-top-style"
            | "border-right-style"
            | "border-bottom-style"
            | "border-left-style"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "ruby-position"
            | "ruby-align"
            | "white-space-collapse"
            | "word-break"
            | "line-break"
            | "overflow-wrap"
            | "hyphens"
    )
}


#[cfg(test)]
mod tests {
    use super::*;

    struct MockSource;

    impl PublicationSource for MockSource {
        fn info(&self) -> &PublicationInfo { unreachable!() }
        fn section_count(&self) -> usize { 0 }
        fn reading_start(&self) -> SectionId { SectionId(0) }
        fn resolve_reference(&mut self, _base: &ResourceBase, href: &str) -> ResolveOutcome {
            if href == "fonts/book.woff2" {
                return ResolveOutcome::Resource(ResourceRef {
                    id: ResourceId(7),
                    kind: ResourceKind::Font,
                    media_type: "font/woff2".into(),
                    base: ResourceBase("OEBPS/fonts/book.woff2".into()),
                });
            }
            if href == "https://evil.example/font.woff2" {
                return ResolveOutcome::External;
            }
            if href == "../Images/cover.jpg" {
                return ResolveOutcome::Resource(ResourceRef {
                    id: ResourceId(5),
                    kind: ResourceKind::Image,
                    media_type: "image/jpeg".into(),
                    base: ResourceBase("OEBPS/Images/cover.jpg".into()),
                });
            }
            ResolveOutcome::Missing
        }
        fn resolve_link(&mut self, _base: &ResourceBase, _href: &str) -> LinkOutcome { LinkOutcome::Missing }
        fn load_section_raw(&mut self, _id: SectionId, _limits: &Limits) -> Result<RawSection, FormatError> { Err(FormatError::NotFound) }
        fn resource_media_type(&self, _id: ResourceId) -> Option<String> { None }
        fn resource_ref(&self, _id: ResourceId) -> Option<ResourceRef> { None }
        fn read_resource_prefix(&mut self, _res: &ResourceRef, _cap: usize, _complete: bool) -> Result<Vec<u8>, FormatError> { Err(FormatError::NotFound) }
        fn read_resource(&mut self, _res: &ResourceRef, _limits: &Limits) -> Result<Vec<u8>, FormatError> { Err(FormatError::NotFound) }
    }

    #[test]
    fn recognizes_legacy_math_image_alts() {
        for alt in [
            r"f(x)=\frac{(x-3)(x-1)^2}{x^3(x+2)}.",
            r"2^x=7",
            r"P'_2(a)=f'(a)",
            r"\mathbb{R}",
            r"y''-y'-20y=0.",
            "{%}",
            "{}",
        ] {
            assert!(is_math_image_alt(alt), "should be detected as math alt: {alt:?}");
        }
        for alt in [
            "",
            "cover",
            "Figure 1",
            "A photograph of a tree",
            "图像说明文字",
            "a-b",
            "{%} formula",
        ] {
            assert!(!is_math_image_alt(alt), "ordinary alt should not be math: {alt:?}");
        }
    }

    #[test]
    fn expands_xhtml_self_closing_non_void_tags_before_html5_parsing() {
        let html = "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title/><meta charset=\"utf-8\"/></head><body><div style=\"text-align: center;\"><img src=\"../Images/a.jpg\"/><br/><p>正文內容</p><span/></div></body></html>";
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/Text/ch1.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize");
        assert!(out.document.html.contains("正文內容"), "body must survive <title/>: {}", out.document.html);
    }

    #[test]
    fn maps_epub_type_to_data_attribute() {
        let html = "<html xmlns:epub=\"http://www.idpf.org/2007/ops\"><body><aside epub:type=\"footnote\" id=\"n1\"><p>note</p></aside></body></html>";
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/text/ch1.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize");
        assert!(out.document.html.contains("data-epub-type=\"footnote\""), "{}", out.document.html);
    }

    #[test]
    fn maps_namespaced_epub_type_and_role() {
        let html = "<html xmlns:epub=\"http://www.idpf.org/2007/ops\" xmlns:ns1=\"http://www.idpf.org/2007/ops\"><body><a ns1:type=\"noteref\" href=\"#n1\" role=\"doc-noteref\">1</a><aside epub:type=\"footnote endnote\" role=\"doc-footnote\"><p>n</p></aside></body></html>";
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/text/ch1.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize");
        assert!(out.document.html.contains("data-epub-type=\"noteref\""), "{}", out.document.html);
        assert!(out.document.html.contains("data-role=\"doc-noteref\""), "{}", out.document.html);
        assert!(out.document.html.contains("data-epub-type=\"footnote endnote\""), "{}", out.document.html);
        assert!(out.document.html.contains("data-role=\"doc-footnote\""), "{}", out.document.html);
    }

    #[test]
    fn preserves_html_dir_and_sanitizes_lang() {
        let html = "<html lang=\"zh-Hans\" dir=\"rtl\"><body><p>你好</p></body></html>";
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/text/ch1.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize");
        assert_eq!(out.document.dir, "rtl");
        assert_eq!(out.document.lang.as_deref(), Some("zh-Hans"));
    }


    #[test]
    fn fixed_layout_svg_cover_becomes_image_page() {
        let html = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><meta content="width=1747, height=2479" name="viewport"/></head><body><div style="padding:0"><svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 1747 2479"><image width="1747" height="2479" xlink:href="../Images/cover.jpg"/></svg></div></body></html>"#;
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/Text/cover.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize fixed cover");
        let doc = out.document;
        assert_eq!(doc.fixed_page, Some(crate::core::FixedPage { width: 1747, height: 2479 }));
        assert!(doc.html.contains("data-uly-res=\"5\""), "{}", doc.html);
        assert!(!doc.html.contains("<svg"), "{}", doc.html);
        assert!(!doc.html.to_lowercase().contains("pre-paginated"));
        let normal = r#"<html><head><meta name="viewport" content="width=1200,height=1600"/></head><body><p>Fixed text</p></body></html>"#;
        let out2 = normalize_section(
            RawSection { section: SectionId(1), base: ResourceBase("OEBPS/Text/p2.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: normal.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize fixed text");
        assert_eq!(out2.document.fixed_page, Some(crate::core::FixedPage { width: 1200, height: 1600 }));
        let reflow = r#"<html><body><p>Reflow</p></body></html>"#;
        let out3 = normalize_section(
            RawSection { section: SectionId(2), base: ResourceBase("OEBPS/Text/p3.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: reflow.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize reflow");
        assert_eq!(out3.document.fixed_page, None);
    }

    #[test]
    fn inline_svg_static_artwork_is_preserved_and_unsafe_svg_is_dropped() {
        let html = r##"<html><body><p>示意</p><svg viewBox="0 0 200 120" role="img" aria-label="示意图"><defs><linearGradient id="g"><stop offset="0%" stop-color="#fff"/><stop offset="100%" stop-color="#000"/></linearGradient><clipPath id="c"><rect width="100" height="100"/></clipPath></defs><rect x="10" y="10" width="80" height="40" fill="url(#g)" clip-path="url(#c)" style="stroke: #333; stroke-width: 2"/><path d="M0 0 L100 100" stroke="#000"/><text x="20" y="90" font-size="18">示意图</text><use href="#c"/></svg></body></html>"##;
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/text/ch1.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize svg");
        let doc_html = &out.document.html;
        assert!(doc_html.contains("<svg"), "{doc_html}");
        assert!(doc_html.contains("viewBox=\"0 0 200 120\""), "{doc_html}");
        assert!(doc_html.contains("<linearGradient"), "{doc_html}");
        assert!(doc_html.contains("<text"), "{doc_html}");
        assert!(doc_html.contains("示意图"), "{doc_html}");
        assert!(doc_html.contains("fill=\"url(#g)\""), "{doc_html}");
        assert!(!doc_html.contains("uly-inline-svg-"), "{doc_html}");

        let active = r#"<html><body><svg viewBox="0 0 10 10"><script>alert(1)</script><rect width="10" height="10" onclick="alert(2)"/><foreignObject><div>x</div></foreignObject></svg><p>ok</p></body></html>"#;
        let out_active = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/text/ch1.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: active.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize active svg");
        assert!(!out_active.document.html.contains("<svg"), "{}", out_active.document.html);
        assert!(!out_active.document.html.contains("alert"), "{}", out_active.document.html);
        assert!(out_active.document.html.contains("ok"), "{}", out_active.document.html);
    }

    #[test]
    fn inline_svg_embedded_image_uses_resource_hydration() {
        let html = r##"<html><body><svg viewBox="0 0 300 200"><rect width="300" height="200" fill="#eee"/><image x="10" y="10" width="120" height="80" xlink:href="../Images/cover.jpg"/></svg></body></html>"##;
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/text/ch1.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize svg image");
        let html = &out.document.html;
        assert!(html.contains("<svg"), "{html}");
        assert!(html.contains("<image"), "{html}");
        assert!(html.contains("data-uly-res=\"5\""), "{html}");
        assert!(html.contains("data-uly-src=\"reader://localhost/book/tok/r/5\""), "{html}");
        assert!(!html.contains("cover.jpg"), "{html}");
        assert!(out.document.resources.iter().any(|r| r.id.0 == 5), "embedded image registered");
        assert!(out.lazy.iter().any(|r| r.id.0 == 5), "embedded image lazily hydrated");
    }

    #[test]
    fn fixed_layout_allows_scoped_absolute_layout_and_colors() {
        let html = r#"<html><head><meta name="viewport" content="width=1200, height=1600"/><style>
          body { margin: 0; padding: 0; width: 1200px; height: 1600px; position: relative; background: #fff; }
          .panel { position: absolute; left: 100px; top: 20%; width: 400px; height: 200px; color: #123456; background-color: #f5f0e6; border: 2px solid #333; font-size: 24px; z-index: 3; }
          .bad { position: fixed; width: 99999px; background: url("https://evil.example/p.png"); }
          .escape { transform: scale(2); left: calc(50% - 20px); }
          @media print { .panel { display: none; } }
        </style></head><body><div class="panel" style="position:absolute;left:30px;top:40px;width:300px;color:red;background:#00ff00">Panel</div><div class="bad">bad</div></body></html>"#;
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/text/fxl.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize fixed");
        let doc = out.document;
        assert_eq!(doc.fixed_page, Some(crate::core::FixedPage { width: 1200, height: 1600 }));
        assert!(doc.css.contains("@layer publisher"), "{}", doc.css);
        assert!(doc.css.contains(".ul-flow .panel {"), "{}", doc.css);
        assert!(doc.css.contains("position: absolute"), "{}", doc.css);
        assert!(doc.css.contains("left: 100px"), "{}", doc.css);
        assert!(doc.css.contains("background-color: #f5f0e6"), "{}", doc.css);
        assert!(doc.css.contains("color: #123456"), "{}", doc.css);
        assert!(doc.css.contains(".ul-flow .escape"), "{}", doc.css);
        assert!(doc.css.contains("calc(50% - 20px)"), "{}", doc.css);
        assert!(!doc.css.contains("position: fixed"), "{}", doc.css);
        assert!(!doc.css.contains("99999px"), "{}", doc.css);
        assert!(!doc.css.contains("evil.example"), "{}", doc.css);
        assert!(!doc.css.contains("url("), "{}", doc.css);
        assert!(doc.html.contains("position: absolute"), "{}", doc.html);
        assert!(doc.html.contains("left: 30px"), "{}", doc.html);
        assert!(doc.html.contains("background: #00ff00") || doc.html.contains("background:#00ff00"), "{}", doc.html);

        // Reflow sections keep the strict policy.
        let reflow = r#"<html><head><style>.panel { position: absolute; left: 100px; color: #123456; background: #fff; }</style></head><body><div class="panel" style="position:absolute;left:30px;color:red">x</div></body></html>"#;
        let out2 = normalize_section(
            RawSection { section: SectionId(1), base: ResourceBase("OEBPS/text/reflow.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: reflow.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize reflow");
        assert!(!out2.document.css.contains("position"), "{}", out2.document.css);
        assert!(out2.document.css.contains("color: var(--uly-pub-color, #123456)"), "{}", out2.document.css);
        assert!(out2.document.css.contains("background: var(--uly-pub-bg, #fff)"), "{}", out2.document.css);
        assert!(!out2.document.html.contains("position:absolute") && !out2.document.html.contains("position: absolute"), "{}", out2.document.html);
        assert!(out2.document.html.contains("color: var(--uly-pub-color, red)"), "{}", out2.document.html);
    }

    #[test]
    fn fixed_layout_preserves_image_positioning_and_publisher_object_fit() {
        let html = r#"<html><head><meta name="viewport" content="width=1000, height=1500"/></head><body><div style="position:absolute;left:10px;top:20px;width:50%;height:60%;background-color:#fff"><img src="../Images/cover.jpg" width="120" height="240" style="position:absolute;left:5px;top:6px;width:200px;height:100px;object-fit:cover;object-position:center top"/></div></body></html>"#;
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/Text/fxl.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize fixed image");
        let html = &out.document.html;
        assert_eq!(out.document.fixed_page, Some(crate::core::FixedPage { width: 1000, height: 1500 }));
        assert!(html.contains("data-uly-res=\"5\""), "{html}");
        assert!(html.contains("position: absolute"), "{html}");
        assert!(html.contains("left: 5px"), "{html}");
        assert!(html.contains("width: 200px"), "{html}");
        assert!(html.contains("object-fit: cover"), "{html}");
        assert!(html.contains("object-position: center top"), "{html}");
    }

    #[test]
    fn inline_style_keeps_safe_typography_and_spacing() {
        let html = r#"<html><body><p style="text-indent:2em; margin: 0 0 1em 0; text-align:center; color:red; position:absolute;">Hi</p></body></html>"#;
        let mut src = MockSource;
        let out = normalize_section(
            RawSection { section: SectionId(0), base: ResourceBase("OEBPS/text/ch1.xhtml".into()), media_type: "application/xhtml+xml".into(), bytes: html.as_bytes().to_vec(), language: None },
            &mut src,
            &Limits::default(),
            "tok",
        ).expect("normalize");
        assert!(out.document.html.contains("text-indent: 2em") || out.document.html.contains("text-indent:2em"), "{}", out.document.html);
        assert!(out.document.html.contains("margin: 0 0 1em 0") || out.document.html.contains("margin:0 0 1em 0"), "{}", out.document.html);
        assert!(out.document.html.contains("text-align: center") || out.document.html.contains("text-align:center"), "{}", out.document.html);
        assert!(out.document.html.contains("color: var(--uly-pub-color, red)"), "{}", out.document.html);
        assert!(!out.document.html.contains("position:absolute"), "{}", out.document.html);
    }

    #[test]
    fn keeps_safe_spacing_and_drops_unsafe_spacing() {
        let css = r#"
            p.body { margin: 0 0 1em 0; padding-left: 1.5em; text-indent: 2em; }
            p.bad { margin: -2em 0 0 0; padding-top: 999px; }
            p { margin: 2em; }
        "#;
        let mut src = MockSource;
        let mut fonts = Vec::new();
        let mut seen = HashSet::new();
        let cleaned = sanitize_css_with_resources(css, &mut src, &ResourceBase("OEBPS/text/ch1.xhtml".into()), "tok", &mut fonts, &mut seen);
        assert!(cleaned.contains("p.body") && cleaned.contains("margin: 0 0 1em 0"), "{cleaned}");
        assert!(cleaned.contains("padding-left: 1.5em"), "{cleaned}");
        assert!(cleaned.contains("p.bad") && cleaned.contains("margin: -2em 0 0 0"), "negative margin kept: {cleaned}");
        assert!(!cleaned.contains("999px"), "oversized spacing dropped: {cleaned}");
        assert!(cleaned.contains("p { margin: 2em }") || cleaned.contains("p { margin: 2em;"), "bare typographic spacing kept: {cleaned}");
    }

    #[test]
    fn rewrites_embedded_font_face_and_keeps_text_indent_for_qualified_selector() {
        let css = r#"
            @font-face { font-family: "BookSerif"; src: url("fonts/book.woff2") format("woff2"), url("https://evil.example/font.woff2"); font-weight: 400; }
            @font-face { font-family: "Bad"; src: url("https://evil.example/font.woff2"); }
            p { text-indent: 2em; color: red; }
            p.body { text-indent: 2em; line-height: 1.8; color: red; }
        "#;
        let mut src = MockSource;
        let mut fonts = Vec::new();
        let mut seen = HashSet::new();
        let cleaned = sanitize_css_with_resources(css, &mut src, &ResourceBase("OEBPS/text/ch1.xhtml".into()), "tok", &mut fonts, &mut seen);
        assert!(cleaned.contains("@font-face"), "{cleaned}");
        assert!(cleaned.contains("font-family: \"BookSerif\"") || cleaned.contains("font-family: \"BookSerif\""), "{cleaned}");
        assert!(cleaned.contains("reader://localhost/book/tok/r/7"), "{cleaned}");
        assert!(!cleaned.contains("evil.example"), "{cleaned}");
        assert!(!cleaned.contains("font-family: \"Bad\""), "bad font-face should be dropped: {cleaned}");
        assert!(cleaned.contains("p.body") && cleaned.contains("text-indent: 2em"), "qualified text-indent kept: {cleaned}");
        assert!(cleaned.contains("p { text-indent: 2em }") || cleaned.contains("p { text-indent: 2em;"), "paragraph text-indent kept for typography fidelity: {cleaned}");
        assert!(cleaned.contains("color: var(--uly-pub-color, red)"), "color preserved via policy variable: {cleaned}");
        assert_eq!(fonts, vec![ResourceId(7)]);
    }

    #[test]
    fn publisher_dimension_hints_are_normalized_and_bounded() {
        assert_eq!(parse_dimension_hint("600"), Some("600".into()));
        assert_eq!(parse_dimension_hint("300px"), Some("300".into()));
        assert_eq!(parse_dimension_hint("50%"), Some("50%".into()));
        assert_eq!(parse_dimension_hint("0"), None);
        assert_eq!(parse_dimension_hint("-10"), None);
        assert_eq!(parse_dimension_hint("120%"), None);
        assert_eq!(parse_dimension_hint("javascript:alert(1)"), None);
        assert_eq!(
            sanitize_img_style_hints("width: 300px; color: red; height: 200px"),
            Some("width: 300; height: 200".into())
        );
        assert_eq!(sanitize_img_style_hints("background:url(https://x)"), None);
        assert_eq!(parse_style_dimension("width: 50%; height: 10em", "width"), Some("50%".into()));
        assert_eq!(parse_style_dimension("width: 50%; height: 10em", "height"), None);
    }

    #[test]
    fn preserves_mathml_and_normalizes_prefixed_math_tags() {
        let raw = r#"<p>before <span class="ph d4p_eqn_inline"><math alttext="Alternative text not available" xmlns="http://www.w3.org/1998/Math/MathML"><mtable columnalign="left" columnspan="2" equalrows="true"><mtr><mtd columnalign="right"><mi>S</mi></mtd><mtd><mo>=</mo><mfrac><mn>3</mn><mn>2</mn></mfrac></mtd></mtr></mtable><mover><mi>u</mi><m:mi xmlns:m="http://www.w3.org/1998/Math/MathML"/></mover><mrow style="background-color:#ffffcc; border: 1px solid #e0e0e0; position:fixed"><mphantom><mtext>__</mtext></mphantom></mrow></math></span> after</p>"#;
        let html = sanitize_html(&normalize_math_prefixes(raw)).expect("sanitize");
        assert!(html.contains("<math"), "math tag kept: {html}");
        assert!(html.contains("<mtable"), "mtable kept: {html}");
        assert!(html.contains("columnalign=\"left\""), "columnalign kept: {html}");
        assert!(html.contains("columnspan=\"2\""), "columnspan kept: {html}");
        assert!(html.contains("equalrows=\"true\""), "equalrows kept: {html}");
        assert!(html.contains("<mfrac>"), "mfrac kept: {html}");
        assert!(html.contains("<mi>u</mi>"), "mi kept: {html}");
        assert!(!html.contains("m:mi"), "prefixed math tags normalized: {html}");
        assert!(html.contains("background-color: #ffffcc"), "math background kept: {html}");
        assert!(html.contains("border: 1px solid #e0e0e0"), "math border kept: {html}");
        assert!(!html.contains("position"), "unsafe math style dropped: {html}");
        assert!(html.contains("before") && html.contains("after"));
    }

    #[test]
    fn flattens_nested_markup_inside_mathml_tokens_and_general_prefixes() {
        let raw = r#"<math xmlns:mml="http://www.w3.org/1998/Math/MathML"><mfenced><mml:mi><mrow><mml:mi> x </mml:mi></mrow></mml:mi></mfenced><mfrac><mo>d</mo><mi> <mrow><mi>t</mi></mrow> </mi></mfrac></math>"#;
        let normalized = flatten_mathml_token_children(&normalize_math_prefixes(raw));
        let html = sanitize_html(&normalized).expect("sanitize");
        assert!(!html.contains("mml:"), "prefixed tags normalized: {html}");
        assert!(html.contains("<mfrac>"), "structure kept: {html}");
        assert!(html.contains("x"), "nested token text kept: {html}");
        assert!(html.contains("t"), "nested token text kept: {html}");
        assert!(html.contains("d"), "outer token text kept: {html}");
        assert!(!html.contains("1007"), "prefix did not leak: {html}");
    }

    #[test]
    fn expands_mfenced_into_explicit_fences_and_separators() {
        let raw = r#"<math xmlns="http://www.w3.org/1998/Math/MathML"><mfenced separators="" open="{" close="}"><mfenced separators="" open="" close="|"><mi>a</mi><mo>+</mo><mi>b</mi></mfenced><mo>,</mo><mi>c</mi></mfenced><mfenced open="" close="|"><mi>x</mi></mfenced><mfenced><mi>p</mi><mi>q</mi></mfenced></math>"#;
        let expanded = expand_mathml_mfenced(raw);
        assert!(!expanded.contains("<mfenced"), "mfenced expanded: {expanded}");
        assert!(expanded.contains("<mo fence=\"true\" stretchy=\"true\">{</mo>"), "{expanded}");
        assert!(expanded.contains("<mo fence=\"true\" stretchy=\"true\">}</mo>"), "{expanded}");
        assert!(expanded.contains("<mo fence=\"true\" stretchy=\"true\">|</mo>"), "{expanded}");
        assert!(expanded.contains("<mo>,</mo>"), "default mfenced separator kept: {expanded}");
        // Explicit `open=""` must not fall back to the default `(`.
        assert_eq!(expanded.matches("<mo fence=\"true\" stretchy=\"true\">(</mo>").count(), 1, "{expanded}");
        assert_eq!(expanded.matches("<mo fence=\"true\" stretchy=\"true\">)</mo>").count(), 1, "{expanded}");
        let html = sanitize_html(&expanded).expect("sanitize");
        assert!(!html.contains("<mfenced"), "{html}");
        assert!(html.contains("{</mo>") && html.contains("}</mo>") && html.contains("|</mo>"));
    }

    #[test]
    fn parse_tag_attrs_accepts_full_and_inner_slices_without_spinning() {
        let full = parse_tag_attrs(r#"<mfenced separators="" open="{" close="}">"#);
        assert_eq!(full.get("separators").map(String::as_str), Some(""));
        assert_eq!(full.get("open").map(String::as_str), Some("{"));
        assert_eq!(full.get("close").map(String::as_str), Some("}"));
        assert!(parse_tag_attrs("<mfenced>").is_empty());
        assert!(parse_tag_attrs("<mfenced/>").is_empty());
        assert_eq!(parse_tag_attrs(r#" open="(" close=")"/"#).get("close").map(String::as_str), Some(")"));
    }

    #[test]
    fn sanitizer_extracts_only_safe_image_size_hints() {
        let html = sanitize_html(
            r#"<p style="color:red">x</p><img src="a.png" width="600" style="width: 50%; height: 200px; background: url(https://x)" onerror="boom">"#,
        )
        .expect("sanitize");
        assert!(html.contains(r#"style="width: 50%; height: 200""#), "safe hints kept: {html}");
        assert!(html.contains(r#"width="600""#), "presentational width kept: {html}");
        assert!(!html.contains("color:red"), "paragraph inline style stripped: {html}");
        assert!(!html.contains("onerror"), "event handler stripped: {html}");
        assert!(!html.contains("url("), "unsafe style stripped: {html}");
    }


}
