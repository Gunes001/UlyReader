//! Shared WordprocessingML (OOXML) converter used by the DOC and WPS plugins.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use uly_core::*;
use zip::read::ZipArchive;

const MAX_XML_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct ResourceEntry {
    pub id: ResourceId,
    pub path: String,
    pub media_type: String,
    pub kind: ResourceKind,
}

/// Read a ZIP entry as text, applying XML size limits.
pub fn read_zip_entry_string(zip: &mut ZipArchive<File>, name: &str, limits: &Limits) -> Result<String, FormatError> {
    let mut entry = zip.by_name(name).map_err(|e| FormatError::InvalidDocument(format!("missing {name}: {e}")))?;
    let cap = limits.xml_bytes_max.min(MAX_XML_BYTES);
    let mut buf = Vec::new();
    (&mut entry).take((cap as u64) + 1).read_to_end(&mut buf).map_err(FormatError::Io)?;
    if buf.len() > cap { return Err(FormatError::ResourceTooLarge); }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Read an OPC relationships part (`(rId, target, type)` tuples).
pub fn read_rels(zip: &mut ZipArchive<File>, name: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut entry = match zip.by_name(name) { Ok(e) => e, Err(_) => return out };
    let mut buf = Vec::new();
    if (&mut entry).take((MAX_XML_BYTES as u64) + 1).read_to_end(&mut buf).is_err() { return out; }
    let xml = String::from_utf8_lossy(&buf);
    let doc = match roxmltree::Document::parse(&xml) { Ok(d) => d, Err(_) => return out };
    for node in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "Relationship") {
        let id = node.attribute("Id").unwrap_or("").to_string();
        let target = node.attribute("Target").unwrap_or("").to_string();
        let typ = node.attribute("Type").unwrap_or("").to_string();
        if !id.is_empty() && !target.is_empty() { out.push((id, target, typ)); }
    }
    out
}

/// Normalize an OPC relationship target (backslashes, `./` prefixes).
pub fn normalize_target(target: &str) -> String {
    let mut t = target.trim().replace('\\', "/");
    while let Some(rest) = t.strip_prefix("./") { t = rest.to_string(); }
    t
}

/// Guess an image media type from a resource path.
pub fn media_type_for_name(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".png") { Some("image/png") }
    else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") { Some("image/jpeg") }
    else if lower.ends_with(".gif") { Some("image/gif") }
    else if lower.ends_with(".webp") { Some("image/webp") }
    else if lower.ends_with(".svg") { Some("image/svg+xml") }
    else if lower.ends_with(".bmp") { Some("image/bmp") }
    else { None }
}

