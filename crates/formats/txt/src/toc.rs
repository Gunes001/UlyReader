//! Smart TXT table-of-contents detection.
//!
//! Plain-text books rarely carry usable navigation metadata. This module scans
//! the decoded text line-by-line with a small set of built-in full-line rules
//! (plus an optional user regex), validates standalone headings, detects and
//! skips front-matter TOC listings, checks chapter sequence sanity, merges
//! tiny fragments, and falls back to paragraph-aware fixed splitting when no
//! heading rule matches.

use regex::{Regex, RegexBuilder};
use std::sync::OnceLock;
use uly_core::{FormatError, TocOptions};

const MAX_HEADING_CHARS: usize = 80;
const MAX_CUSTOM_REGEX_CHARS: usize = 512;
const MAX_RULE_MATCHES: usize = 20_000;

const CN_NUM_CLASS: &str = "零〇一二两三四五六七八九十百千万亿壹贰叁肆伍陆柒捌玖拾佰仟萬億廿卅";
const DIGIT_CLASS: &str = "0-9０-９";

#[derive(Debug, Clone)]
pub struct TextLine {
    pub start: usize,
    pub end: usize,
    pub char_start: usize,
    pub char_len: usize,
}

pub fn scan_lines(text: &str) -> (Vec<TextLine>, usize) {
    let mut lines = Vec::new();
    let mut offset = 0usize;
    let mut char_cursor = 0usize;
    for seg in text.split_inclusive('\n') {
        let has_nl = seg.ends_with('\n');
        let raw = if has_nl { &seg[..seg.len() - 1] } else { seg };
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let char_len = raw.chars().count();
        lines.push(TextLine {
            start: offset,
            end: offset + raw.len(),
            char_start: char_cursor,
            char_len,
        });
        char_cursor += char_len + usize::from(has_nl);
        offset += seg.len();
    }
    (lines, char_cursor)
}

#[derive(Debug, Clone)]
pub struct PlannedChapter {
    pub title: String,
    pub depth: u16,
    /// Byte offset where the chapter (including a detected heading line) starts.
    pub content_start: usize,
    /// Byte offset of the first body line (after a detected heading line).
    pub body_start: usize,
    pub body_end: usize,
}

#[derive(Debug, Clone)]
pub struct TocPlan {
    pub rule_id: String,
    pub rule_name: String,
    pub chapters: Vec<PlannedChapter>,
    pub warnings: Vec<String>,
    pub fallback_used: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleKind {
    Chapter,
    VolumeChapter,
    Number,
    Special,
    Numeric,
    English,
    Markdown,
    Bracket,
}

struct Rule {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    regex: Regex,
    kind: RuleKind,
    priority: i64,
    sequence: bool,
    supplement_special: bool,
}

fn compile(pattern: &str) -> Regex {
    RegexBuilder::new(pattern)
        .size_limit(16 * 1024 * 1024)
        .dfa_size_limit(16 * 1024 * 1024)
        .build()
        .expect("built-in TXT TOC regex must compile")
}

fn rules() -> &'static Vec<Rule> {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            Rule {
                id: "cn_volume_chapter",
                name: "中文卷章（第X卷/部 + 第X章/回）",
                description: "识别“第X卷/部/篇”与“第X章/回/节”并生成卷章层级",
                regex: compile(&format!(
                    r"^第[{CN_NUM_CLASS}{DIGIT_CLASS}]+[卷部篇集章回節节].*$"
                )),
                kind: RuleKind::VolumeChapter,
                // Keep below cn_chapter so an ordinary chapter-only novel
                // picks cn_chapter unless volume headings actually add matches.
                priority: 54,
                sequence: true,
                supplement_special: true,
            },
            Rule {
                id: "cn_chapter",
                name: "中文章节（第X章/回/节）",
                description: "识别“第一章”“第12回”“第三节”等常见章节标题",
                regex: compile(&format!(
                    r"^第[{CN_NUM_CLASS}{DIGIT_CLASS}]+[章回節节].*$"
                )),
                kind: RuleKind::Chapter,
                priority: 55,
                sequence: true,
                supplement_special: true,
            },
            Rule {
                id: "bracket",
                name: "括号/装饰标题（【第一章】、〔卷一〕）",
                description: "识别整行被【】、〔〕、[]、（）等括号包围的短标题",
                regex: compile(r"^[【〔\[［「『《][^】〕\]］」』》]{1,60}[】〕\]］」』》]\s*$"),
                kind: RuleKind::Bracket,
                priority: 50,
                sequence: true,
                supplement_special: false,
            },
            Rule {
                id: "cn_number",
                name: "中文序号（一、二、…）",
                description: "识别“一、标题”“二．标题”等中文序号行",
                regex: compile(&format!(
                    r"^[{CN_NUM_CLASS}]{{1,8}}\s*[、.．]\s*\S.*$"
                )),
                kind: RuleKind::Number,
                priority: 45,
                sequence: true,
                supplement_special: true,
            },
            Rule {
                id: "english",
                name: "英文章节（Chapter / Part / Prologue）",
                description: "识别 Chapter 1、Part II、Prologue、Epilogue 等英文标题",
                regex: compile(
                    r"(?i)^(?:chapter|part|book|section|prologue|epilogue|preface|foreword|afterword|volume)\b(?:\s*[0-9ivxlcdm]+)?(?:[\s:.\-—].*)?$",
                ),
                kind: RuleKind::English,
                priority: 42,
                sequence: true,
                supplement_special: true,
            },
            Rule {
                id: "numeric",
                name: "数字编号（1. / 1、）",
                description: "识别“1. 标题”“2、标题”等阿拉伯数字编号行",
                regex: compile(&format!(
                    r"^[{DIGIT_CLASS}]{{1,4}}\s*[、.．]\s*\S.*$"
                )),
                kind: RuleKind::Numeric,
                priority: 40,
                sequence: true,
                supplement_special: true,
            },
            Rule {
                id: "paren_number",
                name: "括号编号（(1) / （一））",
                description: "识别“（1）标题”“(2) 标题”等括号编号行",
                regex: compile(&format!(
                    r"^[（(]\s*(?:[{DIGIT_CLASS}]{{1,4}}|[{CN_NUM_CLASS}]{{1,5}})\s*[)）]\s*\S.*$"
                )),
                kind: RuleKind::Numeric,
                priority: 38,
                sequence: true,
                supplement_special: true,
            },
            Rule {
                id: "markdown",
                name: "Markdown 标题（# / ##）",
                description: "识别 #、##、### 开头的 Markdown 标题并保留层级",
                regex: compile(r"^#{1,3}\s+\S.*$"),
                kind: RuleKind::Markdown,
                priority: 35,
                sequence: false,
                supplement_special: false,
            },
            Rule {
                id: "special",
                name: "特殊章节（序章/楔子/番外/后记…）",
                description: "识别序章、楔子、引子、前言、正文、终章、尾声、番外、后记等",
                regex: compile(
                    r"^(?:序章|序言|自序|楔子|引子|引言|前言|正文|终章|尾声|后记|後記|番外篇?|番外[0-9零〇一二两三四五六七八九十]+|附录|附錄|后序|完本感言|写在前面|内容简介|作者简介)(?:[\s:：、.．·\-—].*)?$",
                ),
                kind: RuleKind::Special,
                priority: 25,
                sequence: false,
                supplement_special: false,
            },
        ]
    })
}

