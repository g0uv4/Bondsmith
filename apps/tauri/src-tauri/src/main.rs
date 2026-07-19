// Windows GUI subsystem: no black console window.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() {
    bondsmiths_tauri_lib::run()
}
