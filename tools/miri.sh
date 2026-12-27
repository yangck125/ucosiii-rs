#!/bin/bash
# Runs the tests in Miri, which notices undefined behaviour. This takes a few minutes, and requires
# `tools/install-toolchain.sh --miri`.

set -eu
cd "$(dirname "$0")/.."
if [ -d .toolchain ]; then
    source tools/env.sh
fi

# Everything is much slower in Miri, so a few random operations have to do.
export STRESS_SEEDS=0..2 MIRIFLAGS=-Zmiri-env-forward=STRESS_SEEDS
cargo +nightly miri test --tests --features embedded-hal
