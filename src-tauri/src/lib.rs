#![allow(non_snake_case)]
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tauri::Emitter;
use tauri::Manager;

/// 是否允许真正关闭主窗口。
/// 前端完成「保存 / 不保存 / 取消」确认后由 exit_app 置位；
/// 未置位时 CloseRequested 会阻止关闭，避免未保存内容被静默丢弃（点 X / Alt+F4）。
static ALLOW_CLOSE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct Config {
    pub theme: Option<String>,
    pub zoom: Option<f64>,
    pub last_dir: Option<String>,
    pub last_file: Option<String>,
    pub window_state: Option<String>,
    /// 编辑区宽度百分比（分隔条位置），重启后恢复
    pub pane_ratio: Option<f64>,
    /// 纯阅读模式：true = viewer（隐藏编辑界面），None/false = 全功能。重启保持
    pub viewer_mode: Option<bool>,
}

/// 配置文件位置：exe 自身目录下存在 config.json 时优先使用它（便携模式，读写同地），
/// 否则回退到系统应用配置目录（Windows 下为 %APPDATA%\com.md-editor.app\config.json）。
fn config_path(app: &tauri::AppHandle) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("config.json");
            if local.exists() {
                return local;
            }
        }
    }
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("config.json")
}

fn do_load_config(app: &tauri::AppHandle) -> Config {
    let path = config_path(app);
    match fs::read_to_string(&path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => Config::default(),
    }
}

fn do_save_config(app: &tauri::AppHandle, cfg: &Config) -> Result<(), String> {
    let path = config_path(app);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| e.to_string())
}

#[tauri::command]
fn load_config(app: tauri::AppHandle) -> Config {
    do_load_config(&app)
}

#[tauri::command]
fn save_config(app: tauri::AppHandle, config: Config) -> Result<(), String> {
    // 如果传入的 window_state 为空，保留已存在的值（window_state 由 Rust 端 CloseRequested 管理）
    let mut merged = config;
    if merged.window_state.is_none() {
        merged.window_state = do_load_config(&app).window_state;
    }
    do_save_config(&app, &merged)
}

#[derive(Debug, Serialize)]
pub struct FileResult {
    pub path: String,
    pub content: String,
    pub filename: String,
}

#[tauri::command]
async fn read_file_at_path(path: String) -> Result<FileResult, String> {
    let path_buf = PathBuf::from(&path);
    let content = fs::read_to_string(&path_buf).map_err(|e| e.to_string())?;
    let filename = path_buf
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Untitled")
        .to_string();
    Ok(FileResult {
        path: path_buf.to_string_lossy().to_string(),
        content,
        filename,
    })
}

#[tauri::command]
fn get_cli_file() -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.get(1).cloned()
}

/// 归一化路径（解析 . 和 ..，统一 / 分隔），返回不含尾斜杠的规范化字符串。
fn normalize_path(p: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for seg in p.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            _ => out.push(seg.to_string()),
        }
    }
    out.join("/")
}

/// 判断 path 是否在 base_dir 目录内（服务端路径包含校验，防止 ../ 逃逸）。
fn is_path_within(base_dir: &str, path: &str) -> bool {
    if base_dir.is_empty() {
        return false;
    }
    let b = normalize_path(base_dir).trim_end_matches('/').to_string();
    let a = normalize_path(path);
    a == b || a.starts_with(&format!("{b}/"))
}

#[tauri::command]
async fn resolve_image(path: String, base_dir: String) -> Result<String, String> {
    // fs::read + base64 是阻塞 IO，放到阻塞线程池，避免卡住主线程（UI）
    tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        // 服务端路径包含校验：path 必须位于 base_dir 内（不信任渲染层的检查）
        if !is_path_within(&base_dir, &path) {
            return Err("图片路径超出文档目录范围".to_string());
        }
        // 仅允许读取常见图片扩展名，防止该命令被用作任意文件读取原语
        let ext = Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        const ALLOWED_EXT: [&str; 7] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"];
        if !ALLOWED_EXT.contains(&ext.as_str()) {
            return Err(format!("仅支持读取图片文件，拒绝访问: {ext}"));
        }

        // 限制文件大小，防止超大图片撑爆内存和 IPC 传输
        const MAX_IMAGE_SIZE: u64 = 50 * 1024 * 1024;
        let meta = fs::metadata(&path).map_err(|e| format!("读取图片信息失败: {e}"))?;
        if meta.len() > MAX_IMAGE_SIZE {
            return Err(format!("图片文件过大（>50MB）：{}", meta.len() / 1024 / 1024));
        }

        let data = fs::read(&path).map_err(|e| format!("读取图片失败: {e}"))?;
        let mime = match ext.as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "bmp" => "image/bmp",
            "svg" => "image/svg+xml",
            _ => "image/png",
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
        Ok(format!("data:{mime};base64,{b64}"))
    })
    .await
    .map_err(|e| format!("图片解析任务失败: {e}"))?
}

