#!/usr/bin/env bash
# Build the order book for wasm32 and embed it in ../engine.html.
#   rustup target add wasm32-unknown-unknown   (once)
#   ./build.sh
set -euo pipefail
cd "$(dirname "$0")"
cargo test --release --quiet
cargo build --release --target wasm32-unknown-unknown --quiet
python3 - <<'EOF'
import base64, re, pathlib
wasm = pathlib.Path('target/wasm32-unknown-unknown/release/book.wasm').read_bytes()
page = pathlib.Path('../engine.html')
html = page.read_text()
b64 = base64.b64encode(wasm).decode()
html, n = re.subn(r'<!--wasm-->.*?<!--/wasm-->', lambda m: f'<!--wasm-->{b64}<!--/wasm-->', html, flags=re.S)
assert n == 1, 'wasm marker not found'
page.write_text(html)
print(f'embedded {len(wasm)} bytes of wasm into {page}')
EOF
