//! Lets the program run in the non-secure state of a chip with TrustZone, as it does if there is
//! separate firmware for the secure one. This is the least that such firmware has to do.

use core::arch::naked_asm;

#[repr(C)]
struct Vectors {
    /// Not needed, as the code below does not use the stack.
    stack: u32,
    reset: unsafe extern "C" fn() -> !,
}

/// Where the processor starts.
#[used]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".secure_boot.vectors")]
static SECURE_VECTORS: Vectors = Vectors { stack: 0, reset: secure_reset };

/// Makes everything non-secure that the program uses, and starts it.
#[unsafe(naked)]
#[unsafe(link_section = ".secure_boot.code")]
unsafe extern "C" fn secure_reset() -> ! {
    naked_asm!(
        "adr    r0, 5f",
        "1:",
        "ldm    r0!, {{r1, r2}}",
        "cbz    r1, 2f",
        "str    r2, [r1]",
        "b      1b",
        // Each bit stands for 1 KiB of memory, and the address increases by itself. The first bit was
        // part of the table.
        "2:",
        "ldr    r1, 4f",
        "mov    r2, #0xFFFFFFFF",
        "mov    r3, #127",
        "3:",
        "str    r2, [r1]",
        "subs   r3, #1",
        "bne    3b",
        "dsb",
        "isb",
        // Do what the processor does after a reset.
        "mov    r0, #{vectors}",
        "ldr    r1, [r0]",
        ".inst.w 0xf3818888", // msr msp_ns, r1
        "ldr    r1, [r0, #4]",
        "bic    r1, #1",
        ".inst.n 0x470c", // bxns r1

        ".p2align 2",
        "4:",
        ".word  0x5800701C",
        "5:",
        ".word  0xE000EDD0, 2",          // SAU_CTRL: the address decides what is secure
        ".word  0xE000E380, 0xFFFFFFFF", // NVIC_ITNS0: interrupts
        ".word  0xE000ED0C, 0x05FA2000", // AIRCR: HardFault
        ".word  0xE000ED8C, 0x00000C00", // NSACR: FPU
        ".word  0x50080070, 7",          // APBNSPPC0: timers
        ".word  0xE002ED08, {vectors}",  // VTOR_NS
        ".word  0x58007018, 0",          // MPC of the memory: begin with the first block
        ".word  0x5800701C, 0xFFFFFFFC", // all of it, except for this code
        ".word  0, 0",
        vectors = const 0x800,
    )
}