#[tauri::command]
async fn open_file_dialog(app: tauri::AppHandle) -> Result<Option<FileResult>, String> {
    use tauri_plugin_dialog::DialogExt;

    let cfg = do_load_config(&app);
    let initial_dir = cfg.last_dir.clone().unwrap_or_default();

    let result = app
        .dialog()
        .file()
        .add_filter("Markdown files", &["md", "txt"])
        .add_filter("All files", &["*"])
        .set_directory(initial_dir)
        .blocking_pick_file();

    match result {
        Some(path) => {
            let path_buf = path.into_path().map_err(|e| e.to_string())?;
            let content = fs::read_to_string(&path_buf).map_err(|e| e.to_string())?;
            let filename = path_buf
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Untitled")
                .to_string();
            let dir = path_buf
                .parent()
                .and_then(|p| p.to_str())
                .unwrap_or("")
                .to_string();

            let mut new_cfg = cfg;
            new_cfg.last_dir = Some(dir);
            do_save_config(&app, &new_cfg)?;

            Ok(Some(FileResult {
                path: path_buf.to_string_lossy().to_string(),
                content,
                filename,
            }))
        }
        None => Ok(None),
    }
}

#[tauri::command]
async fn write_file(path: String, content: String) -> Result<(), String> {
    fs::write(&path, &content).map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_file_dialog(
    app: tauri::AppHandle,
    content: String,
    suggested_name: String,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;

    let cfg = do_load_config(&app);
    let initial_dir = cfg.last_dir.clone().unwrap_or_default();

    let result = app
        .dialog()
        .file()
        .add_filter("Markdown files", &["md"])
        .add_filter("All files", &["*"])
        .set_directory(initial_dir)
        .set_file_name(suggested_name)
        .blocking_save_file();

    match result {
        Some(path) => {
            let path_buf = path.into_path().map_err(|e| e.to_string())?;
            fs::write(&path_buf, &content).map_err(|e| e.to_string())?;

            let dir = path_buf
                .parent()
                .and_then(|p| p.to_str())
                .unwrap_or("")
                .to_string();
            let mut new_cfg = cfg;
            new_cfg.last_dir = Some(dir);
            do_save_config(&app, &new_cfg)?;

            Ok(Some(path_buf.to_string_lossy().to_string()))
        }
        None => Ok(None),
    }
}

#[tauri::command]
async fn save_binary_file_dialog(
    app: tauri::AppHandle,
    data: Vec<u8>,
    suggested_name: String,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    use std::io::Write;

    let cfg = do_load_config(&app);
    let initial_dir = cfg.last_dir.clone().unwrap_or_default();

    let result = app
        .dialog()
        .file()
        .add_filter("PDF files", &["pdf"])
        .set_directory(initial_dir)
        .set_file_name(suggested_name)
        .blocking_save_file();

    match result {
        Some(path) => {
            let path_buf = path.into_path().map_err(|e| e.to_string())?;
            let mut file = fs::File::create(&path_buf).map_err(|e| e.to_string())?;
            file.write_all(&data).map_err(|e| e.to_string())?;
            Ok(Some(path_buf.to_string_lossy().to_string()))
        }
        None => Ok(None),
    }
}

#[tauri::command]
fn exit_app(app: tauri::AppHandle) {
    // 前端已完成未保存确认，置位后关窗才会真正走到 CloseRequested 的状态保存
    ALLOW_CLOSE.store(true, Ordering::SeqCst);
    // 关闭窗口触发 CloseRequested → 自动保存状态并优雅退出
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.close();
    }
}

