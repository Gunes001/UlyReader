//! Pure-string MathML normalization shared by the reader content pipeline and
//! the EPUB3 save pipeline.

#[derive(Debug, Clone, PartialEq)]
struct Attr {
    name: String,
    value: String,
    value_start: usize,
    value_end: usize,
    has_value: bool,
}

#[derive(Debug, Clone, Default)]
struct TagAttrs {
    attrs: Vec<Attr>,
    insert_pos: usize,
    self_closing: bool,
}

impl TagAttrs {
    fn get(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .map(|a| a.value.as_str())
    }

    fn get_attr(&self, name: &str) -> Option<&Attr> {
        self.attrs
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone)]
struct PendingCell {
    inner_start: usize,
    attrs: TagAttrs,
    has_nested: bool,
}

#[derive(Debug, Clone)]
struct Cell {
    inner_start: usize,
    inner_end: usize,
    attrs: TagAttrs,
    has_nested: bool,
}

#[derive(Debug, Clone)]
struct Row {
    labeled: bool,
    attrs: TagAttrs,
    cells: Vec<Cell>,
}

#[derive(Debug, Clone)]
struct RowBuilder {
    labeled: bool,
    attrs: TagAttrs,
    cells: Vec<Cell>,
}

impl RowBuilder {
    fn finish(self) -> Row {
        Row {
            labeled: self.labeled,
            attrs: self.attrs,
            cells: self.cells,
        }
    }
}

#[derive(Debug, Clone)]
struct Table {
    attrs: TagAttrs,
    rows: Vec<Row>,
}

