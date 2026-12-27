#!/bin/bash
# Runs all checks, with the toolchain in `.toolchain` if there is one. The tests on emulated
# processors require qemu-system-arm. With `--miri`, also looks for undefined behaviour, which
# takes a few minutes.

set -eu
cd "$(dirname "$0")/.."
if [ -d .toolchain ]; then
    source tools/env.sh
fi

step() {
    echo
    echo "=== $*"
    "$@"
}

# Runs a command in another directory.
in_dir() {
    (cd "$1" && shift && "$@")
}

targets="thumbv7m-none-eabi thumbv7em-none-eabi thumbv7em-none-eabihf"

step cargo fmt --all --check
step in_dir examples/stm32f401 cargo fmt --check

step cargo clippy --all-targets -- -D warnings
step in_dir examples/stm32f401 cargo clippy -- -D warnings
for target in $targets; do
    step cargo clippy --no-default-features --target $target -- -D warnings
    step in_dir qemu cargo clippy --all-targets --target $target -- -D warnings
done

export RUSTDOCFLAGS="-D warnings"
step cargo doc --no-deps
step cargo doc --no-deps --target thumbv7em-none-eabihf

step cargo test
step env UCOSIII_PRIORITY_LEVELS=256 UCOSIII_TICK_HZ=100 UCOSIII_TIME_SLICE=3 \
    UCOSIII_STACK_GUARD=0 cargo test
step env UCOSIII_PRIORITY_LEVELS=40 UCOSIII_TICK_HZ=32768 UCOSIII_STACK_GUARD=256 cargo test

for ceiling in 0 64; do
    export UCOSIII_IRQ_CEILING=$ceiling
    for target in $targets; do
        step in_dir qemu cargo test --target $target
        step in_dir qemu cargo test --target $target --release
    done
    step in_dir qemu env MACHINE=mps2-an500 cargo test --release
done
unset UCOSIII_IRQ_CEILING

# Everything that matters to the detection of stack overflows.
step in_dir qemu env MPU=no cargo test --release --target thumbv7m-none-eabi
step in_dir qemu env MPU=no cargo test --release
step in_dir qemu env MPU=no MACHINE=mps2-an500 cargo test --release
for guard in 0 128; do
    step in_dir qemu env UCOSIII_STACK_GUARD=$guard cargo test --release
done
step in_dir qemu cargo clippy --no-default-features --all-targets -- -D warnings
step in_dir qemu cargo test --no-default-features --release

step in_dir qemu cargo bench
step in_dir examples/stm32f401 cargo build --release

if [ "${1-}" = --miri ]; then
    step tools/miri.sh
fi

echo
echo "All checks have passed."