#[tauri::command]
fn set_window_theme(app: tauri::AppHandle, theme: String) {
    #[cfg(windows)]
    if let Some(window) = app.get_webview_window("main") {
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR};
        use windows::Win32::Foundation::COLORREF;

        let hwnd = window.hwnd().unwrap();
        let color = match theme.as_str() {
            "light" => 0x00F0F0F0u32,
            "dark" => 0x002D2D2Du32,
            "solarized-light" => 0x00D5E8EEu32,
            "solarized-dark" => 0x00423607u32,
            _ => return,
        };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                &color as *const _ as *const _,
                std::mem::size_of::<COLORREF>() as u32,
            );
        }
    }
    let _ = app; // 非 Windows 平台不操作
}

// ── WebView2 PrintToPdf PDF 导出 ─────────────

#[cfg(windows)]
#[tauri::command]
async fn export_pdf(
    app: tauri::AppHandle,
    html: String,
    suggested_name: String,
) -> Result<Option<String>, String> {
    use std::sync::mpsc;
    use tauri::{WebviewUrl, WebviewWindowBuilder};
    use tauri_plugin_dialog::DialogExt;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2PrintSettings, ICoreWebView2_7,
    };
    use webview2_com::PrintToPdfCompletedHandler;
    use windows::core::{Interface, HSTRING};

    // 步骤1：先弹出保存对话框，用户选好路径后再渲染
    let cfg = do_load_config(&app);
    let initial_dir = cfg.last_dir.clone().unwrap_or_default();

    let dest_path = match app
        .dialog()
        .file()
        .add_filter("PDF files", &["pdf"])
        .set_directory(initial_dir)
        .set_file_name(suggested_name)
        .blocking_save_file()
    {
        Some(path) => path.into_path().map_err(|e| e.to_string())?,
        None => return Ok(None), // 用户取消，不做任何渲染工作
    };

    let dest = dest_path.to_string_lossy().to_string();

    // 更新 last_dir
    if let Some(parent) = dest_path.parent() {
        let mut new_cfg = cfg;
        new_cfg.last_dir = Some(parent.to_string_lossy().to_string());
        do_save_config(&app, &new_cfg)?;
    }

    // 步骤2：写临时 HTML 文件（唯一标签避免并发竞态）
    let temp_dir = std::env::temp_dir().join("md-editor-pdf");
    fs::create_dir_all(&temp_dir).map_err(|e| e.to_string())?;
    static PDF_COUNTER: AtomicU64 = AtomicU64::new(0);
    let pdf_label = format!("pdf-export-{}", PDF_COUNTER.fetch_add(1, Ordering::Relaxed));
    let html_path = temp_dir.join(format!("{}.html", pdf_label));

    // 从实际保存路径提取文档标题（转义 & 避免 HTML entity 歧义）
    // Windows 文件名允许 &，不允许 < > "，故只需处理 &
    let doc_title = dest_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| {
            if s.contains('&') {
                s.replace('&', "&amp;")
            } else {
                s.to_owned()
            }
        })
        .unwrap_or_else(|| "Untitled".to_owned());

    // 哨兵值：带唯一标签，避免与用户文件名（title 前缀）撞车；精确匹配而非 contains
    let sentinel = format!("PDF_READY_{pdf_label}");

    let full_html = format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>{}</title>\n\