fn special_regex() -> &'static Regex {
    static SPECIAL: OnceLock<Regex> = OnceLock::new();
    SPECIAL.get_or_init(|| {
        rules()
            .iter()
            .find(|r| r.id == "special")
            .map(|r| r.regex.clone())
            .expect("special rule exists")
    })
}

fn builtin_rule(id: &str) -> Option<&'static Rule> {
    rules().iter().find(|r| r.id == id)
}

#[derive(Debug, Clone)]
struct Heading {
    line: usize,
    title: String,
    is_volume: bool,
    seq: Option<i64>,
    depth_hint: u16,
}

const DECORATION_CHARS: &str = "=＝-－—–―_＿*＊~～+＋·•●○◆◇■□▲△▼▽★☆※|｜";

/// Many plain-text books wrap chapter headings in ASCII/full-width decoration
/// runs (`===第一章 启程===`, `---第二章---`, `***第三章***`). Strip balanced
/// outer decoration before matching built-in rules, but never touch Markdown
/// hashes or user-supplied regexes.
fn strip_outer_decoration(raw: &str) -> &str {
    let mut trimmed = raw.trim();
    loop {
        let next = trimmed
            .trim_matches(|c: char| DECORATION_CHARS.contains(c))
            .trim();
        if next.len() == trimmed.len() {
            return trimmed;
        }
        trimmed = next;
    }
}

