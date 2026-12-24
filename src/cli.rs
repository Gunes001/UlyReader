//! Command-line entry point: launch the GUI reader or use headless utilities
//! (info / toc / text / settings) from a terminal.

use crate::content::normalize_section;
use crate::core::*;
use crate::formats::{open_publication, PublicationFormat};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return launch_gui(None);
    }
    match args[0].as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            0
        }
        "-V" | "--version" | "version" => {
            println!("ulyreader {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "open" => launch_gui(args.get(1).map(PathBuf::from)),
        "info" => cmd_info(&args[1..]),
        "toc" => cmd_toc(&args[1..]),
        "text" => cmd_text(&args[1..]),
        "save" | "export" => cmd_save(&args[1..]),
        "check" | "doctor" => cmd_check(&args[1..]),
        "settings" => cmd_settings(&args[1..]),
        other if other.starts_with('-') => {
            eprintln!("未知选项：{other}\n运行 `ulyreader --help` 查看用法。");
            2
        }
        other => {
            if args.len() == 1 {
                launch_gui(Some(PathBuf::from(other)))
            } else {
                eprintln!("无法识别的命令：{other}\n运行 `ulyreader --help` 查看用法。");
                2
            }
        }
    }
}

fn print_help() {
    let help = format!(
        r#"UlyReader {} — 极简单页 EPUB / Markdown / TXT / PDF / MOBI / AZW3 / DOCX / WPS 阅读器（macOS）

用法：
  ulyreader [FILE]                 打开阅读窗口；指定 EPUB、Markdown、TXT、PDF、MOBI、AZW3、DOCX 或 WPS 时直接打开该书
  ulyreader open [FILE]            同上
  ulyreader info [--json] <FILE>   输出元数据（标题、作者、语言、章节数）
  ulyreader toc <FILE> [选项]      输出目录（章节序号、标题、锚点）
      --rule <ID>                  TXT 目录规则（cn_chapter、cn_volume_chapter、special 等，或 auto）
      --regex <REGEX>              TXT 自定义目录正则（整行匹配，取第一个捕获组作为标题）
      --min <N>                    合并少于 N 字的短章节（默认 100）
      --max <N>                    超过 N 字的章节按篇幅拆分（默认 50000）
      --json                       以 JSON 输出目录和检测信息
  ulyreader text <FILE> [选项]     以纯文本输出正文到标准输出
      -s, --section <N>            只输出指定章节（从 0 开始）
      -o, --output <FILE>          写入文件而不是标准输出
  ulyreader save <FILE> [-o OUT]   将 EPUB 清洗或 TXT 转换为 EPUB3（默认 <NAME>-epub3.epub）
      -o, --output <FILE>          指定输出的 .epub 文件
      --preset <LEVEL>             清洗程度：minimal（保留最多）| standard（默认）| strict（最严格）
      --keep-inline-styles         保留内联 style 与 <style>（默认移除）
      --keep-legacy-markup         保留 align/bgcolor 等遗留表现属性（默认移除）
      --keep-embedded-fallback     保留嵌入媒体/交互元素的回退内容（默认整段移除）
      --lenient-css                保留 @keyframes/@page、厂商前缀、local() 等高级 CSS
      --no-alt                     不为缺少 alt 的图片补 alt=""
      --strip-remote-links         移除指向外部的 http(s)/mailto 超链接（保留链接文字）
      --ncx / --no-ncx             是否附带旧版 NCX 目录（默认不附带）
  ulyreader check <FILE> [选项]    阅读体检：打开与页面诊断、抽样渲染、文字层与目录元数据检查
      --json                       以 JSON 输出体检报告
      --deep                       逐页检查全部页面（默认均匀抽样最多 12 页）
  ulyreader settings [选项]        查看或修改已保存的阅读设置
      --font <id>                  songti (默认) | source-serif | wenkai | kaiti | pingfang
      --size <px>                  15..32
      --line <n>                   1.4..2.4
      --gap <em>                   0.0..1.8
      --tracking <em>              -0.02..0.2
      --background <id>            warm (默认) | dark | eye-care | green | white
      --color-mode <mode>          publisher (默认，遵循出版方配色) | theme (主题主导映射)
      --reset                      恢复默认设置
      --json                       以 JSON 输出设置（默认即 JSON）
  ulyreader --help                 显示本帮助
  ulyreader --version              显示版本

说明：
  - 不打开窗口的子命令（info / toc / text / save / check / settings）可以直接在脚本和管道中使用。
  - check 默认均匀抽样最多 12 页做渲染与文字层检查，--deep 检查全部页面；退出码 0 表示可读（含提示/受限），
    1 表示不可读（损坏、加密或超出上限），2 表示命令行参数错误。
  - save 会按 EPUB3 标准清理当前 EPUB：移除脚本、内联事件/样式、远程资源、@import 与过时属性，
    生成 EPUB3 导航文档（nav）替代 NCX/guide，并写入 dcterms:modified 元数据；
    对 TXT 会按当前识别出的章节目录生成标准 EPUB3（mimetype、nav、XHTML 章节）。
  - TXT 的 toc 会先按内置规则智能识别章节；未识别到时按篇幅自动分节。支持 --rule / --regex / --min / --max 预览不同规则。
  - 支持 .epub、.md / .markdown、.txt / .text、.pdf、.mobi / .prc / .azw、.azw3、.docx/.doc 与 .wps/.wpsx/.wpt 文件（PDF 按页渲染；AZW3 支持独立 KF8 格式；.docx 支持 WordprocessingML 基本文本/标题/表格/图片；WPS 会按真实容器探测，OOXML/RTF 直接阅读，旧版二进制或私有格式会提示另存为 .docx/PDF；加密/DRM 文件暂不支持）。
  - GUI 从终端启动时会占用当前终端，直到关闭阅读窗口；需要后台运行可用 `ulyreader book.txt &`。
  - 环境变量 ULY_OPEN=/path/book.epub 也可让 GUI 启动后直接打开指定书。
  - 也可以把文件直接作为参数：`ulyreader "我的书.txt"`。"#,
        env!("CARGO_PKG_VERSION")
    );
    println!("{help}");
}

