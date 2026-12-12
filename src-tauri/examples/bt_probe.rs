// Diagnostic: print the Bluetooth devices and battery levels the backend sees.
#[cfg(windows)]
fn main() {
    match windppaper_lib::bluetooth::list_devices() {
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
        Err(e) => eprintln!("error: {e}"),
    }
}

#[cfg(not(windows))]
fn main() {}
