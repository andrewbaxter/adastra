#!/bin/sh
set -e
cd "$(dirname "$0")/.."
want=hashicorp/google@8.12.0
if [ "$(cat examples/providers/google.ref 2>/dev/null)" != "$want" ]; then
    cargo run -q -p exterra-adastra --bin exterra-adastra-download -- --out examples/providers/google "$want"
    echo "$want" > examples/providers/google.ref
fi
