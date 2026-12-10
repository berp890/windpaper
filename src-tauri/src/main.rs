// Entry point — prevents an extra console window on Windows
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    windppaper_lib::run()
}