/// Read core document metadata, falling back to the file stem as title.
pub fn read_metadata(zip: &mut ZipArchive<File>, path: &Path) -> (String, Vec<String>, Option<String>) {
    let mut title: Option<String> = None;
    let mut authors: Vec<String> = Vec::new();
    let mut language: Option<String> = None;
    if let Ok(mut entry) = zip.by_name("docProps/core.xml") {
        let mut buf = Vec::new();
        if (&mut entry).take((MAX_XML_BYTES as u64) + 1).read_to_end(&mut buf).is_ok() {
            let xml = String::from_utf8_lossy(&buf);
            if let Ok(doc) = roxmltree::Document::parse(&xml) {
                for node in doc.descendants().filter(|n| n.is_element()) {
                    match node.tag_name().name() {
                        "title" if title.is_none() => {
                            let t = node.text().unwrap_or("").trim();
                            if !t.is_empty() { title = Some(t.to_string()); }
                        }
                        "creator" => {
                            let t = node.text().unwrap_or("").trim();
                            if !t.is_empty() && !authors.iter().any(|a| a == t) { authors.push(t.to_string()); }
                        }
                        "language" if language.is_none() => {
                            let t = node.text().unwrap_or("").trim();
                            if !t.is_empty() { language = Some(t.to_string()); }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    if title.as_deref().unwrap_or("").is_empty() {
        title = path.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string());
    }
    (title.unwrap_or_else(|| "Untitled".into()), authors, language)
}

#[derive(Debug, Default)]
pub struct ConvertResult {
    pub html: String,
    pub toc: Vec<TocItem>,
}

/// Convert a WordprocessingML `word/document.xml` body into reader HTML.
///
/// Exposed so other OOXML-based formats (for example WPS `.wpsxWriter` /
/// OOXML-in-`.wps` files) can reuse the same converter.
pub fn convert_document_xml(
    xml: &str,
    rel_targets: &HashMap<String, (String, String)>,
    resource_by_target: &HashMap<String, ResourceId>,
    numbering: &HashMap<String, NumberingDef>,
    notes: &Notes,
) -> Result<ConvertResult, FormatError> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| FormatError::InvalidDocument(format!("invalid word/document.xml: {e}")))?;
    let mut ctx = RenderCtx {
        out: String::new(),
        rel_targets,
        resource_by_target,
        numbering,
        notes,
        toc: Vec::new(),
        slug_counts: HashMap::new(),
        pending_footnotes: Vec::new(),
        list_stack: Vec::new(),
    };
    let Some(body) = doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "body") else {
        return Ok(ConvertResult { html: String::new(), toc: Vec::new() });
    };
    for child in body.children().filter(|n| n.is_element()) {
        render_body_child(child, &mut ctx);
    }
    close_all_lists(&mut ctx);
    render_pending_footnotes(&mut ctx);
    Ok(ConvertResult { html: ctx.out, toc: ctx.toc })
}

struct RenderCtx<'a> {
    out: String,
    rel_targets: &'a HashMap<String, (String, String)>,
    resource_by_target: &'a HashMap<String, ResourceId>,
    numbering: &'a HashMap<String, NumberingDef>,
    notes: &'a Notes,
    toc: Vec<TocItem>,
    slug_counts: HashMap<String, usize>,
    pending_footnotes: Vec<String>,
    list_stack: Vec<ListState>,
}

#[derive(Clone)]
struct ListState {
    num_id: String,
    ilvl: u8,
    ordered: bool,
}

fn render_body_child(node: roxmltree::Node<'_, '_>, ctx: &mut RenderCtx<'_>) {
    match node.tag_name().name() {
        "p" => render_paragraph(node, ctx),
        "tbl" => { close_all_lists(ctx); render_table(node, ctx); }
        "sectPr" => {}
        _ => {
            for child in node.children().filter(|n| n.is_element()) {
                render_body_child(child, ctx);
            }
        }
    }
}


fn paragraph_style(p: roxmltree::Node<'_, '_>) -> Option<String> {
    let ppr = p.children().find(|n| n.is_element() && n.tag_name().name() == "pPr")?;
    let pstyle = ppr.children().find(|n| n.is_element() && n.tag_name().name() == "pStyle")?;
    pstyle
        .attribute((w_ns(), "val"))
        .or_else(|| pstyle.attribute("w:val"))
        .or_else(|| pstyle.attributes().find(|a| a.name() == "val").map(|a| a.value()))
        .map(|s| s.to_string())
}

fn outline_level(p: roxmltree::Node<'_, '_>) -> Option<u8> {
    let ppr = p.children().find(|n| n.is_element() && n.tag_name().name() == "pPr")?;
    let ol = ppr.children().find(|n| n.is_element() && n.tag_name().name() == "outlineLvl")?;
    let v = ol
        .attribute((w_ns(), "val"))
        .or_else(|| ol.attribute("w:val"))
        .or_else(|| ol.attributes().find(|a| a.name() == "val").map(|a| a.value()))?;
    v.parse().ok()
}

fn w_ns() -> &'static str { "http://schemas.openxmlformats.org/wordprocessingml/2006/main" }

fn paragraph_numpr(p: roxmltree::Node<'_, '_>) -> Option<(String, u8)> {
    let ppr = p.children().find(|n| n.is_element() && n.tag_name().name() == "pPr")?;
    let numpr = ppr.children().find(|n| n.is_element() && n.tag_name().name() == "numPr")?;
    let ilvl = numpr
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "ilvl")
        .and_then(attr_val)
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(0);
    let num_id = numpr
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "numId")
        .and_then(attr_val)
        .map(|s| s.to_string())?;
    if num_id.is_empty() || num_id == "0" {
        return None;
    }
    Some((num_id, ilvl))
}

