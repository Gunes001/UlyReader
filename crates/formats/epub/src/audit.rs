//! Bounded EPUB 3 conformance and cleanup audit used by the reading checkup.

use super::*;

const MAX_AUDIT_TOTAL_BYTES: usize = 512 * 1024 * 1024;
const MAX_SKIPPED_PATH_SAMPLES: usize = 3;

pub(super) fn compute(source: &mut EpubSource, limits: &Limits) -> EpubAudit {
    // The archive itself is already bounded by `archive_entries_max`, so do not
    // impose a much smaller per-kind count cap that would truncate legitimate
    // long books (e.g. serialized novels with 1000+ chapters). Peak memory stays
    // bounded because files are scanned one at a time under per-file byte caps.
    let document_limit = limits.archive_entries_max;
    let stylesheet_limit = limits.archive_entries_max;
    let mut audit = EpubAudit {
        package_version: source.package_version.clone(),
        is_epub3: is_epub3_version(&source.package_version),
        has_nav: source.has_nav,
        has_ncx: source.has_ncx,
        has_guide: source.has_guide,
        has_dcterms_modified: source.has_dcterms_modified,
        has_legacy_cover_meta: source.has_legacy_cover_meta,
        spine_legacy_docs: source.spine_legacy_docs,
        remote_manifest_items: source.remote_manifest_items,
        missing_unique_identifier: source.missing_unique_identifier,
        unresolved_spine_idrefs: source.unresolved_spine_idrefs,
        missing_manifest_files: source.missing_manifest_files,
        missing_title: source.missing_title,
        missing_language: source.missing_language,
        duplicate_manifest_ids: source.duplicate_manifest_ids,
        dcterms_modified_invalid: source.dcterms_modified_invalid,
        nav_without_toc: nav_missing_toc(source, limits),
        document_limit,
        stylesheet_limit,
        scan_bytes_limit: MAX_AUDIT_TOTAL_BYTES,
        document_bytes_limit: limits.xhtml_bytes_max,
        stylesheet_bytes_limit: limits.css_sheet_bytes_max,
        ..EpubAudit::default()
    };

    let targets: Vec<(String, String)> = source
        .manifest_order
        .iter()
        .filter_map(|path| {
            let item = source.manifest.get(path)?;
            let media_type = item.media_type.clone();
            if media_type == "application/xhtml+xml"
                || media_type == "text/html"
                || media_type == "text/css"
            {
                Some((path.clone(), media_type))
            } else {
                None
            }
        })
        .collect();

    for (path, media_type) in &targets {
        if media_type == "text/css" {
            audit.total_stylesheets = audit.total_stylesheets.saturating_add(1);
        } else {
            audit.total_documents = audit.total_documents.saturating_add(1);
        }
        if let Some(size) = source.archive.entry_size(path) {
            let size = size.min(usize::MAX as u64) as usize;
            audit.total_target_bytes = audit.total_target_bytes.saturating_add(size);
        }
    }

    // Cheap, bounded OCF/OPF structural checks modeled on EPUBCheck. These do
    // not scan file contents, so they remain accurate even when the document /
    // stylesheet budget is exhausted.
    let ocf = source.archive.ocf_facts();
    audit.mimetype_missing = !ocf.has_mimetype;
    audit.mimetype_not_first = ocf.has_mimetype && !ocf.mimetype_first;
    audit.mimetype_not_stored = ocf.has_mimetype && !ocf.mimetype_stored;
    audit.mimetype_bad_content = ocf.has_mimetype && !ocf.mimetype_content_ok;
    audit.duplicate_entries_folded = ocf.duplicate_entries_folded;
    audit.spaces_in_names = ocf.spaces_in_names;
    audit.resources_in_meta_inf = ocf.resources_in_meta_inf;
    audit.undeclared_content_files = count_undeclared_content_files(source);

    let mut budget = MAX_AUDIT_TOTAL_BYTES;
    let mut doc_ids: HashMap<String, HashSet<String>> = HashMap::new();
    let mut pending_links: Vec<(String, String)> = Vec::new();
    const MAX_LINKS: usize = 50_000;
    for (path, media_type) in targets {
        let is_document = media_type == "application/xhtml+xml" || media_type == "text/html";
        let is_stylesheet = media_type == "text/css";
        if !is_document && !is_stylesheet {
            continue;
        }
        if is_document && audit.scanned_documents >= document_limit {
            audit.scan_truncated = true;
            audit.skipped_due_to_document_limit =
                audit.skipped_due_to_document_limit.saturating_add(1);
            record_skipped(&mut audit, &path);
            continue;
        }
        if is_stylesheet && audit.scanned_stylesheets >= stylesheet_limit {
            audit.scan_truncated = true;
            audit.skipped_due_to_stylesheet_limit =
                audit.skipped_due_to_stylesheet_limit.saturating_add(1);
            record_skipped(&mut audit, &path);
            continue;
        }
        if budget == 0 {
            audit.scan_truncated = true;
            audit.skipped_due_to_byte_limit = audit.skipped_due_to_byte_limit.saturating_add(1);
            record_skipped(&mut audit, &path);
            continue;
        }
        let file_limit = if is_document {
            limits.xhtml_bytes_max
        } else {
            limits.css_sheet_bytes_max
        };
        let cap = file_limit.min(budget);
        if cap == 0 {
            audit.scan_truncated = true;
            if file_limit == 0 {
                audit.skipped_due_to_file_size_limit =
                    audit.skipped_due_to_file_size_limit.saturating_add(1);
            } else {
                audit.skipped_due_to_byte_limit =
                    audit.skipped_due_to_byte_limit.saturating_add(1);
            }
            record_skipped(&mut audit, &path);
            continue;
        }
        let bytes = match source.archive.read_capped(&path, cap) {
            Ok(bytes) => bytes,
            Err(FormatError::ResourceTooLarge) => {
                audit.scan_truncated = true;
                if budget < file_limit {
                    audit.skipped_due_to_byte_limit =
                        audit.skipped_due_to_byte_limit.saturating_add(1);
                } else {
                    audit.skipped_due_to_file_size_limit =
                        audit.skipped_due_to_file_size_limit.saturating_add(1);
                }
                record_skipped(&mut audit, &path);
                continue;
            }
            Err(_) => {
                audit.scan_truncated = true;
                audit.skipped_due_to_read_error =
                    audit.skipped_due_to_read_error.saturating_add(1);
                record_skipped(&mut audit, &path);
                continue;
            }
        };
        budget = budget.saturating_sub(bytes.len());
        audit.scanned_bytes = audit.scanned_bytes.saturating_add(bytes.len());
        let text = String::from_utf8_lossy(&bytes);
        if is_document {
            let mut facts = DocFacts::default();
            scan_xhtml(&text, &mut audit, &mut facts);
            if parse_xml_doc(&text).is_err() {
                audit.malformed_documents = audit.malformed_documents.saturating_add(1);
            }
            if pending_links.len() < MAX_LINKS {
                for link in facts.links {
                    if pending_links.len() >= MAX_LINKS {
                        break;
                    }
                    pending_links.push((path.clone(), link));
                }
            }
            doc_ids.insert(path.clone(), facts.ids);
            audit.scanned_documents = audit.scanned_documents.saturating_add(1);
        } else {
            let lower = text.to_ascii_lowercase();
            scan_css(&lower, &mut audit);
            audit.scanned_stylesheets = audit.scanned_stylesheets.saturating_add(1);
        }
    }
    for (base, href) in &pending_links {
        check_document_link(source, &doc_ids, base, href, &mut audit);
    }
    audit
}

