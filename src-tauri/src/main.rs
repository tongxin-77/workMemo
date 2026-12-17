// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // §17：`workmemo.exe --mcp` = 无窗口的 stdio MCP 服务（不建 Tauri 应用：无窗口、无托盘、不检查更新）
    if std::env::args().skip(1).any(|a| a == "--mcp") {
        std::process::exit(workmemo_lib::mcp::serve_stdio());
    }
    workmemo_lib::run()
}
