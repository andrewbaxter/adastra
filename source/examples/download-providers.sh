#!/bin/sh
set -e
cd "$(dirname "$0")/.."
cargo run -q -p exterra-adastra --bin exterra-adastra-download -- --lock examples/adastra-lock.json --signers examples/adastra-signers.json --download-to examples/providers