fn clean_title(kind: RuleKind, raw: &str) -> String {
    let trimmed = raw.trim();
    match kind {
        RuleKind::Markdown => trimmed.trim_start_matches('#').trim().to_string(),
        RuleKind::Bracket => {
            let pairs = [
                ('【', '】'),
                ('〔', '〕'),
                ('[', ']'),
                ('［', '］'),
                ('「', '」'),
                ('『', '』'),
                ('《', '》'),
            ];
            let mut chars = trimmed.chars();
            if let (Some(first), Some(last)) = (chars.next(), trimmed.chars().last()) {
                if let Some((open, close)) = pairs.iter().find(|(o, c)| *o == first && *c == last) {
                    let _ = (open, close);
                    let inner = trimmed[first.len_utf8()..trimmed.len() - last.len_utf8()].trim();
                    if !inner.is_empty() {
                        return inner.split_whitespace().collect::<Vec<_>>().join(" ");
                    }
                }
            }
            trimmed.to_string()
        }
        _ => trimmed.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

fn valid_title_text(title: &str) -> bool {
    let t = title.trim();
    let n = t.chars().count();
    if n == 0 || n > MAX_HEADING_CHARS {
        return false;
    }
    let last = t.chars().last().unwrap_or('\0');
    if matches!(last, '。' | '，' | ',' | '；' | ';' | '：' | ':') {
        return false;
    }
    // Quotes and question/exclamation marks are common inside real chapter
    // titles (e.g. 第650章 「黑绳」刀魂 / 第806章 偷偷生了个儿子?), so only
    // reject sentence-level punctuation.
    if t.chars().any(|c| matches!(c, '。' | '；' | ';')) {
        return false;
    }
    // Reject prose lines that merely begin with "第一部分…" or "第一章…"
    // followed by a full sentence with several punctuation marks.
    let sentence_marks = t
        .chars()
        .filter(|c| matches!(c, '，' | ',' | '！' | '？' | '!' | '?' | '：' | ':'))
        .count();
    if n > 24 && sentence_marks >= 2 {
        return false;
    }
    true
}

fn unit_after_di(text: &str) -> Option<char> {
    let rest = text.trim().strip_prefix('第')?;
    for ch in rest.chars() {
        if is_num_char(ch) {
            continue;
        }
        return Some(ch);
    }
    None
}

fn scan_regex(
    regex: &Regex,
    kind: RuleKind,
    sequence: bool,
    text: &str,
    lines: &[TextLine],
    custom: bool,
) -> Vec<Heading> {
    let mut out = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if out.len() >= MAX_RULE_MATCHES {
            break;
        }
        let raw_line = text[line.start..line.end].trim();
        if raw_line.is_empty() || raw_line.chars().count() > MAX_HEADING_CHARS {
            continue;
        }
        let (raw, title) = if custom {
            let Some(caps) = regex.captures(raw_line) else {
                continue;
            };
            let captured = caps
                .get(1)
                .map(|m| m.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(raw_line);
            let title = captured
                .trim()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            (raw_line, title)
        } else {
            let candidate = if kind == RuleKind::Markdown {
                raw_line
            } else {
                let stripped = strip_outer_decoration(raw_line);
                if stripped.is_empty() {
                    continue;
                }
                stripped
            };
            if !regex.is_match(candidate) {
                continue;
            }
            (candidate, clean_title(kind, candidate))
        };
        if !valid_title_text(&title) {
            continue;
        }
        let is_volume = if kind == RuleKind::VolumeChapter {
            matches!(unit_after_di(raw), Some('卷' | '部' | '篇' | '集'))
        } else {
            false
        };
        let depth_hint = if kind == RuleKind::Markdown {
            let hashes = raw.chars().take_while(|c| *c == '#').count();
            (hashes.saturating_sub(1)).min(2) as u16
        } else {
            0
        };
        let seq = if sequence { parse_sequence(&title) } else { None };
        out.push(Heading {
            line: idx,
            title,
            is_volume,
            seq,
            depth_hint,
        });
    }
    out
}

fn scan_builtin(rule: &Rule, text: &str, lines: &[TextLine]) -> Vec<Heading> {
    scan_regex(
        &rule.regex,
        rule.kind,
        rule.sequence,
        text,
        lines,
        false,
    )
}

fn merge_specials(mut headings: Vec<Heading>, text: &str, lines: &[TextLine]) -> Vec<Heading> {
    let specials = scan_regex(
        special_regex(),
        RuleKind::Special,
        false,
        text,
        lines,
        false,
    );
    headings.extend(specials);
    headings.sort_by_key(|h| h.line);
    headings.dedup_by_key(|h| h.line);
    headings
}

fn dedup_adjacent_title(mut headings: Vec<Heading>) -> Vec<Heading> {
    let mut out: Vec<Heading> = Vec::with_capacity(headings.len());
    for h in headings.drain(..) {
        if let Some(prev) = out.last() {
            if prev.title == h.title && h.line <= prev.line + 2 {
                continue;
            }
        }
        out.push(h);
    }
    out
}

/// Detect a run of leading "TOC listing" headings (chapter titles listed at the
/// front of the file and then repeated as real chapter headings). Returns the
/// number of leading headings dropped.
fn strip_front_toc_list(headings: &mut Vec<Heading>, lines: &[TextLine]) -> Option<usize> {
    let n = headings.len();
    if n < 4 {
        return None;
    }
    // Find the first dense run of heading-like lines. Listing entries have no
    // chapter body between them, so the next heading is only a newline away.
    let mut k = 1usize;
    while k < n {
        let prev = &headings[k - 1];
        let cur = &headings[k];
        let prev_end = lines[prev.line].char_start + lines[prev.line].char_len;
        let gap = lines[cur.line].char_start.saturating_sub(prev_end);
        if gap > 4 {
            break;
        }
        k += 1;
    }
    if k >= 4 && k < n {
        // headings[k-1] is the first heading followed by actual body content;
        // everything before it is the front TOC listing.
        let drop = k - 1;
        headings.drain(0..drop);
        return Some(drop);
    }
    if k >= 3 && k < n {
        let all_repeated_later =
            (0..k).all(|i| (k..n).any(|j| headings[j].title == headings[i].title));
        if all_repeated_later {
            headings.drain(0..k);
            return Some(k);
        }
    }
    None
}

fn is_cn_digit(ch: char) -> Option<i64> {
    Some(match ch {
        '零' | '〇' => 0,
        '一' | '壹' => 1,
        '二' | '两' | '贰' => 2,
        '三' | '叁' => 3,
        '四' | '肆' => 4,
        '五' | '伍' => 5,
        '六' | '陆' => 6,
        '七' | '柒' => 7,
        '八' | '捌' => 8,
        '九' | '玖' => 9,
        _ => return None,
    })
}

fn is_cn_unit(ch: char) -> Option<i64> {
    Some(match ch {
        '十' | '拾' => 10,
        '百' | '佰' => 100,
        '千' | '仟' => 1000,
        '万' | '萬' => 10_000,
        '亿' | '億' => 100_000_000,
        _ => return None,
    })
}

fn is_num_char(ch: char) -> bool {
    ch.is_ascii_digit()
        || ('０'..='９').contains(&ch)
        || is_cn_digit(ch).is_some()
        || is_cn_unit(ch).is_some()
        || ch == '廿'
        || ch == '卅'
}

fn ascii_digit(ch: char) -> Option<i64> {
    if ch.is_ascii_digit() {
        Some((ch as u8 - b'0') as i64)
    } else if ('０'..='９').contains(&ch) {
        Some((ch as u32 - '０' as u32) as i64)
    } else {
        None
    }
}

fn parse_arabic_or_cn(run: &str) -> Option<i64> {
    if run.is_empty() {
        return None;
    }
    if run.chars().all(|c| ascii_digit(c).is_some()) {
        let mut value: i64 = 0;
        for ch in run.chars() {
            let d = ascii_digit(ch)?;
            value = value.checked_mul(10)?.checked_add(d)?;
            if value > 1_000_000 {
                return None;
            }
        }
        return Some(value);
    }
    if run.chars().any(|c| ascii_digit(c).is_some()) {
        return None;
    }
    chinese_to_i64(run)
}

fn chinese_to_i64(s: &str) -> Option<i64> {
    let mut total: i64 = 0;
    let mut section: i64 = 0;
    let mut number: i64 = 0;
    let mut have_digit = false;
    let mut any = false;
    for ch in s.chars() {
        if let Some(d) = is_cn_digit(ch) {
            number = d;
            have_digit = true;
            any = true;
        } else if ch == '廿' {
            if have_digit {
                section += number;
                number = 0;
            }
            section += 20;
            have_digit = true;
            any = true;
        } else if ch == '卅' {
            if have_digit {
                section += number;
                number = 0;
            }
            section += 30;
            have_digit = true;
            any = true;
        } else if let Some(unit) = is_cn_unit(ch) {
            if unit >= 10_000 {
                section += number;
                number = 0;
                if section == 0 {
                    section = 1;
                }
                total = total.checked_add(section.checked_mul(unit)?)?;
                section = 0;
            } else {
                if number == 0 && !have_digit {
                    number = 1;
                }
                section = section.checked_add(number.checked_mul(unit)?)?;
                number = 0;
            }
            have_digit = false;
            any = true;
        } else {
            break;
        }
    }
    if !any {
        return None;
    }
    total.checked_add(section)?.checked_add(number)
}

fn roman_to_i64(token: &str) -> Option<i64> {
    if token.is_empty() || token.len() > 12 {
        return None;
    }
    let mut values = Vec::with_capacity(token.len());
    for ch in token.chars() {
        let v = match ch.to_ascii_lowercase() {
            'i' => 1,
            'v' => 5,
            'x' => 10,
            'l' => 50,
            'c' => 100,
            'd' => 500,
            'm' => 1000,
            _ => return None,
        };
        values.push(v);
    }
    let mut total = 0i64;
    for i in 0..values.len() {
        if i + 1 < values.len() && values[i] < values[i + 1] {
            total -= values[i];
        } else {
            total += values[i];
        }
    }
    if total > 0 { Some(total) } else { None }
}

fn parse_sequence(title: &str) -> Option<i64> {
    let t = title.trim();
    let t = t.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '【' | '】' | '[' | ']' | '（' | '(' | '〔' | '〕' | '《' | '》')
    });
    let after_di = t.strip_prefix('第').unwrap_or(t);
    let after_di = after_di.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '【' | '】' | '[' | ']' | '（' | '(' | '〔' | '〕' | '《' | '》')
    });
    let run: String = after_di
        .chars()
        .take_while(|c| is_num_char(*c))
        .collect();
    if !run.is_empty() {
        if let Some(v) = parse_arabic_or_cn(&run) {
            return Some(v);
        }
    }
    // English headings: "Chapter 12", "Part IV", "Book 3: ..."
    if t.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        for token in t.split_whitespace().skip(1).take(3) {
            let token = token.trim_matches(|c: char| {
                matches!(c, ':' | '.' | ',' | '、' | '：' | '（' | '）' | '(' | ')' | '-' | '—')
            });
            if token.is_empty() {
                continue;
            }
            if token.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(v) = token.parse::<i64>() {
                    return Some(v);
                }
            }
            if token.chars().all(|c| c.is_ascii_alphabetic()) {
                if let Some(v) = roman_to_i64(token) {
                    return Some(v);
                }
            }
        }
    }
    None
}