#[derive(Default)]
struct DocFacts {
    ids: HashSet<String>,
    links: Vec<String>,
}

fn nav_missing_toc(source: &mut EpubSource, limits: &Limits) -> bool {
    let nav_path = source.manifest_order.iter().find_map(|path| {
        let item = source.manifest.get(path)?;
        item.properties
            .split_whitespace()
            .any(|p| p == "nav")
            .then(|| path.clone())
    });
    let Some(path) = nav_path else { return false; };
    let Ok(bytes) = source.archive.read_capped(&path, limits.xhtml_bytes_max) else {
        return true;
    };
    let text = String::from_utf8_lossy(&bytes);
    let Ok(doc) = parse_xml_doc(&text) else { return true; };
    doc.descendants()
        .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("nav"))
        .any(|n| {
            n.attributes().any(|a| {
                let name = a.name();
                (name.eq_ignore_ascii_case("type") || name.eq_ignore_ascii_case("epub:type"))
                    && a.value().split_whitespace().any(|t| t.eq_ignore_ascii_case("toc"))
            })
        })
        == false
}

fn check_document_link(
    source: &EpubSource,
    doc_ids: &HashMap<String, HashSet<String>>,
    base: &str,
    href: &str,
    audit: &mut EpubAudit,
) {
    let href = href.trim();
    if href.is_empty() {
        return;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("//") || is_forbidden_scheme(href) || lower.starts_with("mailto:") {
        return;
    }
    let (path_raw, frag) = split_href(href);
    let decoded_frag = frag
        .and_then(|f| percent_decode_str(f).decode_utf8().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if path_raw.is_empty() {
        if let Some(frag) = decoded_frag {
            if let Some(ids) = doc_ids.get(base) {
                if !ids.contains(&frag) {
                    audit.broken_fragments = audit.broken_fragments.saturating_add(1);
                }
            }
        }
        return;
    }
    let Ok(decoded) = percent_decode_str(path_raw).decode_utf8() else {
        audit.broken_resource_links = audit.broken_resource_links.saturating_add(1);
        return;
    };
    let Some(target) = resolve_relative(base, &decoded) else {
        audit.broken_resource_links = audit.broken_resource_links.saturating_add(1);
        return;
    };
    if !source.archive.has_entry(&target) {
        audit.broken_resource_links = audit.broken_resource_links.saturating_add(1);
        return;
    }
    if let Some(frag) = decoded_frag {
        if let Some(ids) = doc_ids.get(&target) {
            if !ids.contains(&frag) {
                audit.broken_fragments = audit.broken_fragments.saturating_add(1);
            }
        }
    }
}

fn record_skipped(audit: &mut EpubAudit, path: &str) {
    if audit.skipped_paths.len() < MAX_SKIPPED_PATH_SAMPLES {
        audit.skipped_paths.push(path.to_string());
    }
}

/// Count packaged content files that are not declared in the manifest. Container
/// bookkeeping (mimetype, META-INF/*, the OPF itself) is exempt (OPF_003).
fn count_undeclared_content_files(source: &EpubSource) -> usize {
    source
        .archive
        .names
        .iter()
        .filter(|name| {
            if name.as_str() == "mimetype" || name.starts_with("META-INF/") {
                return false;
            }
            if name.to_ascii_lowercase().ends_with(".opf") {
                return false;
            }
            !source.manifest.contains_key(name.as_str())
        })
        .count()
}

fn is_epub3_version(version: &str) -> bool {
    let trimmed = version.trim();
    let major = trimmed
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()
        .unwrap_or("")
        .split('.')
        .next()
        .unwrap_or("");
    major.parse::<u32>().map(|n| n >= 3).unwrap_or(false)
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0c)
}

fn is_removed_element(tag: &str) -> bool {
    matches!(
        tag,
        "iframe"
            | "object"
            | "embed"
            | "form"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "option"
            | "optgroup"
            | "template"
            | "noscript"
            | "base"
            | "audio"
            | "video"
            | "canvas"
            | "source"
            | "track"
            | "frame"
            | "frameset"
            | "applet"
            | "portal"
            | "param"
            | "area"
            | "map"
    )
}

fn is_legacy_attr(attr: &str) -> bool {
    matches!(
        attr,
        "align"
            | "bgcolor"
            | "valign"
            | "cellpadding"
            | "cellspacing"
            | "border"
            | "hspace"
            | "vspace"
            | "background"
            | "nowrap"
            | "face"
            | "size"
            | "color"
            | "frameborder"
            | "longdesc"
            | "profile"
            | "target"
            | "clear"
            | "compact"
            | "bordercolor"
            | "background-color"
    )
}

fn scan_xhtml(text: &str, audit: &mut EpubAudit, facts: &mut DocFacts) {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    while pos < len {
        let Some(rel) = lower[pos..].find('<') else { break; };
        let lt = pos + rel;
        if lower[lt..].starts_with("<!--") {
            if let Some(end) = lower[lt + 4..].find("-->") {
                pos = lt + 4 + end + 3;
                continue;
            }
            break;
        }
        if lower[lt..].starts_with("<![CDATA[") {
            if let Some(end) = lower[lt + 9..].find("]]>") {
                pos = lt + 9 + end + 3;
                continue;
            }
            break;
        }
        if lower[lt..].starts_with("<!") || lower[lt..].starts_with("<?") || lower[lt..].starts_with("</") {
            if let Some(end) = lower[lt..].find('>') {
                pos = lt + end + 1;
                continue;
            }
            break;
        }
        let Some(end) = find_tag_end(bytes, lt + 1) else { break; };
        let mut k = lt + 1;
        let name_start = k;
        while k < end && !is_ws(bytes[k]) && bytes[k] != b'/' && bytes[k] != b'>' {
            k += 1;
        }
        let tag = &lower[name_start..k];
        let attr_start = k;

        if tag == "script" {
            audit.scripts = audit.scripts.saturating_add(1);
        } else if tag == "style" {
            audit.inline_styles = audit.inline_styles.saturating_add(1);
        } else if is_removed_element(tag) {
            audit.removed_elements = audit.removed_elements.saturating_add(1);
        }

        if tag == "script" {
            if let Some(close) = lower[end + 1..].find("</script") {
                pos = end + 1 + close;
            } else {
                pos = end + 1;
            }
            continue;
        }
        if tag == "style" {
            if let Some(close) = lower[end + 1..].find("</style") {
                scan_css(&lower[end + 1..end + 1 + close], audit);
                pos = end + 1 + close;
            } else {
                pos = end + 1;
            }
            continue;
        }

        let mut has_alt = false;
        let mut img_src: Option<&str> = None;
        let mut img_alt: Option<&str> = None;
        let mut a = attr_start;
        while a < end {
            while a < end && (is_ws(bytes[a]) || bytes[a] == b'/') {
                a += 1;
            }
            if a >= end {
                break;
            }
            let ns = a;
            while a < end && !is_ws(bytes[a]) && bytes[a] != b'=' && bytes[a] != b'>' && bytes[a] != b'/' {
                a += 1;
            }
            if a == ns {
                a += 1;
                continue;
            }
            let attr = &lower[ns..a];
            while a < end && is_ws(bytes[a]) {
                a += 1;
            }
            let mut value: Option<&str> = None;
            let mut orig_value: Option<&str> = None;
            if a < end && bytes[a] == b'=' {
                a += 1;
                while a < end && is_ws(bytes[a]) {
                    a += 1;
                }
                if a < end && (bytes[a] == b'"' || bytes[a] == b'\'') {
                    let quote = bytes[a];
                    a += 1;
                    let vs = a;
                    while a < end && bytes[a] != quote {
                        a += 1;
                    }
                    value = Some(&lower[vs..a]);
                    orig_value = Some(&text[vs..a]);
                    if a < end {
                        a += 1;
                    }
                } else {
                    let vs = a;
                    while a < end && !is_ws(bytes[a]) && bytes[a] != b'>' {
                        a += 1;
                    }
                    value = Some(&lower[vs..a]);
                    orig_value = Some(&text[vs..a]);
                }
            }

            if let Some(orig) = orig_value {
                let orig = orig.trim();
                if (attr == "id" || (tag == "a" && attr == "name"))
                    && !orig.is_empty()
                    && orig.len() <= 512
                    && facts.ids.len() < 10_000
                {
                    if !facts.ids.insert(orig.to_string()) {
                        audit.duplicate_document_ids =
                            audit.duplicate_document_ids.saturating_add(1);
                    }
                }
                if matches!(attr, "href" | "src" | "xlink:href" | "poster" | "data")
                    && !orig.is_empty()
                    && facts.links.len() < 10_000
                {
                    facts.links.push(orig.to_string());
                }
            }

            if attr.starts_with("on") && attr.len() > 2 {
                audit.inline_events = audit.inline_events.saturating_add(1);
            } else if attr == "style" {
                audit.inline_styles = audit.inline_styles.saturating_add(1);
                if let Some(value) = value {
                    scan_css(value, audit);
                }
            } else if is_legacy_attr(attr) || (attr == "name" && tag == "a") {
                audit.legacy_attrs = audit.legacy_attrs.saturating_add(1);
            }

            if let Some(value) = value {
                let value = value.trim();
                if tag == "img" && attr == "alt" {
                    has_alt = true;
                    img_alt = orig_value;
                }
                if tag == "img" && attr == "src" {
                    img_src = orig_value;
                }
                if matches!(attr, "href" | "src" | "xlink:href" | "poster" | "data" | "srcset") {
                    if attr == "href" && value.is_empty() {
                        audit.empty_hrefs = audit.empty_hrefs.saturating_add(1);
                    }
                    let path_part = value.split_once('#').map(|(p, _)| p).unwrap_or(value);
                    let remote = path_part.starts_with("http://")
                        || path_part.starts_with("https://")
                        || path_part.starts_with("//");
                    if !remote && path_part.contains('?') {
                        audit.query_hrefs = audit.query_hrefs.saturating_add(1);
                    }
                }
                if matches!(attr, "src" | "href" | "xlink:href" | "poster" | "data" | "srcset")
                    && !(tag == "a" && attr == "href")
                    && (value.starts_with("http://")
                        || value.starts_with("https://")
                        || value.starts_with("//"))
                {
                    audit.remote_resource_refs = audit.remote_resource_refs.saturating_add(1);
                    if value.starts_with("http://") || value.starts_with("//") {
                        audit.non_https_remotes = audit.non_https_remotes.saturating_add(1);
                    }
                }
            }
        }
        if tag == "img" {
            if !has_alt {
                audit.imgs_missing_alt = audit.imgs_missing_alt.saturating_add(1);
            }
            if let (Some(src), Some(alt)) = (img_src, img_alt) {
                if crate::math_convert::is_legacy_math_raster_src(src)
                    && uly_core::is_math_image_alt(&crate::math_convert::decode_latex_alt(alt))
                {
                    audit.legacy_raster_math_images =
                        audit.legacy_raster_math_images.saturating_add(1);
                }
            }
        }
        pos = end + 1;
    }
}

fn find_tag_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

fn scan_css(lower: &str, audit: &mut EpubAudit) {
    audit.css_imports = audit.css_imports.saturating_add(count_token(lower, "@import"));
    audit.css_remote_refs = audit
        .css_remote_refs
        .saturating_add(count_token(lower, "http://"))
        .saturating_add(count_token(lower, "https://"))
        .saturating_add(count_token(lower, "url(//"))
        .saturating_add(count_token(lower, "url('//"))
        .saturating_add(count_token(lower, "url(\"//"));
    audit.css_legacy_prefixes = audit
        .css_legacy_prefixes
        .saturating_add(count_token(lower, "-webkit-"))
        .saturating_add(count_token(lower, "-moz-"))
        .saturating_add(count_token(lower, "-ms-"))
        .saturating_add(count_token(lower, "-o-"));
    audit.css_local_fonts = audit.css_local_fonts.saturating_add(count_token(lower, "local("));
    audit.unsafe_css = audit
        .unsafe_css
        .saturating_add(count_token(lower, "expression("))
        .saturating_add(count_token(lower, "javascript:"))
        .saturating_add(count_token(lower, "vbscript:"));
    // CSS_001 / CSS_002: EPUB stylesheets must not override text direction,
    // and empty url() references are meaningless and flagged by EPUBCheck.
    audit.css_forbidden_props = audit
        .css_forbidden_props
        .saturating_add(count_declaration(lower, "direction"))
        .saturating_add(count_declaration(lower, "unicode-bidi"));
    audit.css_empty_urls = audit.css_empty_urls.saturating_add(count_empty_urls(lower));
}

fn count_declaration(lower: &str, property: &str) -> usize {
    let mut count = 0usize;
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(property) {
        let at = from + rel;
        let before_ok = at == 0 || {
            let b = lower.as_bytes()[at - 1];
            !b.is_ascii_alphanumeric() && b != b'-' && b != b'_'
        };
        let after_ok = lower[at + property.len()..].trim_start().starts_with(':');
        if before_ok && after_ok {
            count = count.saturating_add(1);
        }
        from = at + property.len();
    }
    count
}

fn count_empty_urls(lower: &str) -> usize {
    let mut count = 0usize;
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("url(") {
        let after = from + rel + 4;
        let Some(close) = lower[after..].find(')') else { break; };
        let inner = lower[after..after + close]
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim();
        if inner.is_empty() {
            count = count.saturating_add(1);
        }
        from = after + close + 1;
    }
    count
}

fn count_token(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.match_indices(needle).count()
}
