#!/bin/sh
# Build UlyReader.app (release) plus a standalone CLI executable dist/ulyreader.
# Format parsers are compiled as separate dynamic libraries and loaded lazily on
# open; they are bundled into Contents/Frameworks (app) and next to the CLI.
# Output:
#   dist/UlyReader.app                    sandboxed app bundle (Info.plist + ad-hoc entitlements)
#   dist/ulyreader                        CLI executable for terminal use
#   dist/libuly_format_*.dylib            format plugins (lazy-loaded)
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
cargo build --release --workspace --manifest-path "$ROOT/Cargo.toml"
mkdir -p "$ROOT/dist"
APP="$ROOT/dist/UlyReader.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks"
cp "$ROOT/target/release/ulyreader" "$APP/Contents/MacOS/UlyReader"
cp "$ROOT/packaging/Info.plist" "$APP/Contents/Info.plist"
cp "$ROOT"/target/release/libuly_format_*.dylib "$APP/Contents/Frameworks/"
chmod +x "$APP/Contents/MacOS/UlyReader"
if command -v codesign >/dev/null 2>&1; then
  if codesign --force --deep --sign - --entitlements "$ROOT/packaging/UlyReader.entitlements" "$APP" 2>/dev/null; then
    echo "Ad-hoc signed with sandbox entitlements."
  else
    echo "Warning: ad-hoc codesign failed; the bundle is unsigned." >&2
  fi
fi
# Standalone executable (unsigned, unsandboxed; same binary + CLI entry point).
cp "$ROOT/target/release/ulyreader" "$ROOT/dist/ulyreader"
cp "$ROOT"/target/release/libuly_format_*.dylib "$ROOT/dist/"
chmod +x "$ROOT/dist/ulyreader"
codesign --force --sign - "$ROOT/dist/ulyreader" 2>/dev/null || true
for lib in "$ROOT"/dist/libuly_format_*.dylib; do
  codesign --force --sign - "$lib" 2>/dev/null || true
done
echo "Built $APP"
echo "Built $ROOT/dist/ulyreader"
echo "Run GUI:  open \"$APP\"   or   \"$ROOT/dist/ulyreader\" book.epub"
echo "CLI help: \"$ROOT/dist/ulyreader\" --help"
echo "Install on PATH: packaging/install_cli.sh"