#[derive(Default, Debug, Clone, Copy)]
struct SeqStats {
    duplicates: usize,
    backwards: usize,
    gaps: usize,
}

impl SeqStats {
    fn bad(&self) -> usize {
        self.duplicates * 2 + self.backwards * 2 + self.gaps
    }
}

fn analyze_sequence(headings: &[Heading]) -> SeqStats {
    let mut stats = SeqStats::default();
    let mut prev: Option<i64> = None;
    for h in headings {
        if h.is_volume {
            prev = None;
            continue;
        }
        let Some(seq) = h.seq else { continue };
        if let Some(p) = prev {
            if seq == p {
                stats.duplicates += 1;
            } else if seq < p {
                stats.backwards += 1;
            } else if seq > p + 1 {
                stats.gaps += 1;
            }
        }
        prev = Some(seq);
    }
    stats
}

fn sequence_warnings(stats: SeqStats) -> Vec<String> {
    let mut out = Vec::new();
    if stats.duplicates > 0 {
        out.push(format!("检测到 {} 处重复章节序号，请确认规则是否合适。", stats.duplicates));
    }
    if stats.backwards > 0 {
        out.push(format!("检测到 {} 处章节序号倒退。", stats.backwards));
    }
    if stats.gaps > 0 {
        out.push(format!("章节序号存在 {} 处跳号。", stats.gaps));
    }
    out
}

