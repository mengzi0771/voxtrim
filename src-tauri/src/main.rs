// Windows 发布版以窗口子系统启动，避免弹出多余的控制台窗口；调试版保留控制台便于排障。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 按 AGENTS.md 第 6.1 节：生产路径禁止 .unwrap() / .expect() / panic!()。
    // 启动失败时打印可排障信息并以非零码退出，交由操作系统与安装器感知。
    if let Err(error) = voxtrim_lib::run() {
        eprintln!("[VoxTrim] 应用启动失败：{error}");
        std::process::exit(1);
    }
}