fn launch_gui(book: Option<PathBuf>) -> i32 {
    let book = book.or_else(|| std::env::var_os("ULY_OPEN").map(PathBuf::from));
    if let Some(path) = &book {
        if !path.exists() {
            eprintln!("错误：找不到文件 {}", path.display());
            return 2;
        }
    }
    match crate::app::run_with_book(book) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("启动失败：{err}");
            1
        }
    }
}

fn open_book(path_str: &str) -> Result<Box<dyn PublicationSource>, String> {
    let path = PathBuf::from(path_str);
    if !path.exists() {
        return Err(format!("找不到文件：{}", path.display()));
    }
    let limits = Limits::default();
    open_publication(&path, &limits).map_err(describe_format_error)
}

fn describe_format_error(err: FormatError) -> String {
    match err {
        FormatError::Encrypted => "这本书受 DRM 或加密保护，暂不支持。".into(),
        FormatError::FixedLayout => "固定版式 EPUB 暂不支持。".into(),
        FormatError::UnsupportedFormat => "不支持的文件格式（支持 EPUB、Markdown、TXT、PDF、MOBI、AZW3、DOCX 与 WPS）。".into(),
        FormatError::NotImplemented(format) => {
            format!("{format}")
        }
        FormatError::InvalidArchive(msg) => format!("EPUB 压缩包无效或不受支持：{msg}"),
        FormatError::InvalidPackage(msg) => format!("EPUB 书籍信息无效：{msg}"),
        FormatError::InvalidDocument(msg) => format!("文件内容无效：{msg}"),
        FormatError::ResourceTooLarge => "资源超出大小限制。".into(),
        FormatError::NotFound => "文件不存在或资源缺失。".into(),
        FormatError::Io(e) => format!("读取失败：{e}"),
    }
}

fn split_opt(args: &[String], name: &str) -> (Option<String>, Vec<String>) {
    let mut value = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == name {
            if i + 1 < args.len() {
                value = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(v) = args[i].strip_prefix(&format!("{name}=")) {
            value = Some(v.to_string());
            i += 1;
            continue;
        }
        rest.push(args[i].clone());
        i += 1;
    }
    (value, rest)
}

fn is_pdf_path(path: &str) -> bool {
    PublicationFormat::from_path(Path::new(path)) == Some(PublicationFormat::Pdf)
}

fn cmd_info(args: &[String]) -> i32 {
    let as_json = args.iter().any(|a| a == "--json");
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let Some(path) = positional.first() else {
        eprintln!("用法：ulyreader info [--json] <FILE>");
        return 2;
    };
    let src = match open_book(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("错误：{e}");
            return 1;
        }
    };
    let info = src.info();
    if as_json {
        let v = json!({
            "title": info.title,
            "authors": info.authors,
            "language": info.language,
            "identifier": info.identifier,
            "sections": src.section_count(),
            "reading_start": src.reading_start().0,
            "toc_items": info.toc.len(),
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into()));
    } else {
        println!("标题：{}", info.title);
        println!("作者：{}", if info.authors.is_empty() { "（未知）".to_string() } else { info.authors.join("、") });
        println!("语言：{}", info.language.as_deref().unwrap_or("（未指定）"));
        if let Some(id) = &info.identifier {
            println!("标识：{id}");
        }
        if is_pdf_path(path) {
            println!("页数：{}", src.section_count());
            println!("正文起点：第 {} 页", src.reading_start().0 + 1);
        } else {
            println!("阅读章节数：{}", src.section_count());
            println!("正文起点：章节 {}", src.reading_start().0);
        }
        println!("目录条目：{}", info.toc.len());
    }
    0
}