fn finalize_headings(
    mut headings: Vec<Heading>,
    lines: &[TextLine],
    kind: RuleKind,
    allow_list_strip: bool,
) -> (Vec<Heading>, Vec<String>) {
    let mut warnings = Vec::new();
    headings = dedup_adjacent_title(headings);
    if allow_list_strip {
        if let Some(skipped) = strip_front_toc_list(&mut headings, lines) {
            warnings.push(format!(
                "检测到卷首目录列表（{skipped} 条重复标题），已跳过这些列表项。"
            ));
        }
    }
    if kind != RuleKind::Special && kind != RuleKind::Markdown {
        let stats = analyze_sequence(&headings);
        warnings.extend(sequence_warnings(stats));
    }
    (headings, warnings)
}

#[derive(Clone)]
struct Candidate {
    rule_id: String,
    rule_name: String,
    kind: RuleKind,
    priority: i64,
    headings: Vec<Heading>,
    warnings: Vec<String>,
    score: i64,
    has_oversize: bool,
}

fn evaluate_candidate(
    rule_id: &str,
    rule_name: &str,
    kind: RuleKind,
    priority: i64,
    sequence: bool,
    allow_list_strip: bool,
    headings: Vec<Heading>,
    text: &str,
    lines: &[TextLine],
    total_chars: usize,
    options: &TocOptions,
) -> Candidate {
    let (headings, mut warnings) = finalize_headings(headings, lines, kind, allow_list_strip);
    let seq_stats = if sequence && kind != RuleKind::Special && kind != RuleKind::Markdown {
        analyze_sequence(&headings)
    } else {
        SeqStats::default()
    };
    let min_chars = options.min_chapter_chars;
    let max_chars = options.max_chapter_chars;
    let mut short_count = 0usize;
    let mut oversize_count = 0usize;
    let mut span_sum = 0usize;
    for (i, h) in headings.iter().enumerate() {
        let line = &lines[h.line];
        let body_start = line.char_start + line.char_len;
        let body_end = if i + 1 < headings.len() {
            lines[headings[i + 1].line].char_start
        } else {
            total_chars
        };
        let len = body_end.saturating_sub(body_start);
        span_sum += len;
        if min_chars > 0 && len < min_chars {
            short_count += 1;
        }
        if max_chars > 0 && len > max_chars {
            oversize_count += 1;
        }
    }
    let n = headings.len();
    if oversize_count > 0 && max_chars > 0 {
        warnings.push(format!(
            "有 {oversize_count} 章超过 {} 字，已按篇幅拆分为多个小节。",
            max_chars
        ));
    }
    let short_ratio = if n > 0 {
        short_count as f64 / n as f64
    } else {
        0.0
    };
    let mut score = (n as i64) * 100 + priority
        - (short_count as i64) * 70
        - (oversize_count as i64) * 160
        - (seq_stats.bad() as i64) * 30;
    if n >= 3 && short_ratio > 0.6 {
        score -= 5000;
    }
    let _ = span_sum;
    let _ = text;
    Candidate {
        rule_id: rule_id.to_string(),
        rule_name: rule_name.to_string(),
        kind,
        priority,
        headings,
        warnings,
        score,
        has_oversize: oversize_count > 0,
    }
}

fn build_custom_regex(pattern: &str) -> Result<Regex, FormatError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(FormatError::InvalidDocument(
            "自定义正则表达式不能为空。".into(),
        ));
    }
    if trimmed.chars().count() > MAX_CUSTOM_REGEX_CHARS {
        return Err(FormatError::InvalidDocument(format!(
            "自定义正则表达式过长（最多 {MAX_CUSTOM_REGEX_CHARS} 个字符）。"
        )));
    }
    RegexBuilder::new(trimmed)
        .size_limit(8 * 1024 * 1024)
        .dfa_size_limit(8 * 1024 * 1024)
        .build()
        .map_err(|e| FormatError::InvalidDocument(format!("自定义正则表达式无效：{e}")))
}

fn selected_options(options: &TocOptions) -> (usize, usize) {
    let min_chars = options.min_chapter_chars.min(100_000);
    let max_chars = if options.max_chapter_chars == 0 {
        50_000
    } else {
        options.max_chapter_chars.clamp(100, 10_000_000)
    };
    (min_chars, max_chars)
}

