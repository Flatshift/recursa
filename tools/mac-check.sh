#!/bin/sh
# The macOS checks: format, lint, tests, timing floor and kernel timestamps. Run on a Mac before merging;
# CI runs the rest (.github/workflows/ci.yml).
# Usage: tools/mac-check.sh
set -e
cd "$(dirname "$0")/.."
(cd web && npm ci && npm run build)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --release -- -D warnings
cargo test --workspace --release
cargo run -p recursa --release -- calibrate
cargo test -p recursa-engine --release -- --ignored --nocapture stamps_on_the_network
echo "macOS checks passed"
