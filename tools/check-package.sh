#!/bin/bash
# Checks the package that `cargo publish` would upload: builds the example in the README with it, like
# an application that gets the kernel from crates.io, and shows how much memory that takes.

set -eu
cd "$(dirname "$0")/.."
if [ -d .toolchain ]; then
    source tools/env.sh
fi

# This also builds the package itself, for the host and for a microcontroller.
cargo package --allow-dirty --all-features
cargo package --allow-dirty --all-features --target thumbv7em-none-eabihf --no-metadata

package=$(cargo metadata --no-deps --format-version 1 |
    sed 's/.*"name":"\(ucosiii[^"]*\)","version":"\([^"]*\)".*/\1 \2/')
read -r name version <<< "$package"
app=target/package/app
rm -rf $app
mkdir -p $app/src

# Prints the first code block in the README that is in this language.
code_block() {
    awk -v fence="\`\`\`$1" '
        $0 == fence && !found { inside = found = 1; next }
        $0 == "```" { inside = 0 }
        inside' README.md
}

code_block rust > $app/src/main.rs
cat > $app/Cargo.toml << END
[package]
name = "app"
edition = "2024"

[workspace]

$(code_block toml)

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1

[patch.crates-io]
$name = { path = "../$name-$version" }
END
cat > $app/memory.x << END
MEMORY
{
  FLASH : ORIGIN = 0x08000000, LENGTH = 512K
  RAM   : ORIGIN = 0x20000000, LENGTH = 96K
}
END

cd $app
for target in thumbv6m-none-eabi thumbv7em-none-eabihf thumbv8m.main-none-eabihf; do
    export CARGO_TARGET_DIR=target
    RUSTFLAGS="-D warnings -C link-arg=-Tlink.x" cargo build --release --target $target
    size target/$target/release/app 2> /dev/null || true
done