pub fn detect_plan(text: &str, options: &TocOptions) -> Result<TocPlan, FormatError> {
    let (lines, total_chars) = scan_lines(text);
    let (min_chars, max_chars) = selected_options(options);
    let opts = TocOptions {
        rule: options.rule.clone(),
        custom_regex: options.custom_regex.clone(),
        min_chapter_chars: min_chars,
        max_chapter_chars: max_chars,
    };
    let rule_opt = options
        .rule
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let custom_requested = matches!(rule_opt, Some("custom"))
        || (rule_opt.is_none()
            && options
                .custom_regex
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty()));

    let chosen: Option<Candidate> = if custom_requested {
        let pattern = options.custom_regex.clone().unwrap_or_default();
        let regex = build_custom_regex(&pattern)?;
        let headings = scan_regex(
            &regex,
            RuleKind::Chapter,
            true,
            text,
            &lines,
            true,
        );
        Some(evaluate_candidate(
            "custom",
            "自定义正则",
            RuleKind::Chapter,
            0,
            true,
            true,
            headings,
            text,
            &lines,
            total_chars,
            &opts,
        ))
    } else if let Some(rule_id) = rule_opt.filter(|r| !r.eq_ignore_ascii_case("auto")) {
        let rule = builtin_rule(rule_id).ok_or_else(|| {
            FormatError::InvalidDocument(format!("未知的目录规则：{rule_id}"))
        })?;
        let mut headings = scan_builtin(rule, text, &lines);
        if rule.supplement_special {
            headings = merge_specials(headings, text, &lines);
        }
        Some(evaluate_candidate(
            rule.id,
            rule.name,
            rule.kind,
            rule.priority,
            rule.sequence,
            true,
            headings,
            text,
            &lines,
            total_chars,
            &opts,
        ))
    } else {
        let mut best: Option<Candidate> = None;
        for rule in rules() {
            if rule.kind == RuleKind::VolumeChapter {
                let probe = scan_builtin(rule, text, &lines);
                if !probe.iter().any(|h| h.is_volume) {
                    continue;
                }
            }
            let mut headings = scan_builtin(rule, text, &lines);
            if rule.supplement_special {
                headings = merge_specials(headings, text, &lines);
            }
            if headings.is_empty() {
                continue;
            }
            let cand = evaluate_candidate(
                rule.id,
                rule.name,
                rule.kind,
                rule.priority,
                rule.sequence,
                true,
                headings,
                text,
                &lines,
                total_chars,
                &opts,
            );
            if cand.headings.is_empty() {
                continue;
            }
            // Auto detection should not turn a handful of repeated labels
            // (e.g. eight "后记" lines from a short-story collection) into a
            // fake chapter list; let it fall back to paragraph sections instead.
            if cand.headings.len() >= 3 {
                let unique: std::collections::HashSet<&str> =
                    cand.headings.iter().map(|h| h.title.as_str()).collect();
                if unique.len() * 2 <= cand.headings.len() {
                    continue;
                }
            }
            let better = match &best {
                None => true,
                Some(b) => {
                    (!cand.has_oversize, cand.score, cand.priority)
                        > (!b.has_oversize, b.score, b.priority)
                }
            };
            if better {
                best = Some(cand);
            }
        }
        best
    };

    let mut warnings = Vec::new();
    let chosen = chosen.filter(|c| !c.headings.is_empty());
    match chosen {
        Some(cand) => {
            warnings.extend(cand.warnings.iter().cloned());
            let mut chapters = chapters_from_headings(&cand, text, &lines);
            let merged = merge_short_chapters(&mut chapters, text, &cand, min_chars);
            if merged > 0 {
                warnings.push(format!(
                    "已合并 {merged} 个不足 {min_chars} 字的短章节。"
                ));
            }
            normalize_depths(&mut chapters);
            Ok(TocPlan {
                rule_id: cand.rule_id,
                rule_name: cand.rule_name,
                chapters,
                warnings,
                fallback_used: false,
            })
        }
        None => {
            if custom_requested {
                let pattern = options.custom_regex.clone().unwrap_or_default();
                let regex = build_custom_regex(&pattern)?;
                let headings = scan_regex(&regex, RuleKind::Chapter, true, text, &lines, true);
                if headings.is_empty() {
                    warnings.push("自定义规则没有匹配到任何章节标题，已按篇幅自动分节。".into());
                }
            } else if let Some(id) = rule_opt.filter(|r| !r.eq_ignore_ascii_case("auto")) {
                let name = builtin_rule(id).map(|r| r.name).unwrap_or(id);
                warnings.push(format!(
                    "规则“{name}”没有匹配到可用章节标题，已按篇幅自动分节。"
                ));
            } else {
                warnings.push("未检测到章节标题，已按篇幅自动分节。".into());
            }
            let chapters = fallback_chapters(text, &opts);
            Ok(TocPlan {
                rule_id: "fallback".into(),
                rule_name: "自动分节".into(),
                chapters,
                warnings,
                fallback_used: true,
            })
        }
    }
}

