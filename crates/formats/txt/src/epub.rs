//! Minimal, canonical EPUB 3 writer for TXT books.
//!
//! Each TXT section (which is a chapter or a chunk of a long chapter) becomes
//! one XHTML5 document. The navigation document is generated from the current
//! TOC plan, so saving after changing TOC rules uses the new structure.

use uly_core::*;
use std::io::{Cursor, Seek, Write};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const BOOK_CSS: &str = r#"html, body { margin: 0; padding: 0; }
body { font-family: serif; line-height: 1.8; margin: 0 5%; }
h1, h2 { line-height: 1.4; margin: 1.2em 0 0.8em; font-weight: normal; }
p { margin: 0.6em 0; text-indent: 2em; }
.txt-chapter-title { text-indent: 0; text-align: center; }
nav ol { list-style: none; padding-left: 1.2em; }
nav > ol { padding-left: 0; }
"#;

pub(super) fn build_txt_epub3(
    info: &PublicationInfo,
    text: &str,
    file_name: &str,
    chunks: &[(usize, usize)],
    section_headings: &[Option<String>],
    limits: &Limits,
) -> Result<Vec<u8>, FormatError> {
    let cursor = write_txt_epub3_archive(
        info,
        text,
        file_name,
        chunks,
        section_headings,
        limits,
        Cursor::new(Vec::new()),
    )?;
    let bytes = cursor.into_inner();
    if bytes.len() as u64 > limits.archive_bytes_max {
        return Err(FormatError::ResourceTooLarge);
    }
    Ok(bytes)
}

pub(super) fn build_txt_epub3_to_file(
    info: &PublicationInfo,
    text: &str,
    file_name: &str,
    chunks: &[(usize, usize)],
    section_headings: &[Option<String>],
    limits: &Limits,
    path: &std::path::Path,
) -> Result<(), FormatError> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => std::path::Path::new("."),
    };
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("output.epub");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{name}.tmp-{}-{stamp}", std::process::id()));
    match write_txt_epub3_file_attempt(info, text, file_name, chunks, section_headings, limits, &tmp) {
        Ok(()) => {
            if std::fs::rename(&tmp, path).is_ok() {
                return Ok(());
            }
            let _ = std::fs::remove_file(&tmp);
        }
        Err(FormatError::Io(_)) => {
            let _ = std::fs::remove_file(&tmp);
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
    }
    match write_txt_epub3_file_attempt(info, text, file_name, chunks, section_headings, limits, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(path);
            Err(err)
        }
    }
}

fn write_txt_epub3_file_attempt(
    info: &PublicationInfo,
    text: &str,
    file_name: &str,
    chunks: &[(usize, usize)],
    section_headings: &[Option<String>],
    limits: &Limits,
    path: &std::path::Path,
) -> Result<(), FormatError> {
    let file = std::fs::File::create(path).map_err(FormatError::Io)?;
    let file = write_txt_epub3_archive(
        info,
        text,
        file_name,
        chunks,
        section_headings,
        limits,
        file,
    )?;
    let len = file.metadata().map_err(FormatError::Io)?.len();
    if len > limits.archive_bytes_max as u64 {
        drop(file);
        return Err(FormatError::ResourceTooLarge);
    }
    file.sync_all().map_err(FormatError::Io)?;
    drop(file);
    Ok(())
}

fn write_txt_epub3_archive<W: Write + Seek>(
    info: &PublicationInfo,
    text: &str,
    file_name: &str,
    chunks: &[(usize, usize)],
    section_headings: &[Option<String>],
    limits: &Limits,
    sink: W,
) -> Result<W, FormatError> {
    let language = info
        .language
        .as_deref()
        .and_then(valid_lang)
        .unwrap_or_else(|| "zh-Hans".to_string());

    let title = if info.title.trim().is_empty() {
        file_name.trim().to_string()
    } else {
        info.title.trim().to_string()
    };
    let title = if title.is_empty() {
        "Untitled".to_string()
    } else {
        title
    };

    let identifier = info
        .identifier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let hash = fnv_identifier(&title, &info.authors, &language, file_name, text.len());
            uuid_identifier_from_hash(hash)
        });

    let nav = build_nav(info, &title, &language, chunk_count(chunks.len()), chunks.len());
    let opf = build_opf(
        &title,
        &language,
        &identifier,
        &info.authors,
        chunks.len(),
    );

    let container = r#"<?xml version="1.0" encoding="utf-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="EPUB/package.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>
