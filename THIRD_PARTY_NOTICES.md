# 第三方组件与许可声明 / Third-Party Notices

UlyReader 本身的源代码采用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 双许可协议。
本项目在构建与分发过程中使用了下列第三方字体和 Rust 依赖，它们分别遵循各自的许可协议。

## 内置字体 / Bundled Fonts

以下字体文件位于 `frontend/fonts/`，并在构建时嵌入到可执行文件中。每个字体均按其 SIL Open Font License 1.1 要求随附完整的许可文本与版权声明。

| 字体 | 版权声明 | 来源 | 许可 | 许可文件 |
| --- | --- | --- | --- | --- |
| 思源宋体 CN Regular (Source Han Serif CN) | Copyright 2017-2022 Adobe (http://www.adobe.com/), with Reserved Font Name 'Source'. | <https://github.com/adobe-fonts/source-han-serif> | SIL Open Font License 1.1 | [`frontend/fonts/LICENSE-SourceHanSerif-OFL.txt`](frontend/fonts/LICENSE-SourceHanSerif-OFL.txt) |
| 霞鹜文楷屏幕阅读版 (LXGW WenKai Screen) v1.530 | Copyright 2021-2026 LXGW; Copyright 2022-2026 LXGW (LxgwWenKaiGB); Copyright 2020 The Klee Project Authors. | <https://github.com/lxgw/LxgwWenKai-Screen> | SIL Open Font License 1.1 | [`frontend/fonts/LICENSE-LXGWWenKai-OFL.txt`](frontend/fonts/LICENSE-LXGWWenKai-OFL.txt) |
| Source Serif 4（Regular / Italic / Bold / Bold Italic） | Copyright 2014-2023 Adobe (http://www.adobe.com/), with Reserved Font Name 'Source'. All Rights Reserved. | <https://github.com/adobe-fonts/source-serif> | SIL Open Font License 1.1 | [`frontend/fonts/LICENSE-SourceSerif4-OFL.txt`](frontend/fonts/LICENSE-SourceSerif4-OFL.txt) |

> 说明：宋体-简（Songti SC）、楷体-简（Kaiti SC）、苹方-简（PingFang SC）为 macOS 系统字体，不由本项目分发。

## Rust 依赖 / Rust Dependencies

以下为各 workspace crate 直接引用的第三方 Rust crate。版本号以 [`Cargo.lock`](Cargo.lock) 为准，完整版权与许可文本可在对应 crate 源码包（`~/.cargo/registry/src/` 或 crates.io）中查阅。所有传递依赖及其解析版本同样记录在 `Cargo.lock` 中，各自遵循其 crate 元数据声明的许可协议。

| Crate | 版本 | 许可 | 仓库 |
| --- | --- | --- | --- |
| `ammonia` | 4.2.6 | MIT OR Apache-2.0 | <https://github.com/rust-ammonia/ammonia> |
| `block2` | 0.6.2 | MIT | <https://github.com/madsmtm/objc2> |
| `cssparser` | 0.38.0 | MPL-2.0 | <https://github.com/servo/rust-cssparser> |
| `encoding_rs` | 0.8.44 | (Apache-2.0 OR MIT) AND BSD-3-Clause | <https://github.com/hsivonen/encoding_rs> |
| `image` | 0.25.10 | MIT OR Apache-2.0 | <https://github.com/image-rs/image> |
| `latex2mathml` | 0.2.3 | MIT | <https://github.com/osanshouo/latex2mathml> |
| `lol_html` | 3.0.3 | BSD-3-Clause | <https://github.com/cloudflare/lol-html> |
| `muda` | 0.22.2 | Apache-2.0 OR MIT | <https://github.com/tauri-apps/muda> |
| `objc2` | 0.6.5 | MIT | <https://github.com/madsmtm/objc2> |
| `objc2-app-kit` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | <https://github.com/madsmtm/objc2> |
| `objc2-core-foundation` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | <https://github.com/madsmtm/objc2> |
| `objc2-core-graphics` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | <https://github.com/madsmtm/objc2> |
| `objc2-foundation` | 0.3.2 | MIT | <https://github.com/madsmtm/objc2> |
| `objc2-pdf-kit` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | <https://github.com/madsmtm/objc2> |
| `objc2-web-kit` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | <https://github.com/madsmtm/objc2> |
| `percent-encoding` | 2.3.2 | MIT OR Apache-2.0 | <https://github.com/servo/rust-url/> |
| `pulldown-cmark` | 0.13.6 | MIT | <https://github.com/raphlinus/pulldown-cmark> |
| `regex` | 1.13.2 | MIT OR Apache-2.0 | <https://github.com/rust-lang/regex> |
| `rfd` | 0.15.4 | MIT | <https://github.com/PolyMeilex/rfd> |
| `roxmltree` | 0.21.3 | MIT OR Apache-2.0 | <https://github.com/RazrFalcon/roxmltree> |
| `serde` | 1.0.230 | MIT OR Apache-2.0 | <https://github.com/serde-rs/serde> |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 | <https://github.com/serde-rs/json> |
| `tao` | 0.38.0 | Apache-2.0 | <https://github.com/tauri-apps/tao> |
| `thiserror` | 2.0.21 | MIT OR Apache-2.0 | <https://github.com/dtolnay/thiserror> |
| `wry` | 0.58.2 | Apache-2.0 OR MIT | <https://github.com/tauri-apps/wry> |
| `zip` | 9.9.0 | MIT | <https://github.com/zip-rs/zip2> |

## 使用与再分发注意事项

- 根据 Apache-2.0 与 MIT 许可要求，再分发本项目的二进制或源码时应保留根目录下的 `LICENSE-MIT`、`LICENSE-APACHE` 及本声明文件。
- 根据 SIL Open Font License 1.1 要求，随附字体分发时应保留 `frontend/fonts/LICENSE-*.txt` 许可文本与版权声明。
- 对第三方 crate 的修改（如有）应遵循其各自许可协议；本项目未修改上述第三方 crate 的源代码。
- 若调整依赖版本，请同步更新本文件及 `Cargo.lock`。
