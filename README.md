# UlyReader

[简体中文](#zh) | [English](#english)

---

<a id="zh"></a>

## 简体中文

一个安静、克制的 macOS 单页电子书阅读器，使用 Rust 编写原生宿主（`tao` + `wry` / WKWebView），专注于中文长文阅读体验与精致的书籍排版。

支持 EPUB、Markdown、TXT、PDF、MOBI、AZW3、Word（DOCX）和 WPS 文档，并内置开源中文字体、多种阅读主题与 EPUB3 清洗导出能力。

## 功能特性

- **单页阅读**：A5 比例书页居中显示，按章节分页，支持键盘翻页与章节边界切换，位置按章节与 DOM 锚点保持。
- **中文排版**：默认宋体-简 + 内置 Source Serif 4 西文字体；支持思源宋体、霞鹜文楷、楷体、苹方等字体选择，可调字号、行距、段距、字距。
- **阅读主题**：暖纸、夜间、护眼暖沙、豆绿护眼、素纸五种背景，满足 WCAG AA 对比度。
- **多格式支持**：各格式解析器以独立动态库插件（`libuly_format_*.dylib`）按需加载，打开书籍时才载入对应格式。
- **聚焦模式**：`⌥⌘F` 隐藏窗口边框与干扰元素，全屏沉浸阅读。
- **最近阅读与收藏**：起始页展示最近打开的书目与收藏列表。
- **EPUB3 另存/清洗**：移除脚本、内联样式、远程资源等不合规内容，生成标准 EPUB3（含 `nav.xhtml`、`dcterms:modified`）。
- **TXT 智能目录**：自动识别常见中文章节规则，支持自定义正则与规则预览；支持将 TXT 转换为 EPUB3。
- **阅读体检**：CLI 可检查书籍元数据、目录结构、页面几何与渲染情况。
- **内容安全**：HTML/CSS/图片/SVG 清洗，严格的 CSP 与本地资源加载策略，所有解析均设有体积与大小上限。
- **离线可用**：不包含任何网络请求代码，字体与前端资源全部内置到可执行文件中。

## 支持格式

| 格式 | 扩展名 |
| --- | --- |
| EPUB 2/3 | `.epub` |
| Markdown | `.md` `.markdown` `.mdown` `.mkd` `.mkdn` |
| 纯文本 | `.txt` `.text` |
| PDF | `.pdf` |
| MOBI / PalmDOC | `.mobi` `.prc` `.azw` |
| AZW3 / KF8 | `.azw3` |
| Word | `.docx` `.doc` |
| WPS | `.wps` `.wpsx` `.wpt` `.wptx` |

> 加密/DRM 文件暂不支持；AZW3 仅支持独立 KF8 格式；旧版二进制 `.doc` 与旧版二进制 `.wps` 会给出转换提示。

## 系统要求

- **操作系统**：macOS 13 或更高版本（PDF 渲染依赖 PDFKit / CoreGraphics，窗口与 WebView 依赖 AppKit / WKWebView）
- **Rust**：1.89 或更高版本（通过 [rustup](https://rustup.rs/) 安装）
- **构建工具**：Xcode Command Line Tools（`xcode-select --install`）

## 从源码编译

克隆仓库后，在项目根目录执行：

```sh
git clone https://github.com/Gunes001/UlyReader.git
cd UlyReader

# 构建宿主程序与全部格式插件（必须构建整个 workspace）
cargo build --release --workspace
```

构建产物位于 `target/release/`：

- `ulyreader`：宿主可执行文件（已内置前端与字体）
- `libuly_format_*.dylib`：各格式解析插件

运行时宿主会在以下位置查找格式插件：环境变量 `ULYREADER_FORMAT_DIR`、可执行文件同目录的 `plugins/`、可执行文件同目录、`../Frameworks`、`../Resources` 等。直接从 `target/release/ulyreader` 运行或设置 `ULYREADER_FORMAT_DIR=target/release` 即可正常打开所有格式。

也可以使用打包脚本一键生成应用包和独立可执行文件：

```sh
./packaging/build_app.sh
```

脚本会构建整个 workspace，并输出：

| 产物 | 说明 |
| --- | --- |
| `dist/UlyReader.app` | macOS 应用包（插件位于 `Contents/Frameworks/`，使用沙盒 entitlements 临时签名） |
| `dist/ulyreader` | 终端可直接运行的独立可执行文件 |
| `dist/libuly_format_*.dylib` | 与 `dist/ulyreader` 配套的格式插件 |

## 运行与使用

### 图形阅读器

```sh
# 方式一：直接运行构建产物
./dist/ulyreader /path/to/book.epub

# 方式二：打开应用包（可附带书籍路径）
open dist/UlyReader.app
open -a dist/UlyReader.app --args /path/to/book.epub

# 方式三：从源码直接运行
cargo run --release --workspace -- /path/to/book.epub
```

不指定文件时会进入起始页，可通过 **打开文件…**（`⌘O`）或拖放选择书籍。

安装命令行到 PATH（默认 `~/.local/bin/ulyreader` 符号链接）：

```sh
./packaging/install_cli.sh
```

### 命令行工具

```sh
ulyreader --help                                # 查看全部用法
ulyreader info book.epub                        # 查看标题、作者、语言、章节数
ulyreader info --json book.epub                 # JSON 输出
ulyreader toc book.epub                         # 查看目录
ulyreader toc book.txt --rule cn_chapter --json # TXT 目录规则与检测信息
ulyreader toc book.txt --regex '^【(.+)】'        # 自定义章节正则
ulyreader text book.epub                        # 导出全书纯文本
ulyreader text book.pdf -s 0                    # 导出 PDF 第 0 页文字
ulyreader save book.epub -o clean.epub          # 清洗并另存为 EPUB3
ulyreader save book.txt -o book-epub3.epub      # TXT 转换为 EPUB3
ulyreader check book.pdf                        # 阅读体检（0 可读 / 1 不可读 / 2 参数错误）
ulyreader check --json --deep book.pdf          # 逐页深度检查
ulyreader settings                              # 查看阅读设置
ulyreader settings --font wenkai --size 22 --line 2.0 --background warm
ulyreader settings --reset                      # 恢复默认设置
```

### 常用快捷键

| 操作 | 快捷键 |
| --- | --- |
| 上一页 / 下一页 | `←` / `→`、`PageUp` / `PageDown`、`Space` / `Shift+Space` |
| 本章开头 / 结尾 | `Home` / `End` |
| 打开文件 | `⌘O` |
| 打开设置 | `⌘,` |
| 另存为 EPUB3 | `⇧⌘S` |
| 打印当前章节 | `⌘P` |
| 聚焦模式 | `⌥⌘F` |
| 退出当前书籍 / 关闭面板 | `Esc` |

## 项目结构

```text
.
├── Cargo.toml                  # workspace 与宿主 crate 配置
├── Cargo.lock
├── LICENSE-MIT, LICENSE-APACHE # 项目双许可协议
├── THIRD_PARTY_NOTICES.md      # 第三方字体与 Rust 依赖许可声明
├── src/                        # Rust 宿主程序
│   ├── main.rs, lib.rs
│   ├── cli.rs                  # 命令行入口与子命令
│   ├── app.rs                  # 窗口、菜单、WebView、IPC、本地协议
│   ├── formats.rs              # 格式注册与动态插件加载 (dlopen/dlsym)
│   ├── content.rs              # HTML 清洗、图片探测、CSS 策略
│   ├── check.rs                # 阅读体检
│   ├── core.rs                 # 共享核心类型重导出
│   ├── library.rs              # 最近阅读 / 收藏持久化
│   └── media.rs                # 图片与媒体辅助
├── crates/
│   ├── uly-core/               # 格式无关的核心模型、Trait 与错误类型
│   ├── uly-format-api/         # 宿主与插件之间的稳定 C ABI
│   ├── word-convert/           # WordprocessingML → HTML 转换
│   └── formats/
│       ├── epub/               # EPUB 2/3 解析与 EPUB3 保存
│       ├── markdown/           # Markdown 解析
│       ├── txt/                # TXT 解析、智能目录、转 EPUB3
│       ├── pdf/                # PDFKit / CoreGraphics 渲染
│       ├── mobi/               # MOBI6 / PalmDOC
│       ├── azw3/               # KF8 / AZW3
│       ├── doc/                # DOCX / DOC
│       └── wps/                # WPS 文档
├── frontend/                   # 内置前端页面、样式、脚本与字体
│   ├── index.html
│   ├── css/reader.css
│   ├── js/
│   └── fonts/
└── packaging/                  # macOS 应用打包与安装脚本
    ├── build_app.sh
    ├── install_cli.sh
    ├── Info.plist
    └── UlyReader.entitlements
```

## 字体与许可

应用默认使用 macOS 系统字体宋体-简（Songti SC）与内置西文字体 Source Serif 4，并内置以下开源字体作为后备或可选字体：

| 字体 | 来源 | 许可 | 许可文件 |
| --- | --- | --- | --- |
| 思源宋体 CN Regular（Source Han Serif CN） | [adobe-fonts/source-han-serif](https://github.com/adobe-fonts/source-han-serif) | SIL Open Font License 1.1 | `frontend/fonts/LICENSE-SourceHanSerif-OFL.txt` |
| 霞鹜文楷屏幕阅读版（LXGW WenKai Screen） | [lxgw/LxgwWenKai-Screen](https://github.com/lxgw/LxgwWenKai-Screen) | SIL Open Font License 1.1 | `frontend/fonts/LICENSE-LXGWWenKai-OFL.txt` |
| Source Serif 4 | [adobe-fonts/source-serif](https://github.com/adobe-fonts/source-serif) | SIL Open Font License 1.1 | `frontend/fonts/LICENSE-SourceSerif4-OFL.txt` |

本项目使用的全部第三方字体与 Rust 依赖的版权声明、许可协议及来源均记录在 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) 中。

## 许可证

本项目采用 MIT 或 Apache-2.0 双许可协议，详情见 [`LICENSE-MIT`](LICENSE-MIT) 与 [`LICENSE-APACHE`](LICENSE-APACHE)。
第三方组件的许可与归属声明见 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)。

[↑ English](#english)

---

<a id="english"></a>

## English

A quiet, refined single-page e-book reader for macOS written in Rust (native host built with `tao` + `wry` / WKWebView), focused on long-form Chinese reading and carefully crafted book typography.

Supports EPUB, Markdown, TXT, PDF, MOBI, AZW3, Word (DOCX), and WPS documents, with bundled open-source CJK fonts, multiple reading themes, and EPUB3 cleanup/export.

## Features

- **Single-page reading:** an A5-proportioned page centered on screen, paginated by chapter, keyboard page turns with chapter-boundary handling, and reading position preserved by chapter and DOM anchors.
- **Chinese typography:** Songti SC by default paired with bundled Source Serif 4 for Latin text; selectable Source Han Serif, LXGW WenKai, Kaiti, and PingFang fonts; adjustable font size, line height, paragraph spacing, and tracking.
- **Reading themes:** Warm Paper, Dark, Eye-care Sand, Bean Green, and Plain Paper, with WCAG AA contrast.
- **Multi-format support:** each format parser is compiled as a separate dynamic plugin (`libuly_format_*.dylib`) and loaded lazily only when a book of that format is opened.
- **Focus mode:** `⌥⌘F` hides window chrome and distractions for immersive full-screen reading.
- **Recents & favorites:** the start page lists recently opened books and favorites.
- **EPUB3 save-as / cleanup:** removes scripts, inline styles, remote resources, and other non-conforming content, producing a standard EPUB3 package (`nav.xhtml`, `dcterms:modified`).
- **Smart TXT table of contents:** automatically detects common Chinese chapter patterns, supports custom regex and rule preview, and converts TXT to EPUB3.
- **Reading checkup:** CLI diagnostics for metadata, TOC structure, page geometry, and rendering.
- **Content safety:** HTML/CSS/image/SVG sanitization, strict CSP and local-only resource loading, and size limits on all parsers.
- **Fully offline:** no network request code; fonts and frontend assets are embedded in the executable.

## Supported Formats

| Format | Extensions |
| --- | --- |
| EPUB 2/3 | `.epub` |
| Markdown | `.md` `.markdown` `.mdown` `.mkd` `.mkdn` |
| Plain text | `.txt` `.text` |
| PDF | `.pdf` |
| MOBI / PalmDOC | `.mobi` `.prc` `.azw` |
| AZW3 / KF8 | `.azw3` |
| Word | `.docx` `.doc` |
| WPS | `.wps` `.wpsx` `.wpt` `.wptx` |

> Encrypted/DRM-protected files are not supported. AZW3 only supports standalone KF8 books. Legacy binary `.doc` and `.wps` files show a conversion hint.

## Requirements

- **OS:** macOS 13 or later (PDF rendering relies on PDFKit / CoreGraphics; window and WebView rely on AppKit / WKWebView)
- **Rust:** 1.89 or later (install via [rustup](https://rustup.rs/))
- **Build tools:** Xcode Command Line Tools (`xcode-select --install`)

## Build from Source

Clone the repository and run the following in the project root:

```sh
git clone https://github.com/Gunes001/UlyReader.git
cd UlyReader

# Build the host and all format plugins (the whole workspace is required)
cargo build --release --workspace
```

Build artifacts are written to `target/release/`:

- `ulyreader`: host executable (frontend and fonts are embedded)
- `libuly_format_*.dylib`: format parser plugins

At runtime, the host looks for format plugins in: `ULYREADER_FORMAT_DIR`, `plugins/` next to the executable, the executable's directory, `../Frameworks`, `../Resources`, and so on. Running `target/release/ulyreader` directly or setting `ULYREADER_FORMAT_DIR=target/release` is enough to open all supported formats.

Alternatively, use the packaging script to build the app bundle and standalone executable in one step:

```sh
./packaging/build_app.sh
```

The script builds the whole workspace and outputs:

| Artifact | Description |
| --- | --- |
| `dist/UlyReader.app` | macOS application bundle (plugins in `Contents/Frameworks/`, ad-hoc signed with sandbox entitlements) |
| `dist/ulyreader` | Standalone executable for terminal use |
| `dist/libuly_format_*.dylib` | Format plugins alongside `dist/ulyreader` |

## Usage

### GUI Reader

```sh
# Option 1: run the built executable directly
./dist/ulyreader /path/to/book.epub

# Option 2: open the app bundle (optionally with a book path)
open dist/UlyReader.app
open -a dist/UlyReader.app --args /path/to/book.epub

# Option 3: run from source
cargo run --release --workspace -- /path/to/book.epub
```

When no file is specified, the start page appears; choose a book via **打开文件…** (Open File…, `⌘O`) or drag and drop.

Install the CLI on your `PATH` (default: symlink at `~/.local/bin/ulyreader`):

```sh
./packaging/install_cli.sh
```

### Command-Line Interface

```sh
ulyreader --help                                # show all commands
ulyreader info book.epub                        # title, author, language, section count
ulyreader info --json book.epub                 # JSON output
ulyreader toc book.epub                         # show table of contents
ulyreader toc book.txt --rule cn_chapter --json # TXT TOC rules and detection info
ulyreader toc book.txt --regex '^【(.+)】'        # custom chapter regex
ulyreader text book.epub                        # export the whole book as plain text
ulyreader text book.pdf -s 0                    # extract text from PDF page 0
ulyreader save book.epub -o clean.epub          # clean and save as EPUB3
ulyreader save book.txt -o book-epub3.epub      # convert TXT to EPUB3
ulyreader check book.pdf                        # reading checkup (0 readable / 1 unreadable / 2 arg error)
ulyreader check --json --deep book.pdf          # deep page-by-page check
ulyreader settings                              # view reading settings
ulyreader settings --font wenkai --size 22 --line 2.0 --background warm
ulyreader settings --reset                      # restore defaults
```

### Common Shortcuts

| Action | Shortcut |
| --- | --- |
| Previous / next page | `←` / `→`, `PageUp` / `PageDown`, `Space` / `Shift+Space` |
| Start / end of chapter | `Home` / `End` |
| Open file | `⌘O` |
| Open settings | `⌘,` |
| Save as EPUB3 | `⇧⌘S` |
| Print current chapter | `⌘P` |
| Focus mode | `⌥⌘F` |
| Leave current book / close panel | `Esc` |

## Project Structure

```text
.
├── Cargo.toml                  # workspace and host crate configuration
├── Cargo.lock
├── LICENSE-MIT, LICENSE-APACHE # dual project licenses
├── THIRD_PARTY_NOTICES.md      # third-party font and Rust dependency notices
├── src/                        # Rust host application
│   ├── main.rs, lib.rs
│   ├── cli.rs                  # command-line entry and subcommands
│   ├── app.rs                  # window, menu, WebView, IPC, local protocol
│   ├── formats.rs              # format registry and dynamic plugin loader (dlopen/dlsym)
│   ├── content.rs              # HTML sanitization, image probing, CSS policy
│   ├── check.rs                # reading checkup
│   ├── core.rs                 # re-exports of shared core types
│   ├── library.rs              # recents / favorites persistence
│   └── media.rs                # image and media helpers
├── crates/
│   ├── uly-core/               # format-independent core models, traits, and errors
│   ├── uly-format-api/         # stable C ABI between host and plugins
│   ├── word-convert/           # WordprocessingML → HTML conversion
│   └── formats/
│       ├── epub/               # EPUB 2/3 parser and EPUB3 save
│       ├── markdown/           # Markdown parser
│       ├── txt/                # TXT parser, smart TOC, EPUB3 conversion
│       ├── pdf/                # PDFKit / CoreGraphics rendering
│       ├── mobi/               # MOBI6 / PalmDOC
│       ├── azw3/               # KF8 / AZW3
│       ├── doc/                # DOCX / DOC
│       └── wps/                # WPS documents
├── frontend/                   # embedded frontend pages, styles, scripts, and fonts
│   ├── index.html
│   ├── css/reader.css
│   ├── js/
│   └── fonts/
└── packaging/                  # macOS packaging and installation scripts
    ├── build_app.sh
    ├── install_cli.sh
    ├── Info.plist
    └── UlyReader.entitlements
```

## Fonts & Licenses

The app uses the macOS system font Songti SC by default together with bundled Source Serif 4 for Latin text, and bundles the following open-source fonts as fallbacks or optional choices:

| Font | Source | License | License file |
| --- | --- | --- | --- |
| Source Han Serif CN Regular | [adobe-fonts/source-han-serif](https://github.com/adobe-fonts/source-han-serif) | SIL Open Font License 1.1 | `frontend/fonts/LICENSE-SourceHanSerif-OFL.txt` |
| LXGW WenKai Screen | [lxgw/LxgwWenKai-Screen](https://github.com/lxgw/LxgwWenKai-Screen) | SIL Open Font License 1.1 | `frontend/fonts/LICENSE-LXGWWenKai-OFL.txt` |
| Source Serif 4 | [adobe-fonts/source-serif](https://github.com/adobe-fonts/source-serif) | SIL Open Font License 1.1 | `frontend/fonts/LICENSE-SourceSerif4-OFL.txt` |

Copyright notices, license terms, and sources for all third-party fonts and Rust dependencies used by this project are recorded in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

## License

This project is dual-licensed under MIT or Apache-2.0. See [`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE) for details.

Third-party component licenses and attributions are listed in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

[↑ 简体中文](#zh)
