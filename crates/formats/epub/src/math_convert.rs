//! Conservative conversion of legacy raster math formulas (GIF/PNG with LaTeX
//! `alt` text) into native MathML for EPUB3 output.
//!
//! Many EPUB2 math books produced by TeX4ht/Calibre embed equations as small
//! bitmaps and put the original TeX in `alt`. Bitmaps cannot scale with body
//! typography on HiDPI screens, so when the user asks for cleanup we replace
//! every formula whose `alt` parses cleanly with MathML and leave the rest as
//! the original `<img>` (the image is then simply copied to the output archive).
//!
//! Safety contract: this module never produces invalid XML or partial equations.
//! Every generated fragment is post-processed for known `latex2mathml` output
//! quirks, checked against a MathML tag allowlist, and validated as XML before
//! it is allowed into the serialized XHTML.

use latex2mathml::{latex_to_mathml, DisplayStyle};

/// Raster image extensions commonly used for legacy math glyphs.
pub fn is_legacy_math_raster_src(src: &str) -> bool {
    let path = src.split(['#', '?']).next().unwrap_or(src).trim();
    if path.is_empty() || path.len() > 2048 {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    [".gif", ".png", ".jpg", ".jpeg", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// Decode the handful of HTML entities and safe percent escapes that appear in
/// TeX4ht/Calibre `alt` attributes (e.g. `&amp;`, `x%3c1`). Only escapes for
/// structural math characters are percent-decoded so a literal `%` (modulo)
/// is never mistaken for an escape.
pub fn decode_latex_alt(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi) = raw[i + 1..].find(';') {
                let entity = &raw[i + 1..i + 1 + semi];
                let decoded = match entity {
                    "amp" => Some("&"),
                    "lt" => Some("<"),
                    "gt" => Some(">"),
                    "quot" => Some("\""),
                    "apos" => Some("'"),
                    "nbsp" => Some(" "),
                    "minus" => Some("-"),
                    "times" => Some("*"),
                    "divide" => Some("/"),
                    "le" | "leq" => Some("<="),
                    "ge" | "geq" => Some(">="),
                    _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                        u32::from_str_radix(&entity[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| {
                                let mut buf = [0u8; 4];
                                out.push_str(c.encode_utf8(&mut buf));
                                ""
                            })
                    }
                    _ if entity.starts_with('#') => entity[1..]
                        .parse::<u32>()
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| {
                            let mut buf = [0u8; 4];
                            out.push_str(c.encode_utf8(&mut buf));
                            ""
                        }),
                    _ => None,
                };
                if let Some(text) = decoded {
                    out.push_str(text);
                    i += semi + 2;
                    continue;
                }
            }
        }
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &raw[i + 1..i + 3];
            if hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                let code = u8::from_str_radix(hex, 16).unwrap_or(0);
                // Only decode structural math characters; keep `%` used for
                // modulo / percentage intact.
                let decoded = match code {
                    b'<' | b'>' | b'&' | b'\\' | b'{' | b'}' | b'[' | b']' => Some(code as char),
                    _ => None,
                };
                if let Some(c) = decoded {
                    out.push(c);
                    i += 3;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Translate TeX4ht/Calibre-specific LaTeX idioms into syntax understood by
/// `latex2mathml`.
fn preprocess_latex(alt: &str) -> String {
    let decoded = decode_latex_alt(alt);
    let s = decoded.trim();
    if s.is_empty() || s.len() > 4096 {
        return String::new();
    }
    // Normalize aligned environments (the crate's `\begin{align}` handles
    // `&` and `\\` rows).
    let mut s = s
        .replace("\\begin{aligned}", "\\begin{align}")
        .replace("\\end{aligned}", "\\end{align}")
        .replace("\\begin{aligned*}", "\\begin{align}")
        .replace("\\end{aligned*}", "\\end{align}")
        .replace("\\degree", "^\\circ");

    // `\rm` was a plain TeX font switch, written as `{\rm d}` in TeX4ht alts.
    // Replace only as a whole command so `\mathrm`, `\rightharpoonup` etc.
    // are not touched.
    let mut rm = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 <= bytes.len()
            && &bytes[i + 1..i + 3] == b"rm"
            && !bytes.get(i + 3).is_some_and(|b| b.is_ascii_alphabetic())
        {
            rm.push_str("\\mathrm");
            i += 3;
        } else {
            let ch = s[i..].chars().next().unwrap_or('\0');
            rm.push(ch);
            i += ch.len_utf8();
        }
    }
    // `\text{...}` in latex2mathml cannot handle apostrophes such as `l'H`,
    // while `\mathrm{...}` parses them as a prime.
    s = rm.replace("\\mbox{", "\\mathrm{");

    // `\mathop{=}^{\mbox{l'H}}` → `\overset{\text{l'H}}{=}`.
    s = rewrite_mathop(&s);
    s
}

fn rewrite_mathop(input: &str) -> String {
    if !input.contains("\\mathop{") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("\\mathop{") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + "\\mathop{".len()..];
        let Some((base, after_base)) = take_braced_group(after) else {
            out.push_str("\\mathop{");
            rest = after;
            continue;
        };
        let cursor = after_base.trim_start();
        let limit = if let Some(next) = cursor.chars().next() {
            if next == '^' || next == '_' {
                let tail = &cursor[1..];
                let (arg, remainder) = if let Some(braced) = tail.strip_prefix('{') {
                    match take_braced_group(braced) {
                        Some(v) => (v.0.to_string(), v.1),
                        None => (String::new(), tail),
                    }
                } else {
                    match tail.chars().next() {
                        Some(c) => (c.to_string(), &tail[c.len_utf8()..]),
                        None => (String::new(), tail),
                    }
                };
                if arg.is_empty() {
                    None
                } else {
                    let cmd = if next == '^' { "\\overset" } else { "\\underset" };
                    Some((cmd, arg, remainder))
                }
            } else {
                None
            }
        } else {
            None
        };
        match limit {
            Some((cmd, arg, remainder)) => {
                out.push_str(cmd);
                out.push('{');
                out.push_str(&arg);
                out.push('}');
                out.push('{');
                out.push_str(base);
                out.push('}');
                rest = remainder;
            }
            None => {
                out.push_str("\\mathop{");
                out.push_str(base);
                out.push('}');
                rest = cursor;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Return the contents of a balanced `{...}` group and the suffix after it.
fn take_braced_group(input: &str) -> Option<(&str, &str)> {
    let mut depth = 1usize;
    let mut chars = input.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&input[..idx], &input[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

/// Fix known `latex2mathml` serialization quirks and escape unescaped text
/// characters so the fragment is well-formed XML.
fn polish_mathml(raw: &str) -> String {
    // `Node::SizedParen` emits `</mro>` instead of `</mo>`.
    let mut s = raw.replace("</mro>", "</mo>");
    // `ColumnAlign` emits unquoted `columnalign=left|right`.
    s = s
        .replace(" columnalign=left", " columnalign=\"left\"")
        .replace(" columnalign=right", " columnalign=\"right\"");

    // Escape raw `<` and `&` in MathML text nodes (e.g. `<mtext>x < y</mtext>`)
    // while keeping valid entity references intact.
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // `<` in MathML text (e.g. `<mo><</mo>`) is not a tag start; only
            // `<` followed by a name start or `/`, `!`, `?` opens a tag.
            let next = bytes.get(i + 1).copied();
            let is_tag = matches!(next, Some(b'/' | b'!' | b'?'))
                || next.is_some_and(|b| b.is_ascii_alphabetic());
            if is_tag {
                if let Some(rel) = s[i..].find('>') {
                    out.push_str(&s[i..i + rel + 1]);
                    i += rel + 1;
                    continue;
                }
            }
            out.push_str("&lt;");
            i += 1;
            continue;
        }
        if bytes[i] == b'&' {
            if is_xml_entity(&s[i..]) {
                if let Some(semi) = s[i..].find(';') {
                    out.push_str(&s[i..i + semi + 1]);
                    i += semi + 1;
                    continue;
                }
            }
            out.push_str("&amp;");
            i += 1;
            continue;
        }
        let ch = s[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_xml_entity(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('&') else { return false; };
    let Some(semi) = rest.find(';') else { return false; };
    if semi == 0 || semi > 12 {
        return false;
    }
    let body = &rest[..semi];
    if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
        !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
    } else if let Some(dec) = body.strip_prefix('#') {
        !dec.is_empty() && dec.bytes().all(|b| b.is_ascii_digit())
    } else {
        body.bytes().all(|b| b.is_ascii_alphanumeric())
    }
}

const ALLOWED_MATHML_TAGS: &[&str] = &[
    "math", "mrow", "mi", "mn", "mo", "mtext", "mspace", "mfrac", "msqrt", "mroot", "mstyle",
    "msub", "msup", "msubsup", "munder", "mover", "munderover", "mtable", "mtr", "mtd",
    "menclose", "mpadded", "mphantom", "maction", "semantics", "annotation",
];

/// Validate that `xml` is well-formed MathML containing only safe MathML tags.
fn is_safe_mathml(xml: &str) -> bool {
    if xml.len() > 65_536 || xml.contains("[PARSE ERROR") {
        return false;
    }
    let Ok(doc) = roxmltree::Document::parse(xml) else { return false; };
    let root = doc.root_element();
    if root.tag_name().name() != "math"
        || root.tag_name().namespace() != Some("http://www.w3.org/1998/Math/MathML")
    {
        return false;
    }
    for node in root.descendants() {
        if !node.is_element() {
            if node.text().is_some_and(|t| t.contains("[PARSE ERROR")) {
                return false;
            }
            continue;
        }
        if node.tag_name().namespace() != Some("http://www.w3.org/1998/Math/MathML")
            || !ALLOWED_MATHML_TAGS.contains(&node.tag_name().name())
        {
            return false;
        }
        if node.attribute("href").is_some() || node.attribute("xlink:href").is_some() {
            return false;
        }
    }
    true
}

/// Convert the LaTeX in an `<img alt="...">` into a self-contained MathML
/// element. Returns `None` (so the caller keeps the bitmap) for placeholders,
/// unsupported syntax, parse errors, or any XML safety failure.
pub fn latex_alt_to_mathml(alt: &str, display: DisplayStyle) -> Option<String> {
    let trimmed = alt.trim();
    if !uly_core::is_math_image_alt(trimmed) || trimmed == "{%}" || trimmed == "{}" {
        return None;
    }
    let latex = preprocess_latex(trimmed);
    if latex.is_empty() || !uly_core::is_math_image_alt(&latex) {
        return None;
    }
    let raw = latex_to_mathml(&latex, display).ok()?;
    let mathml = polish_mathml(&raw);
    if !is_safe_mathml(&mathml) {
        return None;
    }
    Some(mathml)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_raster_math_sources() {
        assert!(is_legacy_math_raster_src("images/01222.gif"));
        assert!(is_legacy_math_raster_src("../images/a.PNG?x=1"));
        assert!(is_legacy_math_raster_src("images/formula.jpeg#frag"));
        assert!(!is_legacy_math_raster_src("images/formula.svg"));
        assert!(!is_legacy_math_raster_src("images/formula.webp2"));
    }

    #[test]
    fn decodes_html_and_percent_entities_without_breaking_modulo() {
        assert_eq!(decode_latex_alt("a &lt; b &amp; c"), "a < b & c");
        assert_eq!(decode_latex_alt("x%3c1%3e0, 5%2 = 1"), "x<1>0, 5%2 = 1");
        assert_eq!(decode_latex_alt("&#x2212;1"), "\u{2212}1");
    }

    #[test]
    fn converts_user_example_to_block_mathml() {
        let alt = r"f(x)=\frac{(x-3)(x-1)^2}{x^3(x+2)},";
        let mathml = latex_alt_to_mathml(alt, DisplayStyle::Block).expect("convert formula");
        assert!(mathml.starts_with("<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"block\">"));
        assert!(mathml.contains("<mfrac>"));
        assert!(mathml.contains("<msup>"));
        assert!(is_safe_mathml(&mathml));
    }

    #[test]
    fn handles_tex4ht_idioms_and_fixes_crate_quirks() {
        let bigl = latex_alt_to_mathml(r"\biggl(\frac{1}{x}\biggr)", DisplayStyle::Inline)
            .expect("sized parens");
        assert!(bigl.contains("</mo>"));
        assert!(!bigl.contains("</mro>"));
        assert!(is_safe_mathml(&bigl));

        let rm = latex_alt_to_mathml(r"\frac{{\rm d}y}{{\rm d}x}=2x", DisplayStyle::Inline)
            .expect("rm idiom");
        assert!(rm.contains("mathvariant=\"normal\""));
        assert!(is_safe_mathml(&rm));

        let aligned = latex_alt_to_mathml(
            r"\begin{aligned}&a=b\\&c=d\end{aligned}",
            DisplayStyle::Block,
        )
        .expect("aligned env");
        assert!(aligned.contains("<mtable"));
        assert!(is_safe_mathml(&aligned));

        let mop = latex_alt_to_mathml(
            r"\lim_{x\to3}\frac{x^2-9}{x-3}\mathop{=}^{\mbox{l'H}}6",
            DisplayStyle::Inline,
        )
        .expect("mathop idiom");
        assert!(mop.contains("<mover>"));
        assert!(is_safe_mathml(&mop));
    }

    #[test]
    fn escapes_raw_comparison_operators_inside_mathml_tokens() {
        let mathml = latex_alt_to_mathml(
            r"x%3c1,\frac{\sin(x)}{2}%3c\frac{x}{2}%3c\frac{\tan(x)}{2}.",
            DisplayStyle::Inline,
        )
        .expect("comparison formula");
        assert!(mathml.contains("<mo>&lt;</mo>"));
        assert!(is_safe_mathml(&mathml));
    }

    #[test]
    fn falls_back_on_placeholders_and_malformed_latex() {
        assert!(latex_alt_to_mathml("{%}", DisplayStyle::Inline).is_none());
        assert!(latex_alt_to_mathml("{}", DisplayStyle::Inline).is_none());
        assert!(latex_alt_to_mathml(r"\sqrt{4x^6", DisplayStyle::Inline).is_none());
        assert!(latex_alt_to_mathml(r"\unknowncommand{x}", DisplayStyle::Inline).is_none());
    }
}