fn cmd_toc(args: &[String]) -> i32 {
    let mut path: Option<String> = None;
    let mut rule: Option<String> = None;
    let mut regex: Option<String> = None;
    let mut min_chars: Option<usize> = None;
    let mut max_chars: Option<usize> = None;
    let mut as_json = false;
    let mut i = 0usize;
    let mut error: Option<String> = None;
    while i < args.len() {
        let arg = args[i].as_str();
        let mut take_value = |name: &str, i: &mut usize| -> Option<String> {
            if *i + 1 >= args.len() {
                error = Some(format!("{name} 需要一个参数值"));
                None
            } else {
                *i += 1;
                Some(args[*i].clone())
            }
        };
        match arg {
            "--json" => as_json = true,
            "--rule" => {
                if let Some(v) = take_value("--rule", &mut i) {
                    rule = Some(v);
                }
            }
            "--regex" | "--custom-regex" => {
                if let Some(v) = take_value(arg, &mut i) {
                    regex = Some(v);
                }
            }
            "--min" => {
                if let Some(v) = take_value("--min", &mut i) {
                    match v.parse::<usize>() {
                        Ok(n) => min_chars = Some(n),
                        Err(_) => error = Some(format!("--min 需要非负整数：{v}")),
                    }
                }
            }
            "--max" => {
                if let Some(v) = take_value("--max", &mut i) {
                    match v.parse::<usize>() {
                        Ok(n) => max_chars = Some(n),
                        Err(_) => error = Some(format!("--max 需要非负整数：{v}")),
                    }
                }
            }
            _ if arg.starts_with("--rule=") => rule = Some(arg["--rule=".len()..].to_string()),
            _ if arg.starts_with("--regex=") => regex = Some(arg["--regex=".len()..].to_string()),
            _ if arg.starts_with("--custom-regex=") => {
                regex = Some(arg["--custom-regex=".len()..].to_string());
            }
            _ if arg.starts_with("--min=") => match arg["--min=".len()..].parse::<usize>() {
                Ok(n) => min_chars = Some(n),
                Err(_) => error = Some(format!("--min 需要非负整数：{}", &arg["--min=".len()..])),
            },
            _ if arg.starts_with("--max=") => match arg["--max=".len()..].parse::<usize>() {
                Ok(n) => max_chars = Some(n),
                Err(_) => error = Some(format!("--max 需要非负整数：{}", &arg["--max=".len()..])),
            },
            _ if arg.starts_with('-') => error = Some(format!("未知选项：{arg}")),
            _ => {
                if path.is_none() {
                    path = Some(arg.to_string());
                } else {
                    error = Some(format!("多余的参数：{arg}"));
                }
            }
        }
        if error.is_some() {
            break;
        }
        i += 1;
    }
    if let Some(err) = error {
        eprintln!("错误：{err}");
        return 2;
    }
    let Some(path) = path else {
        eprintln!("用法：ulyreader toc <FILE> [--rule ID | --regex REGEX] [--min N] [--max N] [--json]");
        return 2;
    };
    let mut src = match open_book(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("错误：{e}");
            return 1;
        }
    };
    let use_custom = rule.is_some() || regex.is_some() || min_chars.is_some() || max_chars.is_some();
    let mut warnings: Vec<String> = Vec::new();
    let mut meta: Option<(String, String, usize, usize, bool)> = None;
    let (toc, section_count) = if use_custom {
        let defaults = TocOptions::default();
        let options = TocOptions {
            rule,
            custom_regex: regex,
            min_chapter_chars: min_chars.unwrap_or(defaults.min_chapter_chars),
            max_chapter_chars: max_chars.unwrap_or(defaults.max_chapter_chars),
        };
        let limits = Limits::default();
        match src.preview_toc(&options, &limits) {
            Ok(gen) => {
                warnings = gen.warnings.clone();
                meta = Some((
                    gen.rule_id.clone(),
                    gen.rule_name.clone(),
                    gen.chapter_count,
                    gen.section_count,
                    gen.fallback_used,
                ));
                let count = gen.section_count;
                (gen.toc, count)
            }
            Err(FormatError::NotImplemented(_)) => {
                eprintln!("错误：目录规则设置仅支持 TXT 文件。");
                return 1;
            }
            Err(e) => {
                eprintln!("错误：{}", describe_format_error(e));
                return 1;
            }
        }
    } else {
        let count = src.section_count();
        (src.info().toc.clone(), count)
    };
    for w in &warnings {
        eprintln!("提示：{w}");
    }
    if as_json {
        let entries: Vec<_> = toc
            .iter()
            .map(|item| {
                json!({
                    "section": item.section.0,
                    "title": item.title,
                    "fragment": item.fragment,
                    "depth": item.depth,
                })
            })
            .collect();
        let mut payload = json!({
            "sections": section_count,
            "toc": entries,
            "warnings": warnings,
        });
        if let Some((rule_id, rule_name, chapters, sections, fallback)) = meta {
            payload["rule_id"] = json!(rule_id);
            payload["rule_name"] = json!(rule_name);
            payload["chapters"] = json!(chapters);
            payload["sections"] = json!(sections);
            payload["fallback_used"] = json!(fallback);
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
        );
        return 0;
    }
    if toc.is_empty() {
        let label = if is_pdf_path(&path) { "第 {} 页" } else { "第 {} 节" };
        for i in 0..section_count {
            println!("{i}\t{}", label.replace("{}", &(i + 1).to_string()));
        }
        return 0;
    }
    for item in &toc {
        let indent = "  ".repeat(item.depth as usize);
        let frag = item.fragment.as_ref().map(|f| format!("#{f}")).unwrap_or_default();
        println!("{}\t{}{}{}", item.section.0, indent, item.title, frag);
    }
    0
}