fn bookmark_id(p: roxmltree::Node<'_, '_>) -> Option<String> {
    // Prefer w:bookmarkStart inside this paragraph; fall back to id attribute.
    for n in p.descendants().filter(|n| n.is_element() && n.tag_name().name() == "bookmarkStart") {
        let name = n.attribute((w_ns(), "name"))
            .or_else(|| n.attribute("w:name"))
            .or_else(|| n.attributes().find(|a| a.name() == "name").map(|a| a.value()));
        if let Some(name) = name {
            let name = name.trim();
            if !name.is_empty() && !name.starts_with('_') {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in text.chars().flat_map(|c| c.to_lowercase()) {
        let ok = c.is_alphanumeric() || c == '-' || c == '_' || c > '\u{7f}';
        if ok {
            out.push(c);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
        if out.len() > 80 { break; }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() { "section".into() } else { out }
}

fn unique_anchor(ctx: &mut RenderCtx<'_>, base: &str) -> String {
    let base = if base.is_empty() { "section".to_string() } else { base.to_string() };
    let n = ctx.slug_counts.entry(base.clone()).or_insert(0);
    *n += 1;
    if *n == 1 { base } else { format!("{base}-{}", *n) }
}

fn close_lists_to(ctx: &mut RenderCtx<'_>, depth: usize) {
    while ctx.list_stack.len() > depth {
        if let Some(state) = ctx.list_stack.pop() {
            ctx.out.push_str(if state.ordered { "</ol>" } else { "</ul>" });
        }
    }
}

fn close_all_lists(ctx: &mut RenderCtx<'_>) {
    close_lists_to(ctx, 0);
}

fn open_list_for(ctx: &mut RenderCtx<'_>, num_id: &str, ilvl: u8, ordered: bool) {
    let depth = ilvl as usize;
    // Close deeper or mismatched levels.
    while ctx.list_stack.len() > depth + 1 {
        if let Some(state) = ctx.list_stack.pop() {
            ctx.out.push_str(if state.ordered { "</ol>" } else { "</ul>" });
        }
    }
    if ctx.list_stack.len() == depth + 1 {
        let same = ctx.list_stack.last().map(|s| s.num_id == num_id && s.ilvl == ilvl && s.ordered == ordered).unwrap_or(false);
        if !same {
            close_lists_to(ctx, depth);
        }
    }
    while ctx.list_stack.len() < depth {
        // Missing intermediate level; open a neutral list to keep nesting valid.
        let tag = "ul";
        ctx.out.push('<'); ctx.out.push_str(tag); ctx.out.push('>');
        ctx.list_stack.push(ListState { num_id: num_id.to_string(), ilvl: ctx.list_stack.len() as u8, ordered: false });
    }
    if ctx.list_stack.len() == depth {
        ctx.out.push_str(if ordered { "<ol>" } else { "<ul>" });
        ctx.list_stack.push(ListState { num_id: num_id.to_string(), ilvl, ordered });
    }
}

fn is_list_ordered(numbering: &HashMap<String, NumberingDef>, num_id: &str, ilvl: u8) -> bool {
    numbering
        .get(num_id)
        .and_then(|d| d.levels.get(&ilvl))
        .map(|lvl| lvl.is_ordered())
        .unwrap_or(false)
}

fn render_paragraph(p: roxmltree::Node<'_, '_>, ctx: &mut RenderCtx<'_>) {
    let style = paragraph_style(p);
    let mut tag = match style.as_deref() {
        Some("Title") | Some("Ttl") => "h1",
        Some("Heading1") | Some("heading 1") | Some("1") => "h1",
        Some("Heading2") | Some("heading 2") | Some("2") => "h2",
        Some("Heading3") | Some("heading 3") | Some("3") => "h3",
        Some("Heading4") | Some("heading 4") | Some("4") => "h4",
        Some("Heading5") | Some("heading 5") | Some("5") => "h5",
        Some("Heading6") | Some("heading 6") | Some("6") => "h6",
        _ => "p",
    };
    if tag == "p" {
        tag = match outline_level(p) {
            Some(0) => "h1",
            Some(1) => "h2",
            Some(2) => "h3",
            Some(3) => "h4",
            Some(4) => "h5",
            Some(5) => "h6",
            _ => "p",
        };
    }

    let mut inner = String::new();
    let mut note_ids: Vec<String> = Vec::new();
    render_paragraph_runs(p, &mut inner, &mut note_ids, ctx);

    let is_empty = inner.trim().is_empty() && !inner.contains("<img") && !inner.contains("<br");
    // Collect footnote refs to render after the block (keeps HTML simple/valid).
    for nid in &note_ids {
        if let Some(note_html) = ctx.notes.footnotes.get(nid) {
            let marker = format!("<sup id=\"fnref-{id}\"><a href=\"#fn-{id}\">{id}</a></sup>", id = escape_attr(nid));
            inner.push_str(&marker);
            ctx.pending_footnotes.push(nid.clone());
            let _ = note_html; // rendered later
        } else {
            // Unknown footnote: keep a small marker.
            inner.push_str(&format!("<sup>[{}]</sup>", escape_html(nid)));
        }
    }

    // List handling: list paragraphs become <li> inside <ol>/<ul>.
    if let Some((num_id, ilvl)) = paragraph_numpr(p) {
        let ordered = is_list_ordered(ctx.numbering, &num_id, ilvl);
        open_list_for(ctx, &num_id, ilvl, ordered);
        if is_empty {
            ctx.out.push_str("<li><br/></li>");
        } else {
            ctx.out.push_str("<li>");
            ctx.out.push_str(&inner);
            ctx.out.push_str("</li>\n");
        }
        return;
    }

    // Non-list paragraph closes any open list.
    close_all_lists(ctx);

    if is_empty {
        ctx.out.push_str("<p><br/></p>\n");
        return;
    }

    // Heading anchor / TOC.
    let mut id_attr: Option<String> = None;
    if matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
        let plain = html_to_plain(&inner);
        let plain = plain.trim().to_string();
        if !plain.is_empty() {
            let base = bookmark_id(p).unwrap_or_else(|| slugify(&plain));
            let anchor = unique_anchor(ctx, &base);
            let depth = match tag {
                "h1" => 0u16, "h2" => 1, "h3" => 2, "h4" => 3, "h5" => 4, _ => 5,
            };
            ctx.toc.push(TocItem {
                title: plain.chars().take(240).collect(),
                section: SectionId(0),
                fragment: Some(anchor.clone()),
                depth,
            });
            id_attr = Some(anchor);
        }
    }

    ctx.out.push('<');
    ctx.out.push_str(tag);
    if let Some(id) = id_attr {
        ctx.out.push_str(" id=\"");
        ctx.out.push_str(&escape_attr(&id));
        ctx.out.push('"');
    }
    ctx.out.push('>');
    ctx.out.push_str(&inner);
    ctx.out.push_str("</");
    ctx.out.push_str(tag);
    ctx.out.push_str(">\n");
}

fn render_paragraph_runs(
    p: roxmltree::Node<'_, '_>,
    out: &mut String,
    note_ids: &mut Vec<String>,
    ctx: &RenderCtx<'_>,
) {
    for child in p.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "r" => render_run(child, out, note_ids, ctx),
            "hyperlink" => {
                let rid = child
                    .attribute((r_ns(), "id"))
                    .or_else(|| child.attribute("r:id"))
                    .or_else(|| child.attributes().find(|a| a.name() == "id").map(|a| a.value()));
                let anchor = child
                    .attribute((w_ns(), "anchor"))
                    .or_else(|| child.attribute("w:anchor"))
                    .or_else(|| child.attributes().find(|a| a.name() == "anchor").map(|a| a.value()));
                let href = rid
                    .and_then(|id| ctx.rel_targets.get(id))
                    .and_then(|(t, typ)| {
                        if typ.to_ascii_lowercase().ends_with("/hyperlink") { Some(t.clone()) } else { None }
                    })
                    .or_else(|| anchor.map(|a| format!("#{}", a)));
                if let Some(href) = href {
                    out.push_str("<a href=\"");
                    out.push_str(&escape_attr(&href));
                    out.push_str("\">");
                    for r in child.children().filter(|n| n.is_element() && n.tag_name().name() == "r") {
                        render_run(r, out, note_ids, ctx);
                    }
                    out.push_str("</a>");
                } else {
                    for r in child.children().filter(|n| n.is_element() && n.tag_name().name() == "r") {
                        render_run(r, out, note_ids, ctx);
                    }
                }
            }
            "ins" | "smartTag" | "sdt" | "sdtContent" | "dir" | "bdo" => {
                render_runs_container(child, out, note_ids, ctx);
            }
            "bookmarkStart" | "bookmarkEnd" | "proofErr" => {}
            "br" => out.push_str("<br/>"),
            _ => {}
        }
    }
}

fn render_runs_container(
    node: roxmltree::Node<'_, '_>,
    out: &mut String,
    note_ids: &mut Vec<String>,
    ctx: &RenderCtx<'_>,
) {
    for child in node.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "r" => render_run(child, out, note_ids, ctx),
            "hyperlink" => {
                // handle nested hyperlink containers
                let rid = child.attribute((r_ns(), "id")).or_else(|| child.attribute("r:id")).or_else(|| child.attributes().find(|a| a.name() == "id").map(|a| a.value()));
                let anchor = child.attribute((w_ns(), "anchor")).or_else(|| child.attribute("w:anchor")).or_else(|| child.attributes().find(|a| a.name() == "anchor").map(|a| a.value()));
                let href = rid.and_then(|id| ctx.rel_targets.get(id)).and_then(|(t, typ)| { if typ.to_ascii_lowercase().ends_with("/hyperlink") { Some(t.clone()) } else { None } }).or_else(|| anchor.map(|a| format!("#{}", a)));
                if let Some(href) = href {
                    out.push_str("<a href=\""); out.push_str(&escape_attr(&href)); out.push_str("\">");
                    for r in child.children().filter(|n| n.is_element()) { render_runs_container(r, out, note_ids, ctx); }
                    out.push_str("</a>");
                } else {
                    for r in child.children().filter(|n| n.is_element()) { render_runs_container(r, out, note_ids, ctx); }
                }
            }
            "ins" | "smartTag" | "sdt" | "sdtContent" | "dir" | "bdo" => render_runs_container(child, out, note_ids, ctx),
            "p" => {}
            _ => render_runs_container(child, out, note_ids, ctx),
        }
    }
}

