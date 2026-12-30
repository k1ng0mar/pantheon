#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
fn main() {
    // First, while single-threaded: agents and tools inherit a PATH that finds `gh`, `node`…
    pantheon_desktop_lib::prepare_environment();
    pantheon_desktop_lib::run()
}