fn cmd_text(args: &[String]) -> i32 {
    let (section_opt, rest) = split_opt(args, "--section");
    let (short_section, rest) = split_opt(&rest, "-s");
    let section_opt = section_opt.or(short_section);
    let (output_opt, rest) = split_opt(&rest, "--output");
    let (short_output, rest) = split_opt(&rest, "-o");
    let output_opt = output_opt.or(short_output);
    let Some(path) = rest.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("用法：ulyreader text <FILE> [-s N] [-o FILE]");
        return 2;
    };
    let mut src = match open_book(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("错误：{e}");
            return 1;
        }
    };
    let count = src.section_count();
    let indices: Vec<usize> = match section_opt {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n < count => vec![n],
            Ok(n) => {
                eprintln!("错误：章节序号 {n} 超出范围（0..{}）", count.saturating_sub(1));
                return 2;
            }
            Err(_) => {
                eprintln!("错误：无效的章节序号：{raw}");
                return 2;
            }
        },
        None => (0..count).collect(),
    };
    let limits = Limits::default();
    let mut out = String::new();
    for idx in indices {
        let section_id = SectionId(idx as u32);
        let extracted = match src.extract_text(section_id) {
            Ok(Some(text)) => Some(text),
            Ok(None) => None,
            Err(e) => {
                eprintln!("错误：读取章节 {idx} 失败：{}", describe_format_error(e));
                return 1;
            }
        };
        let text = if let Some(text) = extracted {
            text
        } else {
            let raw = match src.load_section_raw(section_id, &limits) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("错误：读取章节 {idx} 失败：{}", describe_format_error(e));
                    return 1;
                }
            };
            let normalized = match normalize_section(raw, src.as_mut(), &limits, "cli") {
                Ok(n) => n,
                Err(e) => {
                    eprintln!("错误：处理章节 {idx} 失败：{e}");
                    return 1;
                }
            };
            html_to_text(&normalized.document.html)
        };
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(text.trim());
        out.push('\n');
    }
    if let Some(file) = output_opt {
        if let Err(e) = std::fs::write(&file, out.as_bytes()) {
            eprintln!("错误：写入 {file} 失败：{e}");
            return 1;
        }
        eprintln!("已写入 {file}");
    } else {
        let stdout = std::io::stdout();
        let mut lock = stdout.lock();
        if lock.write_all(out.as_bytes()).is_err() {
            return 1;
        }
    }
    0
}

