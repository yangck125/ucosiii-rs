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

# One for each architecture, and for some of them also a variant that does or does not use the FPU.
targets="thumbv6m-none-eabi thumbv7m-none-eabi thumbv7em-none-eabi thumbv7em-none-eabihf
    thumbv8m.base-none-eabi thumbv8m.main-none-eabi thumbv8m.main-none-eabihf"

# Those that can mask interrupts selectively.
mainline_targets="thumbv7m-none-eabi thumbv7em-none-eabi thumbv7em-none-eabihf
    thumbv8m.main-none-eabihf"

step cargo fmt --all --check
step in_dir examples/stm32f401 cargo fmt --check

step cargo clippy --all-targets --all-features -- -D warnings
step cargo clippy --all-targets -- -D warnings
step in_dir examples/stm32f401 cargo clippy -- -D warnings
for target in $targets; do
    step cargo clippy --all-features --target $target -- -D warnings
    step cargo clippy --no-default-features --target $target -- -D warnings
    step cargo clippy --no-default-features --features embedded-hal --target $target -- -D warnings
    step in_dir qemu cargo clippy --all-targets --target $target -- -D warnings
done

export RUSTDOCFLAGS="-D warnings"
step cargo doc --no-deps --all-features
step cargo doc --no-deps --all-features --target thumbv7em-none-eabihf

step cargo test --features embedded-hal
step env UCOSIII_PRIORITY_LEVELS=256 UCOSIII_TICK_HZ=100 UCOSIII_TIME_SLICE=3 \
    UCOSIII_STACK_GUARD=0 cargo test --features embedded-hal
step env UCOSIII_PRIORITY_LEVELS=40 UCOSIII_TICK_HZ=32768 UCOSIII_STACK_GUARD=256 \
    cargo test --features embedded-hal

# Runs the tests on an emulated board.
on_board() {
    local board=$1 target=$2
    shift 2
    step in_dir qemu env BOARD=$board "$@" cargo test --release --target $target
}

for target in $targets; do
    step in_dir qemu cargo test --target $target
    step in_dir qemu cargo test --target $target --release
done
on_board mps2-an500 thumbv7em-none-eabihf
on_board netduinoplus2 thumbv7em-none-eabihf
on_board mps2-an505-nonsecure thumbv8m.main-none-eabihf

for target in $mainline_targets; do
    step in_dir qemu env UCOSIII_IRQ_CEILING=64 cargo test --target $target
    step in_dir qemu env UCOSIII_IRQ_CEILING=64 cargo test --target $target --release
done
on_board mps2-an500 thumbv7em-none-eabihf UCOSIII_IRQ_CEILING=64

# Everything that matters to the detection of stack overflows.
on_board mps2-an385 thumbv7m-none-eabi MPU=no
on_board mps2-an386 thumbv7em-none-eabihf MPU=no
on_board mps2-an500 thumbv7em-none-eabihf MPU=no
for guard in 0 128; do
    on_board mps2-an386 thumbv7em-none-eabihf UCOSIII_STACK_GUARD=$guard
done
for target in thumbv6m-none-eabi thumbv7em-none-eabihf thumbv8m.main-none-eabihf; do
    step in_dir qemu cargo clippy --no-default-features --all-targets --target $target -- -D warnings
    step in_dir qemu cargo test --no-default-features --release --target $target
done

for target in thumbv6m-none-eabi thumbv7em-none-eabihf thumbv8m.main-none-eabihf; do
    step in_dir qemu cargo bench --target $target
done
step in_dir examples/stm32f401 cargo build --release

if [ "${1-}" = --miri ]; then
    step tools/miri.sh
fi

echo
echo "All checks have passed."