<style>\n\
* {{ margin:0; padding:0; box-sizing:border-box; }}\n\
body {{ font-family:'Microsoft YaHei',sans-serif; font-size:10.5pt; line-height:1.6; color:#24292e; padding:56.7pt; }}\n\
h1 {{ font-size:20pt; margin:12pt 0 6pt; font-weight:bold; }}\n\
h2 {{ font-size:16pt; margin:10pt 0 4pt; font-weight:bold; }}\n\
h3 {{ font-size:13pt; margin:8pt 0 4pt; font-weight:bold; }}\n\
h4 {{ font-size:11pt; margin:6pt 0 3pt; font-weight:bold; }}\n\
p {{ margin:2pt 0; }}\n\
pre {{ background:#f6f8fa; border:1px solid #d0d7de; border-radius:4pt; padding:10pt; margin:6pt 0; font-size:9pt; line-height:1.4; white-space:pre-wrap; word-wrap:break-word; }}\n\
code {{ font-family:'Microsoft YaHei',monospace; font-size:9pt; }}\n\
blockquote {{ border-left:3pt solid #d0d7de; padding:4pt 0 4pt 15pt; margin:6pt 0; color:#666; font-size:9pt; }}\n\
ul, ol {{ margin:4pt 0 4pt 20pt; }}\n\
li {{ margin:2pt 0; }}\n\
table {{ border-collapse:collapse; width:100%; margin:6pt 0; }}\n\
th, td {{ border:1px solid #d0d7de; padding:4pt 8pt; text-align:left; font-size:10pt; }}\n\
th {{ background:#f6f8fa; font-weight:bold; }}\n\
hr {{ border:none; border-top:1px solid #d9d9d9; margin:10pt 0; }}\n\
a {{ color:#0969da; text-decoration:none; }}\n\
strong {{ font-weight:bold; }}\n\
em {{ font-style:italic; }}\n\
del {{ text-decoration:line-through; }}\n\
img {{ max-width:100%; }}\n\
</style>\n</head>\n<body>\n{1}\n\
<script>window.addEventListener('load',function(){{document.title='{2}';}});\
setTimeout(function(){{document.title='{2}';}},5000);</script>\n\
</body>\n</html>",
        doc_title, html, sentinel
    );
    // 写入失败也尝试清理可能的残留
    fs::write(&html_path, &full_html).map_err(|e| {
        let _ = fs::remove_file(&html_path);
        e.to_string()
    })?;

    // 步骤3：创建不可见 WebView 加载 HTML
    let file_url = url::Url::from_file_path(&html_path).map_err(|_| {
        // 无法表示成 file URL（如 TEMP 被重定向到 UNC 网络路径），转为可报错而非 panic
        let _ = fs::remove_file(&html_path);
        format!("无法将临时路径转换为 file URL: {}", html_path.display())
    })?;
    let window = WebviewWindowBuilder::new(&app, &pdf_label, WebviewUrl::External(file_url))
        .visible(false)
        // 文档 title 变化时同步到原生窗口标题，用于轮询检测渲染完成
        .on_document_title_changed(|window, title| {
            let _ = window.set_title(&title);
        })
        .build()
        .map_err(|e| {
            let _ = fs::remove_file(&html_path); // 建窗失败也清理临时文件
            e.to_string()
        })?;

    // 等待渲染完成：轮询窗口标题，直到注入脚本设置的哨兵值出现（精确匹配）。
    // 脚本在 load 事件后设哨兵，并带 5s setTimeout 兜底（网络图片挂起时也不至于等太久）。
    let mut ready = false;
    for _ in 0..70 {
        if window.title().map(|t| t == sentinel).unwrap_or(false) {
            ready = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    if !ready {
        eprintln!("[export_pdf] 警告：页面未在预期时间内触发渲染完成哨兵，仍尝试导出");
    }

    // 步骤4：PrintToPdf 直接写到用户选择的路径
    let dest_for_com = dest.clone();
    let (print_tx, print_rx) = mpsc::channel::<Result<(), String>>();
    let setup_tx = print_tx.clone();

    let (result, reported_failure): (Result<(), String>, bool) =
        match window.with_webview(move |webview| {
            let result = (|| -> Result<(), String> {
                unsafe {
                    let controller = webview.controller();
                    let core = controller
                        .CoreWebView2()
                        .map_err(|e| format!("CoreWebView2: {e}"))?;
                    let wv: ICoreWebView2_7 = core
                        .cast::<ICoreWebView2_7>()
                        .map_err(|e| format!("cast ICoreWebView2_7: {e}"))?;

                    let pdf_hstring = HSTRING::from(dest_for_com.as_str());
                    let settings: Option<&ICoreWebView2PrintSettings> = None;

                    let handler = PrintToPdfCompletedHandler::create(Box::new(
                        move |result: windows::core::Result<()>,
                              is_success: bool| {
                            let _ = print_tx.send(
                                if result.is_ok() && is_success {
                                    Ok(())
                                } else {
                                    Err("PrintToPdf reported failure".to_string())
                                },
                            );
                            Ok(())
                        },
                    ));

                    wv.PrintToPdf(&pdf_hstring, settings, &handler)
                        .map_err(|e| format!("PrintToPdf call: {e}"))?;

                    Ok(())
                }
            })();
            if let Err(e) = result {
                let _ = setup_tx.send(Err(e));
            }
        }) {
            Err(e) => (Err(e.to_string()), false),
            Ok(()) => match print_rx.recv_timeout(std::time::Duration::from_secs(60)) {
                Ok(Ok(())) => (Ok(()), false),
                Ok(Err(e)) => (Err(e), true), // 明确失败
                Err(_) => {
                    // 超时：给一次宽限，可能只是慢；仍收不到再判超时
                    match print_rx.recv_timeout(std::time::Duration::from_secs(10)) {
                        Ok(Ok(())) => (Ok(()), false),
                        Ok(Err(e)) => (Err(e), true),
                        Err(_) => (Err("PrintToPdf 超时".to_string()), false),
                    }
                }
            },
        };

    // 无论成功、失败还是超时，都清理临时文件和隐藏窗口
    let _ = fs::remove_file(&html_path);
    let _ = window.close();

    if let Err(e) = result {
        if reported_failure {
            // 明确失败：输出文件可能不完整，删除避免用户拿到坏 PDF
            let _ = fs::remove_file(&dest);
        }
        // 超时/设置错误：不删 dest —— 写入可能仍在进行或文件其实完整，删除会毁掉用户要的文件
        return Err(e);
    }

    Ok(Some(dest))
}

#[cfg(not(windows))]
#[tauri::command]
async fn export_pdf(
    _app: tauri::AppHandle,
    _html: String,
    _suggested_name: String,
) -> Result<Option<String>, String> {
    Err("PDF export is only supported on Windows".to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            // 新实例可能带有文件参数，通知前端加载
            if let Some(file_path) = args.into_iter().nth(1) {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.emit("second-instance-file", file_path);
                }
            }
        }))
        .setup(|app| {
            use tauri::WindowEvent;

            let handle = app.handle().clone();
            let cfg = do_load_config(&handle);

            // 恢复窗口状态
            if let Some(window) = app.get_webview_window("main") {
                if let Some(ref state_str) = cfg.window_state {
                    if let Ok(ws) = serde_json::from_str::<serde_json::Value>(state_str) {
                        if ws.get("isMaximized").and_then(|v| v.as_bool()).unwrap_or(false) {
                            let _ = window.maximize();
                        } else if let (Some(x), Some(y), Some(w), Some(h)) = (
                            ws.get("x").and_then(|v| v.as_i64()),
                            ws.get("y").and_then(|v| v.as_i64()),
                            ws.get("width").and_then(|v| v.as_u64()),
                            ws.get("height").and_then(|v| v.as_u64()),
                        ) {
                            let _ = window.set_position(tauri::PhysicalPosition::new(x as i32, y as i32));
                            let _ = window.set_size(tauri::PhysicalSize::new(w as u32, h as u32));
                        }
                    }
                }

                // 关闭时保存窗口状态
                let h = handle.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        let w = h.get_webview_window("main").unwrap();
                        // 未经前端确认的关闭请求：阻止关闭，把决定权交给 JS 的提示框。
                        // 确认后 JS 调用 exit_app 置位标志并重新关窗，届时才执行下面的状态保存。
                        if !ALLOW_CLOSE.load(Ordering::SeqCst) {
                            api.prevent_close();
                            let _ = w.emit("close-requested", ());
                            return;
                        }
                        let is_max = w.is_maximized().unwrap_or(false);
                        let state = if is_max {
                            serde_json::json!({ "isMaximized": true }).to_string()
                        } else {
                            let pos = w.outer_position().unwrap_or(tauri::PhysicalPosition::new(0, 0));
                            let size = w.outer_size().unwrap_or(tauri::PhysicalSize::new(800, 600));
                            serde_json::json!({
                                "isMaximized": false,
                                "x": pos.x,
                                "y": pos.y,
                                "width": size.width,
                                "height": size.height,
                            })
                            .to_string()
                        };
                        let mut cfg = do_load_config(&h);
                        cfg.window_state = Some(state);
                        let _ = do_save_config(&h, &cfg);
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_config,
            save_config,
            open_file_dialog,
            write_file,
            save_file_dialog,
            save_binary_file_dialog,
            read_file_at_path,
            get_cli_file,
            resolve_image,
            exit_app,
            export_pdf,
            set_window_theme,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
