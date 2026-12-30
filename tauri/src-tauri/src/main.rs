#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|s| s == "shiori-maintenance.exe"))
        .unwrap_or(false)
    {
        if let Err(e) = shiori_lib::system::maintenance::run() {
            eprintln!("{e}");
            std::process::exit(match e.as_str() {
                "cancelled" => 2,
                "unsupported legacy version" => 3,
                _ if e.starts_with("in use:") => 4,
                _ => 1,
            });
        }
        return;
    }
    shiori_lib::run();
}