fn cmd_check(args: &[String]) -> i32 {
    let mut as_json = false;
    let mut deep = false;
    let mut files: Vec<&String> = Vec::new();
    let mut usage_error: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            "--deep" => deep = true,
            "-h" | "--help" => {
                println!("用法：ulyreader check [--json] [--deep] <FILE>");
                return 0;
            }
            other if other.starts_with('-') => {
                usage_error = Some(format!("未知选项：{other}"));
                break;
            }
            _ => files.push(arg),
        }
    }
    if let Some(err) = usage_error {
        eprintln!("{err}\n用法：ulyreader check [--json] [--deep] <FILE>");
        return 2;
    }
    let Some(path) = files.first() else {
        eprintln!("用法：ulyreader check [--json] [--deep] <FILE>");
        return 2;
    };
    if files.len() > 1 {
        eprintln!("错误：一次只能检查一个文件。\n用法：ulyreader check [--json] [--deep] <FILE>");
        return 2;
    }

    let report = crate::check::check_path(Path::new(path), deep);
    if as_json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => println!("{json}"),
            Err(err) => {
                eprintln!("错误：无法生成 JSON 报告：{err}");
                return 2;
            }
        }
    } else {
        print_check_report(&report);
    }
    report.exit_code()
}

fn print_check_report(report: &crate::check::CheckReport) {
    use crate::check::{grade_label, severity_label};
    let stats = &report.stats;
    println!("阅读体检：{}", report.file);
    println!("格式：{}", report.format);
    if stats.pages > 0 {
        let unit = if report.format == "PDF" { "页" } else { "节" };
        let mut line = format!(
            "规模：共 {} {} · 抽样 {} {} · 文件 {}",
            stats.pages,
            unit,
            stats.sampled_pages,
            unit,
            format_check_bytes(stats.file_bytes)
        );
        if stats.deep {
            line.push_str(" · 深度检查（全部页面）");
        }
        println!("{line}");
    } else if stats.file_bytes > 0 {
        println!("规模：文件 {}", format_check_bytes(stats.file_bytes));
    }
    println!("结论：{} — {}", grade_label(&report.grade), report.summary);
    println!("检查结果：");
    let mark = |severity: &str| match severity {
        "pass" => "✓",
        "notice" => "!",
        "limited" => "△",
        _ => "×",
    };
    for check in &report.checks {
        println!(
            "  {} [{}] {}：{}",
            mark(&check.severity),
            severity_label(&check.severity),
            check.title,
            check.message
        );
        if let Some(hint) = &check.hint {
            println!("      建议：{hint}");
        }
    }
}

fn format_check_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} 字节")
    }
}

fn cmd_save(args: &[String]) -> i32 {
    let mut output_opt: Option<String> = None;
    let mut input_path: Option<String> = None;
    let mut clean = EpubCleanOptions::standard();
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-o" | "--output" => {
                if i + 1 >= args.len() {
                    eprintln!("错误：{arg} 需要一个输出路径");
                    return 2;
                }
                i += 1;
                output_opt = Some(args[i].clone());
            }
            "--preset" | "--level" => {
                if i + 1 >= args.len() {
                    eprintln!("错误：{arg} 需要 minimal / standard / strict");
                    return 2;
                }
                i += 1;
                match EpubCleanOptions::from_preset(&args[i]) {
                    Some(p) => clean = p,
                    None => {
                        eprintln!("错误：未知预设 `{}`（可选：minimal / standard / strict）", args[i]);
                        return 2;
                    }
                }
            }
            "--keep-inline-styles" => clean.strip_inline_styles = false,
            "--keep-legacy-markup" => clean.strip_legacy_markup = false,
            "--keep-embedded-fallback" => clean.strip_embedded_media = false,
            "--lenient-css" => clean.sanitize_css = false,
            "--no-alt" => clean.fill_missing_alt = false,
            "--no-legacy-math" => clean.convert_legacy_math = false,
            "--legacy-math" => clean.convert_legacy_math = true,
            "--strip-remote-links" => clean.strip_remote_links = true,
            "--ncx" => clean.include_ncx = true,
            "--no-ncx" => clean.include_ncx = false,
            "--standard" => clean = EpubCleanOptions::standard(),
            "--minimal" => clean = EpubCleanOptions::minimal(),
            "--strict" => clean = EpubCleanOptions::strict(),
            a if a.starts_with('-') => {
                eprintln!("错误：未知选项 `{a}`");
                return 2;
            }
            _ => {
                if input_path.is_none() {
                    input_path = Some(arg.to_string());
                }
            }
        }
        i += 1;
    }
    let Some(path) = input_path else {
        eprintln!("用法：ulyreader save <FILE> [-o OUTPUT.epub] [--preset minimal|standard|strict]");
        return 2;
    };
    let mut src = match open_book(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("错误：{e}");
            return 1;
        }
    };
    let limits = Limits::default();
    let out_path = output_opt.map(PathBuf::from).unwrap_or_else(|| {
        let p = Path::new(&path);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("book");
        p.with_file_name(format!("{stem}-epub3.epub"))
    });
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    match src.save_epub3_to_file_with_options(&out_path, &limits, &clean) {
        Ok(()) => {}
        Err(FormatError::NotImplemented(_)) => {
            eprintln!("错误：仅支持将 EPUB 或 TXT 文件另存为 EPUB3。");
            return 1;
        }
        Err(e) => {
            eprintln!("错误：另存失败：{}", describe_format_error(e));
            return 1;
        }
    }
    let bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    println!("已另存为 EPUB3：{}（{} 字节）", out_path.display(), bytes);
    0
}

