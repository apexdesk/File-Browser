#!/usr/bin/env bash
# Compila la propia aplicación a WebAssembly y la deja en server/webui/ para que el servidor la embeba.
# Requiere: rustup target add wasm32-unknown-unknown y wasm-bindgen-cli 0.2.128 (misma versión que la biblioteca).
#
# Salen dos variantes:
# - filebrowser_web: sin hilos; funciona en cualquier página (también por HTTP en la red local).
# - filebrowser_mt: con hilos de verdad (Web Workers con memoria compartida). El navegador sólo la deja
#   usar en una página aislada (HTTPS o localhost); boot.js la elige cuando puede. Necesita además
#   `rustup component add rust-src` (la biblioteca estándar se recompila con `+atomics`).
#   WEB_THREADS=0 la omite.
set -euo pipefail
cd "$(dirname "$0")/.."
PROFILE="${PROFILE:-web}"
cargo build -p filebrowser --lib --target wasm32-unknown-unknown --profile "$PROFILE"
wasm-bindgen --target web --no-typescript --out-dir server/webui --out-name filebrowser_web "target/wasm32-unknown-unknown/$PROFILE/filebrowser.wasm"
if command -v wasm-opt >/dev/null; then wasm-opt -Oz -o server/webui/filebrowser_web_bg.wasm server/webui/filebrowser_web_bg.wasm; fi

rm -f server/webui/filebrowser_mt.js server/webui/filebrowser_mt_bg.wasm
if [ "${WEB_THREADS:-1}" != 0 ]; then
  # `-Z build-std` en la toolchain estable (RUSTC_BOOTSTRAP): la misma versión de Rust que el resto.
  # Memoria compartida de hasta 4 GiB (sin hilos, wasm32 ya puede llegar a eso); con panic=abort,
  # que es como viene la biblioteca estándar del navegador.
  PANIC_VAR="CARGO_PROFILE_$(echo "$PROFILE" | tr '[:lower:]-' '[:upper:]_')_PANIC"
  env RUSTC_BOOTSTRAP=1 "$PANIC_VAR=abort" \
    RUSTFLAGS="-C target-feature=+atomics,+bulk-memory,+mutable-globals -C link-arg=--shared-memory -C link-arg=--max-memory=4294967296 -C link-arg=--import-memory -C link-arg=--export=__wasm_init_tls -C link-arg=--export=__tls_size -C link-arg=--export=__tls_align -C link-arg=--export=__tls_base" \
    cargo build -p filebrowser --lib --target wasm32-unknown-unknown --profile "$PROFILE" \
      -Z build-std=panic_abort,std --target-dir target/web-mt
  wasm-bindgen --target web --no-typescript --out-dir server/webui --out-name filebrowser_mt "target/web-mt/wasm32-unknown-unknown/$PROFILE/filebrowser.wasm"
  if command -v wasm-opt >/dev/null; then wasm-opt -Oz --enable-threads --enable-bulk-memory -o server/webui/filebrowser_mt_bg.wasm server/webui/filebrowser_mt_bg.wasm; fi
fi
ls -la server/webui
echo "Ahora: cargo build --release -p filebrowser-server"
