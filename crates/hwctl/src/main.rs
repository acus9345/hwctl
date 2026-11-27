//! Unified CLI binary for `hwctl` (implemented in Slice S6).

fn main() {
    println!(
        "hwctl {} (workspace scaffold ready)",
        env!("CARGO_PKG_VERSION")
    );
}