fn cmd_settings(args: &[String]) -> i32 {
    let mut settings = crate::app::load_settings();
    let mut modified = false;
    let mut i = 0;
    let mut reset = false;
    while i < args.len() {
        let arg = args[i].as_str();
        let take_value = |i: &mut usize, name: &str| -> Option<String> {
            if *i + 1 >= args.len() {
                eprintln!("错误：{name} 需要一个参数值");
                None
            } else {
                *i += 1;
                Some(args[*i].clone())
            }
        };
        match arg {
            "--reset" => {
                reset = true;
                modified = true;
            }
            "--json" => {}
            "--font" => {
                let Some(v) = take_value(&mut i, "--font") else { return 2 };
                let allowed: Vec<&str> = font_options().iter().map(|f| f.id).collect();
                if !allowed.contains(&v.as_str()) {
                    eprintln!("错误：未知字体 id `{v}`（可选：{}）", allowed.join(" / "));
                    return 2;
                }
                settings.font = v;
                settings.typography_overrides.get_or_insert_with(TypographyOverrides::default).font = true;
                modified = true;
            }
            "--size" => {
                let Some(v) = take_value(&mut i, "--size") else { return 2 };
                match v.parse::<f32>() {
                    Ok(n) if n.is_finite() && (15.0..=32.0).contains(&n) => {
                        settings.font_size_px = n;
                        modified = true;
                    }
                    _ => {
                        eprintln!("错误：--size 需要 15..32 之间的数字");
                        return 2;
                    }
                }
            }
            "--line" => {
                let Some(v) = take_value(&mut i, "--line") else { return 2 };
                match v.parse::<f32>() {
                    Ok(n) if n.is_finite() && (1.4..=2.4).contains(&n) => {
                        settings.line_height = n;
                        settings.typography_overrides.get_or_insert_with(TypographyOverrides::default).line_height = true;
                        modified = true;
                    }
                    _ => {
                        eprintln!("错误：--line 需要 1.4..2.4 之间的数字");
                        return 2;
                    }
                }
            }
            "--gap" => {
                let Some(v) = take_value(&mut i, "--gap") else { return 2 };
                match v.parse::<f32>() {
                    Ok(n) if n.is_finite() && (0.0..=1.8).contains(&n) => {
                        settings.paragraph_gap_em = n;
                        settings.typography_overrides.get_or_insert_with(TypographyOverrides::default).paragraph_gap = true;
                        modified = true;
                    }
                    _ => {
                        eprintln!("错误：--gap 需要 0.0..1.8 之间的数字");
                        return 2;
                    }
                }
            }
            "--tracking" => {
                let Some(v) = take_value(&mut i, "--tracking") else { return 2 };
                match v.parse::<f32>() {
                    Ok(n) if n.is_finite() && (-0.02..=0.2).contains(&n) => {
                        settings.letter_spacing_em = n;
                        settings.typography_overrides.get_or_insert_with(TypographyOverrides::default).letter_spacing = true;
                        modified = true;
                    }
                    _ => {
                        eprintln!("错误：--tracking 需要 -0.02..0.2 之间的数字");
                        return 2;
                    }
                }
            }
            "--background" => {
                let Some(v) = take_value(&mut i, "--background") else { return 2 };
                let Some(bg) = ThemeId::parse(&v) else {
                    eprintln!("错误：未知背景 id `{v}`（可选：eye-care / green / warm / white / dark）");
                    return 2;
                };
                settings.background = bg;
                modified = true;
            }
            "--color-mode" => {
                let Some(v) = take_value(&mut i, "--color-mode") else { return 2 };
                let Some(mode) = ColorMode::parse(&v) else {
                    eprintln!("错误：未知颜色策略 `{v}`（可选：publisher / theme）");
                    return 2;
                };
                settings.color_mode = mode;
                modified = true;
            }
            other => {
                eprintln!("错误：settings 不支持参数 `{other}`（运行 `ulyreader --help` 查看用法）");
                return 2;
            }
        }
        i += 1;
    }
    if reset {
        settings = ReaderSettings::default();
    }
    if modified {
        settings = settings.normalized();
        crate::app::persist_settings(&settings);
    } else {
        settings = settings.normalized();
    }
    match serde_json::to_string_pretty(&settings) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => {
            eprintln!("错误：{e}");
            1
        }
    }
}