"#;

    let mut writer = ZipWriter::new(sink);
    let mut written: u64 = 0;
    // mimetype MUST be the first entry and stored uncompressed.
    write_zip_entry(&mut writer, "mimetype", b"application/epub+zip", CompressionMethod::Stored, &mut written, limits)?;
    write_zip_entry(&mut writer, "META-INF/container.xml", container.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
    write_zip_entry(&mut writer, "EPUB/package.opf", opf.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
    write_zip_entry(&mut writer, "EPUB/nav.xhtml", nav.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
    write_zip_entry(&mut writer, "EPUB/styles/book.css", BOOK_CSS.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
    for (idx, &(start, end)) in chunks.iter().enumerate() {
        let start = start.min(text.len());
        let end = end.min(text.len()).max(start);
        let heading = section_headings.get(idx).and_then(|h| h.as_deref());
        let doc = build_chapter_xhtml(&title, &language, &text[start..end], heading, idx + 1);
        if doc.len() > limits.xhtml_bytes_max {
            return Err(FormatError::ResourceTooLarge);
        }
        write_zip_entry(&mut writer, &chapter_path(idx), doc.as_bytes(), CompressionMethod::Deflated, &mut written, limits)?;
    }
    let finished = writer.finish().map_err(map_zip_error)?;
    Ok(finished)
}

fn write_zip_entry<W: Write + Seek>(
    writer: &mut ZipWriter<W>,
    name: &str,
    data: &[u8],
    method: CompressionMethod,
    written: &mut u64,
    limits: &Limits,
) -> Result<(), FormatError> {
    *written = written.saturating_add(data.len() as u64);
    if *written > limits.archive_total_uncompressed_max {
        return Err(FormatError::ResourceTooLarge);
    }
    let opts = SimpleFileOptions::default().compression_method(method);
    writer.start_file(name, opts).map_err(map_zip_error)?;
    writer.write_all(data)?;
    Ok(())
}

fn chunk_count(n: usize) -> usize {
    n
}

fn chapter_file(idx: usize) -> String {
    format!("text/chapter-{:03}.xhtml", idx + 1)
}

fn chapter_path(idx: usize) -> String {
    format!("EPUB/{}", chapter_file(idx))
}

fn escape_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        let c = sanitize_xml_char(c);
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\u{FFFD}' => {}
            _ => out.push(c),
        }
    }
    out
}

fn escape_attr(raw: &str) -> String {
    escape_text(raw)
}

fn sanitize_xml_char(c: char) -> char {
    let code = c as u32;
    if code == 0x9 || code == 0xA || code == 0xD
        || (0x20..=0xD7FF).contains(&code)
        || (0xE000..=0xFFFD).contains(&code)
        || (0x10000..=0x10FFFF).contains(&code)
    {
        c
    } else {
        '\u{FFFD}'
    }
}

/// Render plain text as XHTML paragraphs, mirroring the reader's rendering:
/// blank lines separate paragraphs, single newlines become `<br/>`, and the
/// first non-empty line is skipped when it duplicates the chapter heading.
fn render_paragraphs(body: &str, heading: Option<&str>) -> String {
    let mut lines: Vec<&str> = body.split('\n').map(|line| line.trim_end_matches('\r')).collect();
    let mut idx = 0;
    if let Some(heading) = heading {
        let target = heading.trim();
        loop {
            while idx < lines.len() && lines[idx].trim().is_empty() {
                idx += 1;
            }
            if idx < lines.len() && lines[idx].trim() == target {
                idx += 1;
            } else {
                break;
            }
        }
    }

    let mut out = String::new();
    let mut para: Vec<&str> = Vec::new();
    let flush = |para: &mut Vec<&str>, out: &mut String| {
        if para.is_empty() {
            return;
        }
        out.push_str("<p>");
        for (i, line) in para.iter().enumerate() {
            if i > 0 {
                out.push_str("<br/>");
            }
            out.push_str(&escape_text(&strip_control_chars(line)));
        }
        out.push_str("</p>\n");
        para.clear();
    };

    for line in lines.drain(idx..) {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.trim().is_empty() {
            flush(&mut para, &mut out);
        } else {
            para.push(trimmed);
        }
    }
    flush(&mut para, &mut out);
    out
}

fn strip_control_chars(raw: &str) -> String {
    raw.chars()
        .filter(|c| {
            let code = *c as u32;
            code == 0x9
                || code == 0xA
                || code == 0xD
                || (0x20..=0xD7FF).contains(&code)
                || (0xE000..=0xFFFD).contains(&code)
                || (0x10000..=0x10FFFF).contains(&code)
        })
        .collect()
}