#[derive(Debug, Clone)]
struct TableBuilder {
    attrs: TagAttrs,
    rows: Vec<Row>,
    current_row: Option<RowBuilder>,
    open_cell: Option<PendingCell>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Edit {
    start: usize,
    end: usize,
    replacement: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellKind {
    Empty,
    Numeric,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alignment {
    Left,
    Center,
    Right,
    Other,
}

/// Normalize MathML tables so numeric columns line up by their last digit.
///
/// For every `<mtable>`, columns whose non-empty cells are all numeric literals
/// (optionally signed, decimal, fraction, percentage, or scientific notation)
/// are switched from the default/`center` alignment to `right` alignment when
/// the effective alignment comes from `mtd`, `mtr`, or `mtable` (in that order
/// of precedence). Explicit `left`/`right` alignment is preserved, as are
/// symbolic/text columns. A leading ASCII hyphen in a numeric table cell is
/// normalized to the mathematical minus sign U+2212.
///
/// This is a lossless, tag-preserving string pass: existing markup and
/// attributes stay untouched except for the minimal alignment/minus edits.
pub fn normalize_mathml_tables(html: &str) -> String {
    if !html.to_ascii_lowercase().contains("<mtable") {
        return html.to_string();
    }
    let tables = collect_tables(html);
    if tables.is_empty() {
        return html.to_string();
    }
    let mut edits: Vec<Edit> = Vec::new();
    for table in &tables {
        process_table(html, table, &mut edits);
    }
    if edits.is_empty() {
        return html.to_string();
    }
    apply_edits(html, edits)
}

fn collect_tables(html: &str) -> Vec<Table> {
    let bytes = html.as_bytes();
    let mut frames: Vec<TableBuilder> = Vec::new();
    let mut finished: Vec<Table> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = html[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        if html[i..].starts_with("<!--") {
            i = html[i + 4..]
                .find("-->")
                .map(|p| i + 4 + p + 3)
                .unwrap_or(html.len());
            continue;
        }
        if html[i..].starts_with("<![CDATA[") {
            i = html[i + 9..]
                .find("]]>")
                .map(|p| i + 9 + p + 3)
                .unwrap_or(html.len());
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            i = find_tag_end(html, i).unwrap_or(html.len());
            continue;
        }
        let start = i;
        let Some(end) = find_tag_end(html, start) else {
            break;
        };
        let raw = &html[start..end];
        if raw.starts_with("</") {
            let name = parse_tag_name(&raw[2..]);
            match name.as_str() {
                "mtable" => {
                    if let Some(mut frame) = frames.pop() {
                        finish_pending_cell(&mut frame, start);
                        finish_pending_row(&mut frame);
                        finished.push(Table {
                            attrs: frame.attrs,
                            rows: frame.rows,
                        });
                    }
                }
                "mtd" => {
                    if let Some(frame) = frames.last_mut() {
                        finish_pending_cell(frame, start);
                    }
                }
                "mtr" | "mlabeledtr" => {
                    if let Some(frame) = frames.last_mut() {
                        finish_pending_cell(frame, start);
                        finish_pending_row(frame);
                    }
                }
                _ => {}
            }
            i = end;
            continue;
        }

        let (name, attrs) = parse_open_tag(raw, start);
        if name == "mtable" {
            if !attrs.self_closing {
                if let Some(parent) = frames.last_mut() {
                    if let Some(cell) = parent.open_cell.as_mut() {
                        cell.has_nested = true;
                    }
                }
                frames.push(TableBuilder {
                    attrs,
                    rows: Vec::new(),
                    current_row: None,
                    open_cell: None,
                });
            }
        } else if let Some(frame) = frames.last_mut() {
            if name == "mtr" || name == "mlabeledtr" {
                finish_pending_cell(frame, start);
                finish_pending_row(frame);
                if !attrs.self_closing {
                    frame.current_row = Some(RowBuilder {
                        labeled: name == "mlabeledtr",
                        attrs,
                        cells: Vec::new(),
                    });
                }
            } else if name == "mtd" {
                finish_pending_cell(frame, start);
                if frame.current_row.is_none() {
                    frame.current_row = Some(RowBuilder {
                        labeled: false,
                        attrs: TagAttrs::default(),
                        cells: Vec::new(),
                    });
                }
                if attrs.self_closing {
                    if let Some(row) = frame.current_row.as_mut() {
                        row.cells.push(Cell {
                            inner_start: end,
                            inner_end: end,
                            attrs,
                            has_nested: false,
                        });
                    }
                } else {
                    frame.open_cell = Some(PendingCell {
                        inner_start: end,
                        attrs,
                        has_nested: false,
                    });
                }
            }
        }
        i = end;
    }
    while let Some(mut frame) = frames.pop() {
        finish_pending_cell(&mut frame, html.len());
        finish_pending_row(&mut frame);
        finished.push(Table {
            attrs: frame.attrs,
            rows: frame.rows,
        });
    }
    finished
}

fn finish_pending_cell(frame: &mut TableBuilder, end_pos: usize) {
    let Some(p) = frame.open_cell.take() else {
        return;
    };
    if frame.current_row.is_none() {
        frame.current_row = Some(RowBuilder {
            labeled: false,
            attrs: TagAttrs::default(),
            cells: Vec::new(),
        });
    }
    let inner_end = end_pos.max(p.inner_start);
    if let Some(row) = frame.current_row.as_mut() {
        row.cells.push(Cell {
            inner_start: p.inner_start,
            inner_end,
            attrs: p.attrs,
            has_nested: p.has_nested,
        });
    }
}

fn finish_pending_row(frame: &mut TableBuilder) {
    if let Some(row) = frame.current_row.take() {
        frame.rows.push(row.finish());
    }
}

struct CellEval<'a> {
    cell: &'a Cell,
    col: usize,
    span: usize,
    kind: CellKind,
    row_align: Option<&'a str>,
}

fn process_table(html: &str, table: &Table, edits: &mut Vec<Edit>) {
    let table_align = table.attrs.get("columnalign");
    let mut evals: Vec<CellEval<'_>> = Vec::new();
    let mut max_cols = 0usize;
    for row in &table.rows {
        let row_align = row.attrs.get("columnalign");
        let mut col = 0usize;
        for (idx, cell) in row.cells.iter().enumerate() {
            if row.labeled && idx == 0 {
                continue;
            }
            let span = parse_columnspan(cell.attrs.get("columnspan"));
            let inner = html
                .get(cell.inner_start..cell.inner_end)
                .unwrap_or_default();
            let kind = classify_cell(inner, cell.has_nested);
            evals.push(CellEval {
                cell,
                col,
                span,
                kind,
                row_align,
            });
            col += span;
            max_cols = max_cols.max(col);
        }
    }
    if max_cols == 0 {
        return;
    }

    let mut col_present = vec![false; max_cols];
    let mut col_numeric = vec![true; max_cols];
    for eval in &evals {
        if eval.span == 1 {
            if eval.kind != CellKind::Empty && eval.col < max_cols {
                col_present[eval.col] = true;
                if eval.kind != CellKind::Numeric {
                    col_numeric[eval.col] = false;
                }
            }
        } else {
            let end = (eval.col + eval.span).min(max_cols);
            for c in eval.col..end {
                col_present[c] = true;
                col_numeric[c] = false;
            }
        }
    }

    for eval in &evals {
        let cell = eval.cell;
        if eval.kind == CellKind::Numeric {
            if let Some(edit) = leading_minus_edit(html, cell.inner_start, cell.inner_end) {
                edits.push(edit);
            }
        }
        if eval.kind != CellKind::Numeric || eval.span != 1 || eval.col >= max_cols {
            continue;
        }
        if !(col_present[eval.col] && col_numeric[eval.col]) {
            continue;
        }
        let effective = effective_alignment(
            cell.attrs.get("columnalign"),
            eval.row_align,
            table_align,
            eval.col,
        );
        if effective != Alignment::Center {
            continue;
        }
        if let Some(attr) = cell.attrs.get_attr("columnalign") {
            if attr.has_value {
                edits.push(Edit {
                    start: attr.value_start,
                    end: attr.value_end,
                    replacement: "right".to_string(),
                });
            }
        } else {
            edits.push(Edit {
                start: cell.attrs.insert_pos,
                end: cell.attrs.insert_pos,
                replacement: " columnalign=\"right\"".to_string(),
            });
        }
    }
}

fn effective_alignment(
    mtd: Option<&str>,
    row: Option<&str>,
    table: Option<&str>,
    col: usize,
) -> Alignment {
    if let Some(value) = mtd.and_then(first_align_value) {
        return parse_alignment(value);
    }
    if let Some(value) = row.and_then(|v| align_at(v, col)) {
        return value;
    }
    if let Some(value) = table.and_then(|v| align_at(v, col)) {
        return value;
    }
    Alignment::Center
}

fn first_align_value(value: &str) -> Option<&str> {
    value.split_whitespace().next()
}

fn align_at(value: &str, col: usize) -> Option<Alignment> {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let idx = col.min(tokens.len() - 1);
    Some(parse_alignment(tokens[idx]))
}

fn parse_alignment(value: &str) -> Alignment {
    match value.trim().to_ascii_lowercase().as_str() {
        "left" => Alignment::Left,
        "center" => Alignment::Center,
        "right" => Alignment::Right,
        _ => Alignment::Other,
    }
}

fn parse_columnspan(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(1)
}

fn classify_cell(inner: &str, has_nested: bool) -> CellKind {
    if has_nested {
        return CellKind::Other;
    }
    let lower = inner.to_ascii_lowercase();
    if contains_start_tag(&lower, "mi")
        || contains_start_tag(&lower, "mtext")
        || contains_start_tag(&lower, "ms")
    {
        return CellKind::Other;
    }
    let text = visible_text(inner);
    let compact: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{a0}')
        .collect();
    if compact.is_empty() {
        return CellKind::Empty;
    }
    if is_numeric_literal(&compact) {
        CellKind::Numeric
    } else {
        CellKind::Other
    }
}

fn contains_start_tag(lower: &str, target: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while let Some(rel) = lower[i..].find('<') {
        let pos = i + rel;
        let after = pos + 1;
        if after >= bytes.len() {
            break;
        }
        let next = bytes[after];
        if next == b'/' || next == b'!' || next == b'?' {
            i = after;
            continue;
        }
        if parse_tag_name(&lower[after..]) == target {
            return true;
        }
        i = after;
    }
    false
}

fn is_numeric_literal(s: &str) -> bool {
    let mut value = s;
    // Allow a single pair of grouping delimiters around an entry.
    if value.len() >= 2 {
        let pairs = [('(', ')'), ('[', ']')];
        for (open, close) in pairs {
            if value.starts_with(open) && value.ends_with(close) {
                value = &value[open.len_utf8()..value.len() - close.len_utf8()];
                break;
            }
        }
    }
    if value.is_empty() {
        return false;
    }
    let mut chars = value.chars();
    let first = chars.next().unwrap();
    let rest = if matches!(first, '+' | '-' | '−' | '±' | '∓') {
        chars.as_str()
    } else {
        value
    };
    is_unsigned_numeric_literal(rest)
}

fn is_unsigned_numeric_literal(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let s = s.strip_suffix('%').unwrap_or(s);
    if let Some((num, den)) = s.split_once('/') {
        return is_decimal_like(num) && is_decimal_like(den);
    }
    if let Some(pos) = s.find(|c| c == 'e' || c == 'E') {
        if pos == 0 || pos + 1 >= s.len() {
            return false;
        }
        let mantissa = &s[..pos];
        let exponent = &s[pos + 1..];
        return is_decimal_like(mantissa) && is_signed_digits(exponent);
    }
    if let Some((mantissa, rest)) = s.split_once(|c| matches!(c, '×' | '·' | '*')) {
        if let Some(exponent) = rest.strip_prefix("10") {
            return is_decimal_like(mantissa)
                && (exponent.is_empty() || is_signed_digits(exponent));
        }
        return false;
    }
    is_decimal_like(s)
}

fn is_signed_digits(s: &str) -> bool {
    let s = s
        .strip_prefix('+')
        .or_else(|| s.strip_prefix('-'))
        .or_else(|| s.strip_prefix('−'))
        .unwrap_or(s);
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

fn is_decimal_like(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut digits = 0usize;
    let mut dots = 0usize;
    for c in s.chars() {
        if c.is_ascii_digit() {
            digits += 1;
        } else if c == '.' {
            dots += 1;
            if dots > 1 {
                return false;
            }
        } else if c == ',' {
            // Thousands grouping (or decimal comma in locales that use it).
            continue;
        } else {
            return false;
        }
    }
    digits > 0
}

fn visible_text(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                i = html[i + 4..]
                    .find("-->")
                    .map(|p| i + 4 + p + 3)
                    .unwrap_or(html.len());
                continue;
            }
            if html[i..].starts_with("<![CDATA[") {
                if let Some(rel) = html[i + 9..].find("]]>") {
                    let content = &html[i + 9..i + 9 + rel];
                    out.push_str(content);
                    i = i + 9 + rel + 3;
                } else {
                    out.push_str(&html[i + 9..]);
                    i = html.len();
                }
                continue;
            }
            i = find_tag_end(html, i).unwrap_or(html.len());
            continue;
        }
        if bytes[i] == b'&' {
            if let Some((ch, consumed)) = decode_entity_at(html, i) {
                out.push(ch);
                i += consumed;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_entity_at(s: &str, amp: usize) -> Option<(char, usize)> {
    let rest = s.get(amp..)?;
    if !rest.starts_with('&') {
        return None;
    }
    let semi = rest[1..].find(';')? + 1;
    if semi > 32 {
        return None;
    }
    let ent = &rest[1..semi];
    let ch = match ent {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "minus" => '−',
        "plusmn" | "pm" => '±',
        "mp" => '∓',
        "times" => '×',
        "middot" => '·',
        _ => {
            if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)?
            } else if let Some(dec) = ent.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)?
            } else {
                return None;
            }
        }
    };
    Some((ch, semi + 1))
}