fn chapters_from_headings(cand: &Candidate, text: &str, lines: &[TextLine]) -> Vec<PlannedChapter> {
    let headings = &cand.headings;
    let depths = compute_depths(cand, headings);
    let mut chapters = Vec::with_capacity(headings.len() + 1);
    if let Some(first) = headings.first() {
        let first_start = lines[first.line].start;
        if first_start > 0 && !text[..first_start].trim().is_empty() {
            chapters.push(PlannedChapter {
                title: "卷首".into(),
                depth: 0,
                content_start: 0,
                body_start: 0,
                body_end: first_start,
            });
        }
    }
    for (i, h) in headings.iter().enumerate() {
        let line = &lines[h.line];
        let body_start = if h.line + 1 < lines.len() {
            lines[h.line + 1].start
        } else {
            text.len()
        };
        let body_end = if i + 1 < headings.len() {
            lines[headings[i + 1].line].start
        } else {
            text.len()
        };
        chapters.push(PlannedChapter {
            title: h.title.clone(),
            depth: depths.get(i).copied().unwrap_or(0),
            content_start: line.start,
            body_start,
            body_end,
        });
    }
    chapters
}

fn compute_depths(cand: &Candidate, headings: &[Heading]) -> Vec<u16> {
    match cand.kind {
        RuleKind::Markdown => {
            let mut out = Vec::with_capacity(headings.len());
            let mut prev = 0u16;
            for (i, h) in headings.iter().enumerate() {
                let mut d = h.depth_hint;
                if i == 0 {
                    d = 0;
                } else if d > prev + 1 {
                    d = prev + 1;
                }
                out.push(d);
                prev = d;
            }
            out
        }
        RuleKind::VolumeChapter => {
            let volume_indices: Vec<usize> = headings
                .iter()
                .enumerate()
                .filter_map(|(i, h)| h.is_volume.then_some(i))
                .collect();
            let chapter_count = headings.iter().filter(|h| !h.is_volume).count();
            let use_hierarchy = volume_indices.len() >= 2
                && chapter_count >= 3
                && volume_indices.iter().enumerate().all(|(vi, &vidx)| {
                    let end = volume_indices
                        .get(vi + 1)
                        .copied()
                        .unwrap_or(headings.len());
                    headings[vidx + 1..end]
                        .iter()
                        .filter(|h| !h.is_volume)
                        .count()
                        >= 3
                });
            if use_hierarchy {
                let mut in_volume = false;
                headings
                    .iter()
                    .map(|h| {
                        if h.is_volume {
                            in_volume = true;
                            0
                        } else if in_volume {
                            1
                        } else {
                            0
                        }
                    })
                    .collect()
            } else {
                vec![0; headings.len()]
            }
        }
        _ => vec![0; headings.len()],
    }
}

