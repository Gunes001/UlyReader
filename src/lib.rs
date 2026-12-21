pub mod app;
pub mod check;
pub mod cli;
pub mod content;
pub mod core;
pub mod formats;
pub mod library;
pub mod media;

/// Command-line entry: GUI by default, headless utilities for info/toc/text/settings.
pub fn run_cli() -> i32 {
    cli::run()
}
