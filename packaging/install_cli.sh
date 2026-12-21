#!/bin/sh
# Install the standalone ulyreader executable on PATH (default: ~/.local/bin).
# The lazy-loaded format plugins (libuly_format_*.dylib) stay next to
# dist/ulyreader; the loader resolves the symlink to find them.
# Usage: packaging/install_cli.sh [TARGET_DIR]
#   packaging/install_cli.sh                -> symlink ~/.local/bin/ulyreader
#   sudo packaging/install_cli.sh /usr/local/bin
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BIN="$ROOT/dist/ulyreader"
if [ ! -x "$BIN" ]; then
  "$ROOT/packaging/build_app.sh"
fi
TARGET=${1:-"$HOME/.local/bin"}
mkdir -p "$TARGET"
ln -sf "$BIN" "$TARGET/ulyreader"
echo "Installed: $TARGET/ulyreader -> $BIN"
case ":${PATH:-}:" in
  *":$TARGET:"*) ;;
  *)
    echo "提示：$TARGET 不在当前 PATH 中。可加入 shell 配置，例如："
    echo "  export PATH=\"$TARGET:\$PATH\""
    ;;
esac
echo "测试：ulyreader --version && ulyreader info \"/path/to/book.epub\""
