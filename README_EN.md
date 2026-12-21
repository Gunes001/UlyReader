# UlyReader

[中文](README.md) | English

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
