#!/bin/sh
# Runs a program in QEMU, on a machine that suits it unless MACHINE is set. Cargo calls this with
# the path of the program and some arguments that are of no interest here.

case "$1" in
    */instructions-*) machine=netduinoplus2 ;; # Cortex-M4F, and a timer that runs at 1 GHz
    */thumbv7m-none-eabi/*) machine=mps2-an385 ;; # Cortex-M3
    *) machine=mps2-an386 ;; # Cortex-M4F; there is also mps2-an500 with a Cortex-M7
esac

# With `icount`, every instruction takes one nanosecond, which makes all runs identical.
exec timeout 60 qemu-system-arm -M "${MACHINE:-$machine}" -nographic \
    -semihosting-config enable=on,target=native -icount shift=0,sleep=off -kernel "$1"