fn r_ns() -> &'static str { "http://schemas.openxmlformats.org/officeDocument/2006/relationships" }


fn run_props_full(r: roxmltree::Node<'_, '_>) -> (bool, bool, bool, bool, bool) {
    let mut bold = false;
    let mut italic = false;
    let mut underline = false;
    let mut strike = false;
    let mut sup = false;
    let mut sub = false;
    if let Some(rpr) = r.children().find(|n| n.is_element() && n.tag_name().name() == "rPr") {
        for c in rpr.children().filter(|n| n.is_element()) {
            match c.tag_name().name() {
                "b" => { if !is_false_val(c) { bold = true; } }
                "i" => { if !is_false_val(c) { italic = true; } }
                "u" => {
                    let v = attr_val(c).unwrap_or("single");
                    if v != "none" { underline = true; }
                }
                "strike" | "dstrike" => { if !is_false_val(c) { strike = true; } }
                "vertAlign" => {
                    let v = attr_val(c).unwrap_or("");
                    if v == "superscript" { sup = true; }
                    if v == "subscript" { sub = true; }
                }
                _ => {}
            }
        }
    }
    let _ = sub;
    (bold, italic, underline, strike, sup)
}

fn run_vert(r: roxmltree::Node<'_, '_>) -> Option<&'static str> {
    let rpr = r.children().find(|n| n.is_element() && n.tag_name().name() == "rPr")?;
    let va = rpr.children().find(|n| n.is_element() && n.tag_name().name() == "vertAlign")?;
    match attr_val(va).unwrap_or("") {
        "superscript" => Some("sup"),
        "subscript" => Some("sub"),
        _ => None,
    }
}

