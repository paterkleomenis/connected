#!/usr/bin/env bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT_DIR="$ROOT_DIR/ios/Connected/Generated/Uniffi"

mkdir -p "$OUT_DIR"

case "$(uname -s)" in
Darwin)
    LIB_EXT="dylib"
    ;;
Linux)
    LIB_EXT="so"
    ;;
*)
    echo "Unsupported host platform for UniFFI generation."
    exit 1
    ;;
esac

echo "Building host FFI library..."
cargo build -p connected-ffi --manifest-path "$ROOT_DIR/Cargo.toml"

LIB_PATH="$ROOT_DIR/target/debug/libconnected_ffi.$LIB_EXT"
if [[ ! -f "$LIB_PATH" ]]; then
    echo "Expected UniFFI metadata library not found: $LIB_PATH"
    exit 1
fi

echo "Generating Swift bindings..."
cargo run -p connected-ffi --features uniffi-bindgen --bin uniffi-bindgen --manifest-path "$ROOT_DIR/Cargo.toml" -- \
    generate \
    --library "$LIB_PATH" \
    --language swift \
    --out-dir "$OUT_DIR" \
    --no-format

perl -0pi -e 's/[ \t]+$//mg; s/\n*\z/\n/' \
    "$OUT_DIR/connected_ffi.swift" \
    "$OUT_DIR/connected_ffiFFI.h" \
    "$OUT_DIR/connected_ffiFFI.modulemap"

echo "Swift bindings generated in $OUT_DIR"