fn leading_minus_edit(html: &str, start: usize, end: usize) -> Option<Edit> {
    let slice = html.get(start..end)?;
    let bytes = slice.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if slice[i..].starts_with("<!--") {
                i = slice[i + 4..]
                    .find("-->")
                    .map(|p| i + 4 + p + 3)
                    .unwrap_or(slice.len());
                continue;
            }
            if slice[i..].starts_with("<![CDATA[") {
                i = slice[i + 9..]
                    .find("]]>")
                    .map(|p| i + 9 + p + 3)
                    .unwrap_or(slice.len());
                continue;
            }
            i = find_tag_end(slice, i)?;
            continue;
        }
        if bytes[i] == b'&' {
            if let Some((ch, consumed)) = decode_entity_at(slice, i) {
                if ch == '-' {
                    return Some(Edit {
                        start: start + i,
                        end: start + i + consumed,
                        replacement: "−".to_string(),
                    });
                }
                if ch == '−' || ch == '+' || ch == '±' || ch == '∓' || ch.is_ascii_digit() {
                    return None;
                }
                if ch == '\u{a0}' {
                    i += consumed;
                    continue;
                }
                return None;
            }
        }
        let ch = slice[i..].chars().next()?;
        if ch.is_whitespace() || ch == '\u{a0}' {
            i += ch.len_utf8();
            continue;
        }
        if ch == '-' {
            return Some(Edit {
                start: start + i,
                end: start + i + 1,
                replacement: "−".to_string(),
            });
        }
        return None;
    }
    None
}