/// Convert sanitized chapter HTML into readable plain text (block-aware, with entities decoded).
pub fn html_to_text(html: &str) -> String {
    const BLOCK_TAGS: &[&str] = &[
        "p", "div", "section", "article", "header", "footer", "aside", "h1", "h2", "h3", "h4", "h5", "h6",
        "blockquote", "pre", "li", "tr", "figure", "figcaption", "table", "ul", "ol", "dl", "dt", "dd", "hr",
    ];
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    let mut in_pre = 0i32;
    let mut math_depth = 0i32;
    // One entry per open <mtable>: rows seen and cells in the current row.
    // MathML tables (notably TeX4ht proof/align tables) carry row and label
    // structure that must survive plain-text extraction.
    struct MathTableState {
        rows: usize,
        cells: usize,
    }
    let mut math_tables: Vec<MathTableState> = Vec::new();
    let mut pending_space = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'<' {
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
                break;
            }
            let Some(close_rel) = html[i..].find('>') else { break };
            let tag_content = &html[i + 1..i + close_rel];
            i += close_rel + 1;
            let closing = tag_content.starts_with('/');
            let self_closing = tag_content.trim_end().ends_with('/');
            let inner = tag_content.trim_start_matches('/').trim_start();
            let name: String = inner
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            if is_mathml_name(&name) {
                if self_closing {
                    // Self-closing MathML tokens (mspace, mtd, mprescripts, ...)
                    // do not open a scope. An empty mtd still counts as a cell
                    // boundary.
                    if name == "mtd" {
                        if let Some(table) = math_tables.last_mut() {
                            if table.cells > 0 {
                                pending_space = true;
                            }
                            table.cells += 1;
                        }
                    }
                    continue;
                }
                if !closing {
                    math_depth += 1;
                    if math_depth == 1 {
                        flush_pending_space(&mut out, &mut pending_space);
                    }
                    match name.as_str() {
                        "mtable" => math_tables.push(MathTableState { rows: 0, cells: 0 }),
                        "mtr" | "mlabeledtr" => {
                            if let Some(table) = math_tables.last_mut() {
                                if table.rows > 0 {
                                    ensure_newline(&mut out);
                                    pending_space = false;
                                }
                                table.rows += 1;
                                table.cells = 0;
                            }
                        }
                        "mtd" => {
                            if let Some(table) = math_tables.last_mut() {
                                // Separate adjacent cells while keeping a row on
                                // one line (e.g. "= x_i + y_i" next to its label).
                                if table.cells > 0 {
                                    pending_space = true;
                                }
                                table.cells += 1;
                            }
                        }
                        _ => {}
                    }
                } else {
                    match name.as_str() {
                        "mtable" => {
                            if let Some(table) = math_tables.pop() {
                                if table.rows > 1 {
                                    ensure_newline(&mut out);
                                    pending_space = false;
                                }
                            }
                        }
                        _ => {}
                    }
                    math_depth = (math_depth - 1).max(0);
                    flush_pending_space(&mut out, &mut pending_space);
                }
                continue;
            }
            if name == "br" {
                out.push('\n');
                pending_space = false;
                continue;
            }
            if name == "img" {
                let attrs = parse_attrs_simple(inner);
                if let Some(alt) = attrs.get("alt") {
                    let alt = alt.trim();
                    if !alt.is_empty() {
                        ensure_newline(&mut out);
                        out.push_str(&format!("[图：{alt}]"));
                        ensure_newline(&mut out);
                        pending_space = false;
                    }
                }
                continue;
            }
            if name == "pre" {
                if closing {
                    in_pre = (in_pre - 1).max(0);
                    ensure_newline(&mut out);
                } else {
                    ensure_newline(&mut out);
                    in_pre += 1;
                }
                pending_space = false;
                continue;
            }
            if BLOCK_TAGS.contains(&name.as_str()) {
                ensure_newline(&mut out);
                pending_space = false;
                if !closing && (name == "p" || name == "blockquote" || name.starts_with('h') || name == "figure") {
                    // headings/paragraph starts need no marker
                }
            }
            continue;
        }
        // Text run up to the next tag.
        let start = i;
        while i < bytes.len() && bytes[i] != b'<' {
            i += 1;
        }
        let raw = &html[start..i];
        let decoded = decode_entities(raw);
        if in_pre > 0 {
            out.push_str(&decoded);
        } else {
            for ch in decoded.chars() {
                if ch == '\n' || ch == '\r' || ch == '\t' || ch == ' ' || ch == '\u{00A0}' {
                    if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
                        pending_space = true;
                    }
                } else {
                    flush_pending_space(&mut out, &mut pending_space);
                    out.push(ch);
                }
            }
        }
    }
    // Normalize line endings/blank lines and trim trailing spaces.
    let mut result = String::with_capacity(out.len());
    let mut blank = 0usize;
    for line in out.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(line);
    }
    result.trim().to_string()
}