fn is_false_val(node: roxmltree::Node<'_, '_>) -> bool {
    matches!(attr_val(node), Some("0") | Some("false") | Some("off"))
}

fn attr_val<'a, 'input>(node: roxmltree::Node<'a, 'input>) -> Option<&'a str> {
    node.attribute((w_ns(), "val"))
        .or_else(|| node.attribute("w:val"))
        .or_else(|| node.attributes().find(|a| a.name() == "val").map(|a| a.value()))
}

fn render_run(
    r: roxmltree::Node<'_, '_>,
    out: &mut String,
    note_ids: &mut Vec<String>,
    ctx: &RenderCtx<'_>,
) {
    let (bold, italic, underline, strike, _sup) = run_props_full(r);
    let vert = run_vert(r);

    let mut content = String::new();
    for c in r.children().filter(|n| n.is_element()) {
        match c.tag_name().name() {
            "t" => {
                let text = c.text().unwrap_or("");
                if !text.is_empty() { content.push_str(&escape_html(text)); }
            }
            "tab" => content.push_str("&nbsp;&nbsp;&nbsp;&nbsp;"),
            "br" | "cr" => content.push_str("<br/>"),
            "noBreakHyphen" => content.push('-'),
            "softHyphen" => content.push('\u{00AD}'),
            "footnoteReference" => {
                let id = attr_val(c)
                    .or_else(|| c.attribute((w_ns(), "id")))
                    .or_else(|| c.attribute("w:id"))
                    .or_else(|| c.attributes().find(|a| a.name() == "id").map(|a| a.value()))
                    .unwrap_or("");
                if !id.is_empty() && id != "-1" && id != "0" {
                    note_ids.push(id.to_string());
                }
            }
            "endnoteReference" => {
                let id = attr_val(c)
                    .or_else(|| c.attribute((w_ns(), "id")))
                    .or_else(|| c.attribute("w:id"))
                    .or_else(|| c.attributes().find(|a| a.name() == "id").map(|a| a.value()))
                    .unwrap_or("");
                if !id.is_empty() && id != "-1" && id != "0" {
                    note_ids.push(format!("end{id}"));
                }
            }
            "drawing" | "pict" => {
                if let Some(html) = render_drawing(c, ctx.rel_targets, ctx.resource_by_target) {
                    content.push_str(&html);
                }
            }
            _ => {}
        }
    }
    if content.is_empty() { return; }

    let mut prefixes: Vec<&str> = Vec::new();
    let mut suffixes: Vec<&str> = Vec::new();
    if bold { prefixes.push("<strong>"); suffixes.insert(0, "</strong>"); }
    if italic { prefixes.push("<em>"); suffixes.insert(0, "</em>"); }
    if underline { prefixes.push("<u>"); suffixes.insert(0, "</u>"); }
    if strike { prefixes.push("<s>"); suffixes.insert(0, "</s>"); }
    if let Some(v) = vert {
        prefixes.push(match v { "sup" => "<sup>", "sub" => "<sub>", _ => "<span>" });
        suffixes.insert(0, match v { "sup" => "</sup>", "sub" => "</sub>", _ => "</span>" });
    }
    for pfx in &prefixes { out.push_str(pfx); }
    out.push_str(&content);
    for sfx in &suffixes { out.push_str(sfx); }
}

