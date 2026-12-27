#!/bin/sh
# Runs a program on the board that it was built for: the one that the variable BOARD names, or one
# that suits the architecture. `build.rs` makes the same choice. Cargo calls this with the path of the
# program and some arguments that are of no interest here.
#
# With MPU=no, the emulated processor does not have an MPU. The real boards require probe-rs 0.25, which
# is the first version that prints the output of the tests.

if [ -z "${BOARD-}" ]; then
    case "$1" in
        */thumbv6m-*) BOARD=microbit ;;    # Cortex-M0
        */thumbv7m-*) BOARD=mps2-an385 ;;  # Cortex-M3
        */thumbv7em-*) BOARD=mps2-an386 ;; # Cortex-M4F
        *) BOARD=mps2-an505 ;;             # Cortex-M33
    esac
fi

options=
case "$BOARD" in
    nucleo-f401re) exec probe-rs run --chip STM32F401RETx --connect-under-reset "$1" ;;
    microbit) options="-global nrf51-soc.sram-size=0x20000" ;;
esac
if [ "${MPU-}" = no ]; then
    for cpu in cortex-m3 cortex-m4 cortex-m7; do
        options="$options -global $cpu-arm-cpu.has-mpu=off"
    done
fi

# With `icount`, every instruction takes one nanosecond, which makes all runs identical.
exec timeout 60 qemu-system-arm -M "${BOARD%-nonsecure}" -nographic \
    -semihosting-config enable=on,target=native -icount shift=0,sleep=off $options -kernel "$1"