fn build_chapter_xhtml(
    book_title: &str,
    language: &str,
    body: &str,
    heading: Option<&str>,
    number: usize,
) -> String {
    let doc_title = heading
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(book_title);
    let mut html = String::new();
    html.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    html.push_str("<!DOCTYPE html>\n");
    html.push_str(&format!(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{}\" lang=\"{}\">\n",
        escape_attr(language),
        escape_attr(language)
    ));
    html.push_str("<head>\n");
    html.push_str("  <meta charset=\"utf-8\"/>\n");
    html.push_str(&format!("  <title>{}</title>\n", escape_text(doc_title)));
    html.push_str("  <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/book.css\"/>\n");
    html.push_str("</head>\n");
    html.push_str("<body>\n");
    html.push_str(&format!(
        "  <section epub:type=\"chapter\" id=\"chapter-{number}\">\n"
    ));
    if let Some(heading) = heading {
        let heading = heading.trim();
        if !heading.is_empty() {
            html.push_str(&format!(
                "    <h2 class=\"txt-chapter-title\">{}</h2>\n",
                escape_text(heading)
            ));
        }
    }
    let paragraphs = render_paragraphs(body, heading);
    for line in paragraphs.lines() {
        if !line.trim().is_empty() {
            html.push_str("    ");
            html.push_str(line);
            html.push('\n');
        }
    }
    html.push_str("  </section>\n");
    html.push_str("</body>\n");
    html.push_str("</html>\n");
    html
}

struct NavEntry {
    depth: usize,
    title: String,
    href: String,
}

struct NavNode {
    title: String,
    href: String,
    children: Vec<usize>,
}

fn nav_labels(language: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    let lower = language.to_ascii_lowercase();
    if lower.starts_with("zh") {
        ("目录", "导航", "正文", "章节")
    } else if lower.starts_with("ja") {
        ("目次", "ナビゲーション", "本文", "章")
    } else if lower.starts_with("ko") {
        ("목차", "안내", "본문", "장")
    } else {
        ("Contents", "Navigation", "Body", "Chapter")
    }
}

fn build_nav(info: &PublicationInfo, _book_title: &str, language: &str, _count: usize, sections: usize) -> String {
    let (contents_label, nav_label, body_label, chapter_label) = nav_labels(language);
    let mut entries: Vec<NavEntry> = Vec::new();
    let mut prev_depth = 0usize;
    for (i, item) in info.toc.iter().enumerate() {
        let section = item.section.0 as usize;
        if section >= sections {
            continue;
        }
        let raw_depth = item.depth as usize;
        let depth = if entries.is_empty() {
            0
        } else {
            raw_depth.min(prev_depth + 1)
        };
        prev_depth = depth;
        let mut href = chapter_file(section);
        if let Some(fragment) = item.fragment.as_deref().filter(|f| !f.trim().is_empty()) {
            href.push('#');
            href.push_str(fragment.trim());
        }
        entries.push(NavEntry {
            depth,
            title: if item.title.trim().is_empty() {
                format!("{} {}", chapter_label, i + 1)
            } else {
                item.title.trim().to_string()
            },
            href,
        });
    }

    if entries.is_empty() && sections > 0 {
        entries.push(NavEntry {
            depth: 0,
            title: body_label.to_string(),
            href: chapter_file(0),
        });
    }

    let mut nodes: Vec<NavNode> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for entry in &entries {
        let depth = entry.depth.min(stack.len());
        stack.truncate(depth);
        let idx = nodes.len();
        nodes.push(NavNode {
            title: entry.title.clone(),
            href: entry.href.clone(),
            children: Vec::new(),
        });
        if let Some(&parent) = stack.last() {
            nodes[parent].children.push(idx);
        } else {
            roots.push(idx);
        }
        stack.push(idx);
    }

    let mut toc_html = String::new();
    toc_html.push_str("<ol>\n");
    for &root in &roots {
        render_nav_node(&nodes, root, &mut toc_html);
    }
    toc_html.push_str("</ol>\n");

    let first_href = if sections > 0 { chapter_file(0) } else { "nav.xhtml".to_string() };

    let mut html = String::new();
    html.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    html.push_str("<!DOCTYPE html>\n");
    html.push_str(&format!(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{}\" lang=\"{}\">\n",
        escape_attr(language),
        escape_attr(language)
    ));
    html.push_str("<head>\n");
    html.push_str("  <meta charset=\"utf-8\"/>\n");
    html.push_str(&format!("  <title>{}</title>\n", escape_text(contents_label)));
    html.push_str("  <link rel=\"stylesheet\" type=\"text/css\" href=\"styles/book.css\"/>\n");
    html.push_str("</head>\n");
    html.push_str("<body>\n");
    html.push_str("  <nav epub:type=\"toc\" id=\"toc\">\n");
    html.push_str(&format!("    <h1>{}</h1>\n", escape_text(contents_label)));
    for line in toc_html.lines() {
        html.push_str("    ");
        html.push_str(line);
        html.push('\n');
    }
    html.push_str("  </nav>\n");
    html.push_str(&format!(
        "  <nav epub:type=\"landmarks\" aria-label=\"{}\" hidden=\"hidden\">\n",
        escape_attr(nav_label)
    ));
    html.push_str("    <ol>\n");
    html.push_str(&format!(
        "      <li><a epub:type=\"toc\" href=\"nav.xhtml#toc\">{}</a></li>\n",
        escape_text(contents_label)
    ));
    html.push_str(&format!(
        "      <li><a epub:type=\"bodymatter\" href=\"{}\">{}</a></li>\n",
        escape_attr(&first_href),
        escape_text(body_label)
    ));
    html.push_str("    </ol>\n");
    html.push_str("  </nav>\n");
    html.push_str("</body>\n");
    html.push_str("</html>\n");
    html
}