fn render_drawing(
    node: roxmltree::Node<'_, '_>,
    rel_targets: &HashMap<String, (String, String)>,
    resource_by_target: &HashMap<String, ResourceId>,
) -> Option<String> {
    for n in node.descendants().filter(|n| n.is_element()) {
        let name = n.tag_name().name();
        if name == "blip" || name == "imagedata" {
            let rid = n
                .attribute((r_ns(), "embed"))
                .or_else(|| n.attribute((r_ns(), "id")))
                .or_else(|| n.attribute("r:embed"))
                .or_else(|| n.attribute("r:id"))
                .or_else(|| n.attributes().find(|a| a.name() == "embed" || a.name() == "id").map(|a| a.value()));
            if let Some(rid) = rid {
                if let Some((target, _typ)) = rel_targets.get(rid) {
                    let norm = normalize_target(target);
                    if let Some(id) = resource_by_target.get(&norm).or_else(|| resource_by_target.get(target)) {
                        return Some(format!("<img src=\"docimg:{}\" alt=\"\" />", id.0));
                    }
                }
            }
        }
    }
    None
}

fn render_table(tbl: roxmltree::Node<'_, '_>, ctx: &mut RenderCtx<'_>) {
    ctx.out.push_str("<table><tbody>\n");
    for row in tbl.children().filter(|n| n.is_element() && n.tag_name().name() == "tr") {
        ctx.out.push_str("<tr>");
        for cell in row.children().filter(|n| n.is_element() && n.tag_name().name() == "tc") {
            let (colspan, rowspan, _drop) = cell_span(cell);
            // vMerge continue means this cell is merged into the one above; skip emitting.
            if is_vmerge_continue(cell) { continue; }
            ctx.out.push_str("<td");
            if colspan > 1 { ctx.out.push_str(&format!(" colspan=\"{}\"", colspan)); }
            if rowspan > 1 { ctx.out.push_str(&format!(" rowspan=\"{}\"", rowspan)); }
            ctx.out.push('>');
            let mut has_block = false;
            for child in cell.children().filter(|n| n.is_element()) {
                match child.tag_name().name() {
                    "p" => {
                        let mut inner = String::new();
                        let mut note_ids: Vec<String> = Vec::new();
                        render_paragraph_runs(child, &mut inner, &mut note_ids, ctx);
                        let is_empty = inner.trim().is_empty() && !inner.contains("<img") && !inner.contains("<br");
                        if is_empty { ctx.out.push_str("<p><br/></p>"); }
                        else { ctx.out.push_str("<p>"); ctx.out.push_str(&inner); ctx.out.push_str("</p>"); }
                        has_block = true;
                    }
                    "tbl" => { render_table(child, ctx); has_block = true; }
                    _ => {}
                }
            }
            if !has_block { ctx.out.push_str("<br/>"); }
            ctx.out.push_str("</td>");
        }
        ctx.out.push_str("</tr>\n");
    }
    ctx.out.push_str("</tbody></table>\n");
}


