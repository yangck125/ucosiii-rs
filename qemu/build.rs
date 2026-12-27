//! Prepares the programs for the board on which they are going to run: the one that the variable
//! `BOARD` names, or one that suits the architecture. `run.sh` makes the same choice.

use std::{env, fs, path::PathBuf};

/// The part of the memory that the programs can use, except for the stack guards etc.
struct Memory {
    flash: &'static str,
    ram: &'static str,
}

const MPS2: Memory =
    Memory { flash: "ORIGIN = 0x00000000, LENGTH = 4M", ram: "ORIGIN = 0x20000000, LENGTH = 4M" };
/// More RAM than a real one has. The script tells QEMU to provide it.
const MICROBIT: Memory = Memory {
    flash: "ORIGIN = 0x00000000, LENGTH = 256K",
    ram: "ORIGIN = 0x20000000, LENGTH = 128K",
};
const AN505_SECURE: Memory =
    Memory { flash: "ORIGIN = 0x10000000, LENGTH = 2M", ram: "ORIGIN = 0x38000000, LENGTH = 2M" };
/// All of this is in the same memory, half of which serves as RAM. The first 2 KiB remain secure.
const AN505_NONSECURE: Memory = Memory {
    flash: "ORIGIN = 0x00000800, LENGTH = 2046K",
    ram: "ORIGIN = 0x00200000, LENGTH = 2M",
};
const STM32F401: Memory = Memory {
    flash: "ORIGIN = 0x08000000, LENGTH = 512K",
    ram: "ORIGIN = 0x20000000, LENGTH = 96K",
};

/// What runs first if the program itself is not secure, see `src/nonsecure.rs`.
const SECURE_BOOT: &str = "
EXTERN(SECURE_VECTORS);
MEMORY { SECURE : ORIGIN = 0x10000000, LENGTH = 2K }
SECTIONS
{
  .secure_boot : { KEEP(*(.secure_boot.vectors)); KEEP(*(.secure_boot.code)); } > SECURE
} INSERT BEFORE .vector_table;
";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=BOARD");

    let target = env::var("TARGET").unwrap();
    let architecture = target.split('-').next().unwrap();
    let default_board = match architecture {
        "thumbv6m" => "microbit",
        "thumbv7m" => "mps2-an385",
        "thumbv7em" => "mps2-an386",
        _ => "mps2-an505",
    };
    let board = env::var("BOARD").unwrap_or(default_board.into());
    let (chip, memory) = match board.as_str() {
        "microbit" => ("nrf51", MICROBIT),
        "mps2-an385" | "mps2-an386" | "mps2-an500" => ("mps2", MPS2),
        "mps2-an505" => ("mps2_secure", AN505_SECURE),
        "mps2-an505-nonsecure" => ("mps2_nonsecure", AN505_NONSECURE),
        "netduinoplus2" => ("stm32f405", STM32F401),
        "nucleo-f401re" => ("stm32f401", STM32F401),
        _ => panic!("unknown board '{board}'"),
    };
    println!(
        "cargo::rustc-check-cfg=cfg(chip, values(\"nrf51\", \"mps2\", \"mps2_secure\", \
         \"mps2_nonsecure\", \"stm32f405\", \"stm32f401\"))"
    );
    println!("cargo::rustc-cfg=chip=\"{chip}\"");

    // Whether this is one of the more capable architectures.
    println!("cargo::rustc-check-cfg=cfg(mainline, armv8m)");
    if !matches!(architecture, "thumbv6m" | "thumbv8m.base") {
        println!("cargo::rustc-cfg=mainline");
    }
    if architecture.starts_with("thumbv8m") {
        println!("cargo::rustc-cfg=armv8m");
    }

    let Memory { flash, ram } = memory;
    let mut script = format!("MEMORY\n{{\n  FLASH : {flash}\n  RAM : {ram}\n}}\n");
    if chip == "mps2_nonsecure" {
        script += SECURE_BOOT;
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    fs::write(out_dir.join("memory.x"), script).unwrap();
    println!("cargo::rustc-link-search={}", out_dir.display());
    println!("cargo::rustc-link-arg-tests=-Tlink.x");
    println!("cargo::rustc-link-arg-benches=-Tlink.x");
}
