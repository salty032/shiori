#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|s| s == "shiori-maintenance.exe"))
        .unwrap_or(false)
    {
        if let Err(e) = shiori_lib::system::maintenance::run() {
            eprintln!("{e}");
            std::process::exit(if e == "cancelled" { 2 } else { 1 });
        }
        return;
    }
    shiori_lib::run();
}