fn cell_span(tc: roxmltree::Node<'_, '_>) -> (u32, u32, bool) {
    let mut colspan = 1u32;
    let mut rowspan = 1u32;
    if let Some(tcpr) = tc.children().find(|n| n.is_element() && n.tag_name().name() == "tcPr") {
        if let Some(gs) = tcpr.children().find(|n| n.is_element() && n.tag_name().name() == "gridSpan") {
            if let Some(v) = attr_val(gs).and_then(|v| v.parse::<u32>().ok()) { colspan = v.max(1); }
        }
        if let Some(vm) = tcpr.children().find(|n| n.is_element() && n.tag_name().name() == "vMerge") {
            let val = attr_val(vm).unwrap_or("continue"); // present with no val => continue in some producers; "restart" starts
            if val == "restart" { rowspan = 1; } // real rowspan needs row scan; mark restart
        }
    }
    (colspan, rowspan, false)
}

fn is_vmerge_continue(tc: roxmltree::Node<'_, '_>) -> bool {
    let Some(tcpr) = tc.children().find(|n| n.is_element() && n.tag_name().name() == "tcPr") else { return false; };
    let Some(vm) = tcpr.children().find(|n| n.is_element() && n.tag_name().name() == "vMerge") else { return false; };
    let val = attr_val(vm);
    // vMerge with val="restart" starts a merge; missing val or "continue" continues.
    !matches!(val, Some("restart"))
}

// ---- numbering (lists) ----

#[derive(Debug, Clone, Default)]
pub struct NumberingDef {
    pub levels: HashMap<u8, NumberingLevel>,
}

#[derive(Debug, Clone, Default)]
pub struct NumberingLevel {
    pub num_fmt: String, // "decimal", "bullet", "lowerLetter", "roman", etc.
}

impl NumberingLevel {
    pub fn is_ordered(&self) -> bool {
        !matches!(self.num_fmt.as_str(), "bullet" | "none" | "")
    }
}

pub fn read_numbering(zip: &mut ZipArchive<File>) -> HashMap<String, NumberingDef> {
    let mut out: HashMap<String, NumberingDef> = HashMap::new();
    let xml = match read_zip_entry_string_opt(zip, "word/numbering.xml") {
        Some(s) => s,
        None => return out,
    };
    let doc = match roxmltree::Document::parse(&xml) { Ok(d) => d, Err(_) => return out };
    // abstractNum definitions
    let mut abstracts: HashMap<String, HashMap<u8, NumberingLevel>> = HashMap::new();
    for an in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "abstractNum") {
        let abs_id = attr_val(an).or_else(|| an.attributes().find(|a| a.name().ends_with("abstractNumId")).map(|a| a.value())).unwrap_or("").to_string();
        if abs_id.is_empty() { continue; }
        let mut levels = HashMap::new();
        for lvl in an.children().filter(|n| n.is_element() && n.tag_name().name() == "lvl") {
            let ilvl = attr_val(lvl).and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
            let num_fmt = lvl.children().find(|n| n.is_element() && n.tag_name().name() == "numFmt").and_then(|n| attr_val(n)).unwrap_or("bullet").to_string();
            levels.insert(ilvl, NumberingLevel { num_fmt });
        }
        abstracts.insert(abs_id, levels);
    }
    // num -> abstractNum mapping
    for num in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "num") {
        let num_id = attr_val(num).or_else(|| num.attributes().find(|a| a.name().ends_with("numId")).map(|a| a.value())).unwrap_or("").to_string();
        if num_id.is_empty() { continue; }
        let abs_ref = num.children().find(|n| n.is_element() && n.tag_name().name() == "abstractNumId").and_then(|n| attr_val(n)).unwrap_or("").to_string();
        if let Some(levels) = abstracts.get(&abs_ref) {
            // also apply lvlOverride if present
            let mut merged = levels.clone();
            for ovr in num.children().filter(|n| n.is_element() && n.tag_name().name() == "lvlOverride") {
                let ilvl = attr_val(ovr).and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
                if let Some(start) = ovr.children().find(|n| n.is_element() && n.tag_name().name() == "startOverride") {
                    let _ = start; // start value not needed for HTML
                }
                if let Some(lvl) = ovr.children().find(|n| n.is_element() && n.tag_name().name() == "lvl") {
                    let num_fmt = lvl.children().find(|n| n.is_element() && n.tag_name().name() == "numFmt").and_then(|n| attr_val(n)).unwrap_or("bullet").to_string();
                    merged.insert(ilvl, NumberingLevel { num_fmt });
                }
            }
            out.insert(num_id, NumberingDef { levels: merged });
        }
    }
    out
}

// ---- notes (footnotes/endnotes) ----