fn is_special_merge_protected(title: &str) -> bool {
    let t = title.trim();
    [
        "序章", "序言", "自序", "楔子", "引子", "引言", "前言", "正文", "终章", "尾声",
        "后记", "後記", "番外", "附录", "附錄", "后序", "完本感言",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}

fn merge_short_chapters(
    chapters: &mut Vec<PlannedChapter>,
    text: &str,
    cand: &Candidate,
    min_chars: usize,
) -> usize {
    if min_chars == 0 || chapters.len() <= 1 || cand.headings.len() <= 1 {
        return 0;
    }
    let mut merged = 0usize;
    let mut i = 0usize;
    while i < chapters.len() && chapters.len() > 1 {
        let is_front = i == 0 && chapters.len() > 1 && chapters[i].title == "卷首";
        if is_front || is_special_merge_protected(&chapters[i].title) {
            if i == 0 && chapters.len() > 1 {
                i += 1;
                continue;
            }
            // Protected chapter not at the front: still handle its neighbor loop.
            if chapters[i].title == "卷首" {
                i += 1;
                continue;
            }
        }
        let body_chars = text[chapters[i].body_start..chapters[i].body_end]
            .chars()
            .count();
        if body_chars < min_chars && !is_special_merge_protected(&chapters[i].title) {
            if i > 0 {
                let removed = chapters.remove(i);
                chapters[i - 1].body_end = removed.body_end;
                merged += 1;
                continue;
            } else {
                let removed = chapters.remove(0);
                chapters[0].content_start = removed.content_start;
                chapters[0].body_start = removed.content_start;
                merged += 1;
                continue;
            }
        }
        i += 1;
    }
    merged
}

fn normalize_depths(chapters: &mut [PlannedChapter]) {
    let mut prev = 0u16;
    for (i, ch) in chapters.iter_mut().enumerate() {
        if i == 0 {
            ch.depth = 0;
            prev = 0;
        } else {
            if ch.depth > prev + 1 {
                ch.depth = prev + 1;
            }
            prev = ch.depth;
        }
    }
}

fn fallback_chapters(text: &str, options: &TocOptions) -> Vec<PlannedChapter> {
    if text.is_empty() {
        return vec![PlannedChapter {
            title: "第 1 节".into(),
            depth: 0,
            content_start: 0,
            body_start: 0,
            body_end: 0,
        }];
    }
    let target_chars = if options.max_chapter_chars == 0 {
        4000
    } else {
        (options.max_chapter_chars / 4).clamp(500, 5000)
    };
    let len = text.len();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    while start < len {
        let mut count = 0usize;
        let mut last_newline: Option<usize> = None;
        let mut last_blank: Option<usize> = None;
        let mut prev_was_newline = false;
        let mut end: Option<usize> = None;
        for (off, ch) in text[start..].char_indices() {
            count += 1;
            let abs = start + off;
            if ch == '\n' {
                if prev_was_newline {
                    last_blank = Some(abs + 1);
                }
                last_newline = Some(abs + 1);
                prev_was_newline = true;
            } else {
                prev_was_newline = false;
            }
            if count >= target_chars {
                let hard = abs + ch.len_utf8();
                let floor = start + (abs - start) / 2;
                let cut = last_blank
                    .filter(|p| *p > floor && *p <= hard)
                    .or_else(|| last_newline.filter(|p| *p > floor && *p <= hard))
                    .unwrap_or(hard);
                end = Some(cut);
                break;
            }
        }
        let end = end.unwrap_or(len);
        if end <= start {
            // Guarantee forward progress on pathological input.
            let ch_len = text[start..].chars().next().map(char::len_utf8).unwrap_or(1);
            ranges.push((start, (start + ch_len).min(len)));
            start = (start + ch_len).min(len);
        } else {
            ranges.push((start, end));
            start = end;
        }
    }
    if ranges.is_empty() {
        ranges.push((0, len));
    }
    ranges
        .into_iter()
        .enumerate()
        .map(|(i, (start, end))| PlannedChapter {
            title: format!("第 {} 节", i + 1),
            depth: 0,
            content_start: start,
            body_start: start,
            body_end: end,
        })
        .collect()
}

pub fn rule_infos(text: &str) -> Vec<uly_core::TocRuleInfo> {
    let (lines, _) = scan_lines(text);
    rules()
        .iter()
        .map(|rule| {
            let headings = scan_builtin(rule, text, &lines);
            let headings = dedup_adjacent_title(headings);
            uly_core::TocRuleInfo {
                id: rule.id.to_string(),
                name: rule.name.to_string(),
                description: rule.description.to_string(),
                match_count: headings.len(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_decorated_chapter_headings() {
        let text = "===第1章 启程===\n正文一。\n\n---第2章 夜行---\n正文二。\n\n***第3章 终局***\n正文三。\n\n第一部分，是最纯粹的体能训练！在这半年里，我们会动用一件禁物，镇压你们体内的禁墟，你们将失去引以为傲的特殊力量，彻底沦为普通人！\n";
        let options = TocOptions {
            min_chapter_chars: 0,
            ..Default::default()
        };
        let plan = detect_plan(text, &options).expect("plan");
        assert_eq!(plan.rule_id, "cn_chapter", "warnings: {:?}", plan.warnings);
        let titles: Vec<&str> = plan.chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, &["第1章 启程", "第2章 夜行", "第3章 终局"]);
        assert!(plan.chapters.iter().all(|c| c.depth == 0));
    }

    #[test]
    fn parses_chinese_numerals() {
        assert_eq!(chinese_to_i64("一"), Some(1));
        assert_eq!(chinese_to_i64("十"), Some(10));
        assert_eq!(chinese_to_i64("十一"), Some(11));
        assert_eq!(chinese_to_i64("二十"), Some(20));
        assert_eq!(chinese_to_i64("二十三"), Some(23));
        assert_eq!(chinese_to_i64("一百零二"), Some(102));
        assert_eq!(chinese_to_i64("两百"), Some(200));
        assert_eq!(chinese_to_i64("一万二千"), Some(12_000));
        assert_eq!(chinese_to_i64("壹佰贰拾叁"), Some(123));
    }

    #[test]
    fn detects_chinese_chapters() {
        let mut text = String::from("书名\n作者\n\n目录\n第一章 初遇\n第二章 风波\n第三章 归途\n\n");
        for i in 1..=3 {
            text.push_str(&format!(
                "第{}章 标题{}\n{}\n\n",
                ["一", "二", "三"][i - 1],
                i,
                "这是章节正文。".repeat(30)
            ));
        }
        let plan = detect_plan(&text, &TocOptions::default()).unwrap();
        assert_eq!(plan.rule_id, "cn_chapter");
        assert!(!plan.fallback_used);
        let titles: Vec<&str> = plan.chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, vec!["卷首", "第一章 标题1", "第二章 标题2", "第三章 标题3"]);
        assert!(plan.warnings.iter().any(|w| w.contains("卷首目录")));
    }

    #[test]
    fn falls_back_to_sections_without_headings() {
        let text = "普通段落一。\n\n普通段落二。".repeat(20);
        let opts = TocOptions {
            min_chapter_chars: 10,
            max_chapter_chars: 2000,
            ..Default::default()
        };
        let plan = detect_plan(&text, &opts).unwrap();
        assert!(plan.fallback_used);
        assert_eq!(plan.rule_id, "fallback");
        assert!(!plan.chapters.is_empty());
        assert!(plan.chapters[0].title.starts_with("第 "));
    }

    #[test]
    fn validates_custom_regex() {
        let err = build_custom_regex("(").unwrap_err();
        assert!(matches!(err, FormatError::InvalidDocument(_)));
        let opts = TocOptions {
            rule: Some("custom".into()),
            custom_regex: Some(r"^【([^】]+)】".into()),
            ..Default::default()
        };
        let text = "【第一章】\n正文内容很长。".repeat(30);
        let plan = detect_plan(&text, &opts).unwrap();
        assert_eq!(plan.rule_id, "custom");
        assert!(!plan.chapters.is_empty());
    }
}