fn find_tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    if start >= bytes.len() || bytes[start] != b'<' {
        return None;
    }
    let mut i = start + 1;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if c == b'"' || c == b'\'' {
            quote = Some(c);
        } else if c == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn parse_tag_name(raw: &str) -> String {
    raw.trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == ':')
        .collect::<String>()
        .to_ascii_lowercase()
}

fn parse_open_tag(raw: &str, global_start: usize) -> (String, TagAttrs) {
    let bytes = raw.as_bytes();
    let mut i = 1usize;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let name_start = i;
    while i < bytes.len()
        && !bytes[i].is_ascii_whitespace()
        && bytes[i] != b'>'
        && bytes[i] != b'/'
    {
        i += 1;
    }
    let name = raw[name_start..i].to_ascii_lowercase();

    let gt = raw.len().saturating_sub(1);
    let mut insert_local = gt;
    while insert_local > 0 && bytes[insert_local - 1].is_ascii_whitespace() {
        insert_local -= 1;
    }
    let self_closing = insert_local > 0 && bytes[insert_local - 1] == b'/';
    if self_closing {
        insert_local -= 1;
    }

    let mut attrs = Vec::new();
    let mut j = i;
    let attr_limit = insert_local.min(raw.len());
    while j < attr_limit {
        while j < attr_limit && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= attr_limit || bytes[j] == b'/' || bytes[j] == b'>' {
            break;
        }
        let ns = j;
        while j < attr_limit
            && !bytes[j].is_ascii_whitespace()
            && bytes[j] != b'='
            && bytes[j] != b'/'
            && bytes[j] != b'>'
        {
            j += 1;
        }
        if j == ns {
            j += 1;
            continue;
        }
        let attr_name = raw[ns..j].to_ascii_lowercase();
        while j < attr_limit && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let has_value = j < attr_limit && bytes[j] == b'=';
        let (value, value_start, value_end) = if has_value {
            j += 1;
            while j < attr_limit && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < attr_limit && (bytes[j] == b'"' || bytes[j] == b'\'') {
                let q = bytes[j];
                j += 1;
                let vs = j;
                while j < attr_limit && bytes[j] != q {
                    j += 1;
                }
                let ve = j;
                if j < attr_limit {
                    j += 1;
                }
                (
                    raw[vs..ve].to_string(),
                    global_start + vs,
                    global_start + ve,
                )
            } else {
                let vs = j;
                while j < attr_limit
                    && !bytes[j].is_ascii_whitespace()
                    && bytes[j] != b'>'
                    && bytes[j] != b'/'
                {
                    j += 1;
                }
                let ve = j;
                (
                    raw[vs..ve].to_string(),
                    global_start + vs,
                    global_start + ve,
                )
            }
        } else {
            (String::new(), global_start + j, global_start + j)
        };
        attrs.push(Attr {
            name: attr_name,
            value,
            value_start,
            value_end,
            has_value,
        });
    }

    (
        name,
        TagAttrs {
            attrs,
            insert_pos: global_start + insert_local,
            self_closing,
        },
    )
}