#[derive(Debug, Clone, Default)]
pub struct Notes {
    pub footnotes: HashMap<String, String>,
    pub endnotes: HashMap<String, String>,
}

pub fn read_notes(zip: &mut ZipArchive<File>, rel_targets: &HashMap<String, (String, String)>, resource_by_target: &HashMap<String, ResourceId>, numbering: &HashMap<String, NumberingDef>) -> Notes {
    let mut notes = Notes::default();
    notes.footnotes = read_notes_part(zip, "word/footnotes.xml", "footnote", rel_targets, resource_by_target, numbering);
    notes.endnotes = read_notes_part(zip, "word/endnotes.xml", "endnote", rel_targets, resource_by_target, numbering);
    // merge endnotes as end<id> keys so they don't collide
    let end: HashMap<String, String> = notes.endnotes.drain().map(|(k, v)| (format!("end{k}"), v)).collect();
    notes.footnotes.extend(end);
    notes
}

fn read_notes_part(
    zip: &mut ZipArchive<File>,
    name: &str,
    item_name: &str,
    rel_targets: &HashMap<String, (String, String)>,
    resource_by_target: &HashMap<String, ResourceId>,
    numbering: &HashMap<String, NumberingDef>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let xml = match read_zip_entry_string_opt(zip, name) { Some(s) => s, None => return out };
    let doc = match roxmltree::Document::parse(&xml) { Ok(d) => d, Err(_) => return out };
    for note in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == item_name) {
        let id = attr_val(note).or_else(|| note.attribute((w_ns(), "id"))).or_else(|| note.attribute("w:id")).or_else(|| note.attributes().find(|a| a.name() == "id").map(|a| a.value())).unwrap_or("").to_string();
        if id.is_empty() || id == "-1" || id == "0" { continue; } // separators
        let note_type = note.attribute((w_ns(), "type")).or_else(|| note.attribute("w:type")).or_else(|| note.attributes().find(|a| a.name() == "type").map(|a| a.value())).unwrap_or("");
        if matches!(note_type, "separator" | "continuationSeparator") { continue; }
        let mut ctx = RenderCtx {
            out: String::new(),
            rel_targets,
            resource_by_target,
            numbering,
            notes: &Notes::default(),
            toc: Vec::new(),
            slug_counts: HashMap::new(),
            pending_footnotes: Vec::new(),
            list_stack: Vec::new(),
        };
        for child in note.children().filter(|n| n.is_element()) {
            render_body_child(child, &mut ctx);
        }
        close_all_lists(&mut ctx);
        let html = ctx.out.trim().to_string();
        if !html.is_empty() { out.insert(id, html); }
    }
    out
}

fn render_pending_footnotes(ctx: &mut RenderCtx<'_>) {
    if ctx.pending_footnotes.is_empty() { return; }
    // Deduplicate while preserving order.
    let mut seen: HashSet<String> = HashSet::new();
    let mut ids: Vec<String> = Vec::new();
    for id in ctx.pending_footnotes.drain(..) {
        if seen.insert(id.clone()) { ids.push(id); }
    }
    ctx.out.push_str("<section class=\"footnotes\"><hr/><ol>\n");
    for id in ids {
        let body = ctx.notes.footnotes.get(&id).cloned().unwrap_or_default();
        ctx.out.push_str(&format!("<li id=\"fn-{id}\">", id = escape_attr(&id)));
        if body.is_empty() {
            ctx.out.push_str("<p></p>");
        } else {
            ctx.out.push_str(&body);
        }
        ctx.out.push_str(&format!(" <a href=\"#fnref-{id}\">↩</a></li>\n", id = escape_attr(&id)));
    }
    ctx.out.push_str("</ol></section>\n");
}

fn html_to_plain(html: &str) -> String {
    // Very small tag stripper for heading text extraction.
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&nbsp;", " ").replace("&#39;", "'")
}

fn read_zip_entry_string_opt(zip: &mut ZipArchive<File>, name: &str) -> Option<String> {
    let mut entry = zip.by_name(name).ok()?;
    let mut buf = Vec::new();
    (&mut entry).take((MAX_XML_BYTES as u64) + 1).read_to_end(&mut buf).ok()?;
    if buf.len() > MAX_XML_BYTES { return None; }
    Some(String::from_utf8_lossy(&buf).into_owned())
}


fn escape_html(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\u{00A0}' => o.push_str("&nbsp;"),
            _ => o.push(c),
        }
    }
    o
}

fn escape_attr(s: &str) -> String {
    escape_html(s).replace('\'', "&#39;")
}
