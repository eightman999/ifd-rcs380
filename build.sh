#!/bin/bash
# aarch64 / x86_64 (stable) + arm64e (nightly, build-std) -> universal dylib -> bundle -> ad-hoc sign
set -u
cd "$(dirname "$0")"
OUT=build; DIST=dist/ifd-rcs380.bundle
rm -rf "$OUT" dist; mkdir -p "$OUT" "$DIST/Contents/MacOS"
SLICES=()
LIB=libifd_rcs380.dylib

cargo build --release --target aarch64-apple-darwin || { echo "aarch64 build failed"; exit 1; }
cp target/aarch64-apple-darwin/release/$LIB "$OUT/arm64.dylib"; SLICES+=("$OUT/arm64.dylib")
cargo build --release --target x86_64-apple-darwin || { echo "x86_64 build failed"; exit 1; }
cp target/x86_64-apple-darwin/release/$LIB "$OUT/x86_64.dylib"; SLICES+=("$OUT/x86_64.dylib")

if cargo +nightly build --release -Zbuild-std=std,panic_abort --target arm64e-apple-darwin; then
  cp target/arm64e-apple-darwin/release/$LIB "$OUT/arm64e.dylib"; SLICES+=("$OUT/arm64e.dylib")
else
  echo "WARN: arm64e build failed (nightly/build-std); continuing without arm64e" >&2
fi

lipo -create "${SLICES[@]}" -output "$DIST/Contents/MacOS/$LIB" || exit 1
install_name_tool -id "@loader_path/$LIB" "$DIST/Contents/MacOS/$LIB" 2>/dev/null
cp Info.plist "$DIST/Contents/Info.plist"
plutil -lint "$DIST/Contents/Info.plist" || exit 1
codesign --force -s - "$DIST/Contents/MacOS/$LIB" || exit 1
codesign --force -s - "$DIST" || exit 1
echo "archs: $(lipo -archs "$DIST/Contents/MacOS/$LIB")"
