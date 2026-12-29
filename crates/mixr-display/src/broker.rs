#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    mixr_display::run_service()
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Windows is required for MIXR display leases.");
}
