//! Finds out which kind of processor the kernel is compiled for, as the compiler does not tell.

use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(cortex_m, mainline, armv8m)");

    let target = env::var("TARGET").unwrap();
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "none" {
        return;
    }
    let cfgs: &[&str] = match target.split('-').next() {
        // ARMv6-M: Cortex-M0 and M0+
        Some("thumbv6m") => &["cortex_m"],
        // ARMv7-M: Cortex-M3, M4 and M7
        Some("thumbv7m" | "thumbv7em") => &["cortex_m", "mainline"],
        // ARMv8-M Baseline: Cortex-M23
        Some("thumbv8m.base") => &["cortex_m", "armv8m"],
        // ARMv8-M Mainline: Cortex-M33, M35P, M55 and M85
        Some("thumbv8m.main") => &["cortex_m", "mainline", "armv8m"],
        _ => &[],
    };
    for cfg in cfgs {
        println!("cargo::rustc-cfg={cfg}");
    }
}