fn is_mathml_name(name: &str) -> bool {
    matches!(
        name,
        "math" | "mrow" | "mi" | "mn" | "mo" | "mtext" | "mspace" | "ms" | "mfrac"
            | "msqrt" | "mroot" | "mstyle" | "merror" | "mpadded" | "mphantom"
            | "menclose" | "msub" | "msup" | "msubsup" | "munder" | "mover"
            | "munderover" | "mmultiscripts" | "mprescripts" | "none" | "mtable"
            | "mtr" | "mtd" | "mlabeledtr" | "mfenced" | "semantics" | "mglyph"
    )
}

fn flush_pending_space(out: &mut String, pending_space: &mut bool) {
    if *pending_space {
        if !out.is_empty() && !out.ends_with('\n') && !out.ends_with(' ') {
            out.push(' ');
        }
        *pending_space = false;
    }
}

fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let Some(semi) = after.find(';') else {
            out.push_str(after);
            return out;
        };
        let entity = &after[1..semi];
        let decoded: Option<char> = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "hellip" => Some('…'),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "ldquo" => Some('“'),
            "rdquo" => Some('”'),
            "lsquo" => Some('‘'),
            "rsquo" => Some('’'),
            _ => {
                if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        if let Some(ch) = decoded {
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

fn parse_attrs_simple(tag: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let b = tag.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && !(b[i].is_ascii_alphabetic() || b[i] == b'_' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'-' || b[i] == b'_' || b[i] == b':') {
            i += 1;
        }
        if start == i {
            break;
        }
        let name = tag[start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vstart = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                let value = decode_entities(&tag[vstart..i]);
                map.insert(name, value);
                if i < b.len() {
                    i += 1;
                }
            } else {
                let vstart = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                map.insert(name, decode_entities(&tag[vstart..i]));
            }
        } else {
            map.insert(name, String::new());
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::html_to_text;

    #[test]
    fn html_to_text_preserves_mathml_table_rows() {
        let html = r#"<p>Proof</p><p><math><mtable>
            <mtr>
                <mtd><mtext>LHS</mtext></mtd>
                <mtd><mtext>= RHS</mtext></mtd>
                <mtd/>
                <mtd><mtext>Definition CCCV</mtext></mtd>
            </mtr>
            <mtr>
                <mtd/>
                <mtd><mtext>= NEXT</mtext></mtd>
                <mtd/>
                <mtd><mtext>Definition CVA</mtext></mtd>
            </mtr>
        </mtable></math></p><p>Then by Definition CVE</p>"#;
        let text = html_to_text(html);
        assert_eq!(
            text,
            "Proof\nLHS = RHS Definition CCCV\n= NEXT Definition CVA\nThen by Definition CVE"
        );
        assert_eq!(html_to_text("<p>a\u{00A0}\u{00A0}b</p>"), "a b");
    }

    #[test]
    fn html_to_text_blocks_and_entities() {
        let html = r#"<h2 id="a">第一章　测试</h2><p>天地玄黄，&ldquo;宇宙&amp;洪荒&rdquo;。</p><p>A &lt; B &#x4E2D;&#25991;</p><figure><img src="x" alt="示例图"><figcaption>图注</figcaption></figure>"#;
        let text = html_to_text(html);
        assert!(text.contains("第一章　测试"));
        assert!(text.contains("天地玄黄，“宇宙&洪荒”。"));
        assert!(text.contains("A < B 中文"));
        assert!(text.contains("[图：示例图]"));
        assert!(text.contains("图注"));
        assert!(!text.contains("<p"));
    }
}