fn apply_edits(html: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| (e.start, e.end));
    let mut out = String::with_capacity(html.len() + edits.len() * 16);
    let mut pos = 0usize;
    for edit in edits {
        if edit.start < pos || edit.end < edit.start || edit.end > html.len() {
            continue;
        }
        out.push_str(&html[pos..edit.start]);
        out.push_str(&edit.replacement);
        pos = edit.end;
    }
    out.push_str(&html[pos..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_signed_numeric_matrix_and_normalizes_minus() {
        let input = "<math><mtable><mtr><mtd><mn>1</mn></mtd><mtd><mo>-</mo><mn>2</mn></mtd></mtr><mtr><mtd><mn>-3.5</mn></mtd><mtd><mn>4</mn></mtd></mtr></mtable></math>";
        let output = normalize_mathml_tables(input);
        assert!(output.contains("<mtd columnalign=\"right\"><mn>1</mn></mtd>"));
        assert!(output.contains("<mtd columnalign=\"right\"><mo>−</mo><mn>2</mn></mtd>"));
        assert!(output.contains("<mtd columnalign=\"right\"><mn>−3.5</mn></mtd>"));
        assert!(output.contains("<mtd columnalign=\"right\"><mn>4</mn></mtd>"));
        assert!(!output.contains("<mo>-</mo>"));
        assert!(!output.contains("<mn>-"));
        assert_eq!(normalize_mathml_tables(&output), output, "normalization is idempotent");
    }

    #[test]
    fn preserves_explicit_left_right_and_symbolic_columns() {
        let input = "<mtable columnalign=\"left right\"><mtr><mtd><mn>1</mn></mtd><mtd><mn>-2</mn></mtd></mtr><mtr><mtd><mn>3</mn></mtd><mtd><mn>4</mn></mtd></mtr></mtable>";
        let output = normalize_mathml_tables(input);
        assert!(!output.contains("columnalign=\"right\"><mn>1"));
        assert!(!output.contains("<mtd columnalign=\"right\""));
        assert!(output.contains("<mn>−2</mn>"));

        let symbolic = "<mtable><mtr><mtd><mi>a</mi></mtd></mtr><mtr><mtd><msub><mi>a</mi><mn>11</mn></msub></mtd></mtr></mtable>";
        assert_eq!(normalize_mathml_tables(symbolic), symbolic);
    }

    #[test]
    fn overrides_center_without_touching_explicit_mtd_alignment() {
        let input = "<mtable columnalign=\"center\"><mtr><mtd><mn>1</mn></mtd><mtd columnalign=\"center\"><mn>2</mn></mtd><mtd columnalign=\"left\"><mn>3</mn></mtd><mtd><mi>x</mi></mtd></mtr></mtable>";
        let output = normalize_mathml_tables(input);
        assert!(output.contains("<mtable columnalign=\"center\"><mtr><mtd columnalign=\"right\"><mn>1</mn></mtd><mtd columnalign=\"right\"><mn>2</mn></mtd><mtd columnalign=\"left\"><mn>3</mn></mtd><mtd><mi>x</mi></mtd>"));
    }

    #[test]
    fn row_alignment_precedence_and_empty_cells() {
        let input = "<mtable><mtr><mtd><mn>1</mn></mtd><mtd><mspace width=\"1em\"/></mtd></mtr><mtr columnalign=\"left center\"><mtd><mn>20</mn></mtd><mtd><mn>3</mn></mtd></mtr></mtable>";
        let output = normalize_mathml_tables(input);
        // First row's column 0 uses default center; second row explicitly left.
        assert!(output.contains("<mtd columnalign=\"right\"><mn>1</mn></mtd>"));
        assert!(output.contains("<mtd><mn>20</mn></mtd>"));
        assert!(!output.contains("<mtd columnalign=\"right\"><mn>20</mn>"));
        // Column 1 has one empty cell ignored and one numeric cell (center -> right).
        assert!(output.contains("<mtd columnalign=\"right\"><mn>3</mn></mtd>"));
    }

    #[test]
    fn handles_columnspan_labeled_rows_nested_tables_and_entities() {
        let span = "<mtable><mtr><mtd columnspan=\"2\"><mn>1</mn></mtd></mtr><mtr><mtd><mn>2</mn></mtd><mtd><mn>3</mn></mtd></mtr></mtable>";
        assert_eq!(normalize_mathml_tables(span), span);

        let labeled = "<mtable><mlabeledtr><mtd><mtext>(1)</mtext></mtd><mtd><mn>-5</mn></mtd></mlabeledtr></mtable>";
        let output = normalize_mathml_tables(labeled);
        assert!(output.contains("<mtd columnalign=\"right\"><mn>−5</mn></mtd>"));

        let nested = "<mtable><mtr><mtd><mtable><mtr><mtd><mn>1</mn></mtd></mtr></mtable></mtd></mtr></mtable>";
        let output = normalize_mathml_tables(nested);
        assert!(output.contains("<mtd columnalign=\"right\"><mn>1</mn></mtd>"));

        let entity = "<mtable><mtr><mtd><mn>&#45;2</mn></mtd></mtr></mtable>";
        let output = normalize_mathml_tables(entity);
        assert!(output.contains("<mtd columnalign=\"right\"><mn>−2</mn></mtd>"));
    }

    #[test]
    fn decimal_fraction_scientific_and_passthrough() {
        let input = "<mtable><mtr><mtd><mn>.5</mn></mtd></mtr><mtr><mtd><mn>1,200</mn></mtd></mtr><mtr><mtd><mfrac><mn>1</mn><mn>2</mn></mfrac></mtd></mtr><mtr><mtd><mn>1.2e-3</mn></mtd></mtr><mtr><mtd><mn>1.5</mn><mo>&times;</mo><msup><mn>10</mn><mn>3</mn></msup></mtd></mtr><mtr><mtd><mn>1,234,567.89</mn></mtd></mtr></mtable>";
        let output = normalize_mathml_tables(input);
        assert_eq!(output.matches("<mtd columnalign=\"right\">").count(), 6);
        assert!(output.contains("<mn>1.2e-3</mn>"));
        assert!(output.contains("<mn>1,234,567.89</mn>"));

        let plain = "<p>no math table</p>";
        assert_eq!(normalize_mathml_tables(plain), plain);
    }
}
