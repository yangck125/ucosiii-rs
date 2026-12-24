# Source this in a shell to use a Rust toolchain of its own for this project. Everything that
# rustup and cargo install or download then goes to `.toolchain`, and nothing to your home
# directory. To get rid of it, delete that directory.
#
#   source tools/env.sh          # use it
#   tools/install-toolchain.sh   # create it

root=$(cd "$(dirname "${BASH_SOURCE[0]:-${(%):-%x}}")/.." && pwd)
export RUSTUP_HOME="$root/.toolchain/rustup"
export CARGO_HOME="$root/.toolchain/cargo"
export MIRI_SYSROOT="$root/.toolchain/miri/sysroot"
export PATH="$CARGO_HOME/bin:$PATH"
unset root
