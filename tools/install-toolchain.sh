#!/bin/bash
# Installs what is needed to build and test this project into `.toolchain` (1.2 GB), leaving any
# other Rust installation alone. Requires rustup itself. With `--miri`, also installs a nightly
# toolchain to check the tests for undefined behaviour (another 800 MB).
#
# To download from a mirror, set RUSTUP_DIST_SERVER and RUSTUP_UPDATE_ROOT.

set -eu
source "$(dirname "$0")/env.sh"

version=1.90.0
rustup toolchain install $version --no-self-update --profile minimal \
    --component rustfmt,clippy \
    --target thumbv6m-none-eabi,thumbv7m-none-eabi,thumbv7em-none-eabi,thumbv7em-none-eabihf \
    --target thumbv8m.base-none-eabi,thumbv8m.main-none-eabi,thumbv8m.main-none-eabihf
rustup default $version

if [ "${1-}" = --miri ]; then
    rustup toolchain install nightly --no-self-update --profile minimal --component miri,rust-src
    cargo +nightly miri setup
fi