fn render_nav_node(nodes: &[NavNode], idx: usize, out: &mut String) {
    let node = &nodes[idx];
    out.push_str("<li><a href=\"");
    out.push_str(&escape_attr(&node.href));
    out.push_str("\">");
    out.push_str(&escape_text(&node.title));
    out.push_str("</a>");
    if !node.children.is_empty() {
        out.push_str("\n<ol>\n");
        for &child in &node.children {
            render_nav_node(nodes, child, out);
        }
        out.push_str("</ol>\n");
    }
    out.push_str("</li>\n");
}

fn build_opf(
    title: &str,
    language: &str,
    identifier: &str,
    authors: &[String],
    sections: usize,
) -> String {
    let mut opf = String::new();
    opf.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    opf.push_str(&format!(
        "<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"pub-id\" xml:lang=\"{}\">\n",
        escape_attr(language)
    ));
    opf.push_str("  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n");
    opf.push_str(&format!(
        "    <dc:identifier id=\"pub-id\">{}</dc:identifier>\n",
        escape_text(identifier)
    ));
    opf.push_str(&format!("    <dc:title>{}</dc:title>\n", escape_text(title)));
    opf.push_str(&format!(
        "    <dc:language>{}</dc:language>\n",
        escape_text(language)
    ));
    for author in authors {
        let author = author.trim();
        if !author.is_empty() {
            opf.push_str(&format!(
                "    <dc:creator>{}</dc:creator>\n",
                escape_text(author)
            ));
        }
    }
    opf.push_str(&format!(
        "    <meta property=\"dcterms:modified\">{}</meta>\n",
        utc_timestamp_now()
    ));
    opf.push_str("  </metadata>\n");
    opf.push_str("  <manifest>\n");
    opf.push_str("    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n");
    opf.push_str("    <item id=\"style-1\" href=\"styles/book.css\" media-type=\"text/css\"/>\n");
    for idx in 0..sections {
        opf.push_str(&format!(
            "    <item id=\"chapter-{}\" href=\"{}\" media-type=\"application/xhtml+xml\"/>\n",
            idx + 1,
            chapter_file(idx)
        ));
    }
    opf.push_str("  </manifest>\n");
    opf.push_str("  <spine>\n");
    for idx in 0..sections {
        opf.push_str(&format!("    <itemref idref=\"chapter-{}\"/>\n", idx + 1));
    }
    opf.push_str("  </spine>\n");
    opf.push_str("</package>\n");
    opf
}

fn valid_lang(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn fnv_identifier(
    title: &str,
    authors: &[String],
    language: &str,
    file_name: &str,
    text_len: usize,
) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    let update = |hash: &mut u64, bytes: &[u8]| {
        for byte in bytes {
            *hash ^= *byte as u64;
            *hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    update(&mut hash, title.as_bytes());
    update(&mut hash, b"|");
    for author in authors {
        update(&mut hash, author.as_bytes());
        update(&mut hash, b"|");
    }
    update(&mut hash, language.as_bytes());
    update(&mut hash, b"|");
    update(&mut hash, file_name.as_bytes());
    update(&mut hash, text_len.to_string().as_bytes());
    hash
}

fn uuid_identifier_from_hash(hash: u64) -> String {
    let hex = format!("{hash:016x}");
    let variant = ((hash >> 48) as u16 & 0x3fff) | 0x8000;
    let node = (hash ^ 0x9e37_79b9_7f4a_7c15) & 0xffff_ffff_ffff;
    format!(
        "urn:uuid:{}-{}-5{:03x}-{:04x}-{:012x}",
        &hex[0..8],
        &hex[8..12],
        (hash >> 12) & 0x0fff,
        variant,
        node
    )
}

fn utc_timestamp_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn map_zip_error(e: zip::result::ZipError) -> FormatError {
    match e {
        zip::result::ZipError::InvalidPassword => FormatError::Encrypted,
        zip::result::ZipError::FileNotFound => FormatError::NotFound,
        zip::result::ZipError::UnsupportedArchive(msg) => {
            if msg == zip::result::ZipError::PASSWORD_REQUIRED {
                FormatError::Encrypted
            } else {
                FormatError::InvalidArchive(msg.into())
            }
        }
        other => FormatError::InvalidArchive(other.to_string()),
    }
}
