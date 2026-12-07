//! AnyTools 桌面应用壳：窗口、插件、命令转发。业务逻辑都在 `crates/` 中。

mod capture;
mod commands;
mod engines;
mod hotkeys;
mod jobs;
mod llm_cmds;
mod online_cmds;
mod secrets;
mod settings;
mod translate_cmds;
mod vlm_cmds;

use std::sync::Arc;

use tauri::Manager;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

/// 唤出并可靠地将窗口置前到前台（Windows 下后台进程直接 `SetForegroundWindow` 可能被系统拦截）。
pub(crate) fn bring_to_front(w: &tauri::WebviewWindow) {
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SW_RESTORE,
            SW_SHOW, SetForegroundWindow, ShowWindow,
        };
        let Ok(h) = w.hwnd() else { return };
        let hwnd = HWND(h.0);
        // SAFETY: hwnd 来自本进程存活窗口；AttachThreadInput 成对调用并立即解除。
        unsafe {
            let _ = ShowWindow(
                hwnd,
                if IsIconic(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
            if SetForegroundWindow(hwnd).as_bool() {
                let _ = BringWindowToTop(hwnd);
                return;
            }
            let fg = GetForegroundWindow();
            let fg_tid = GetWindowThreadProcessId(fg, None);
            let cur_tid = GetCurrentThreadId();
            let target_tid = GetWindowThreadProcessId(hwnd, None);
            let attached_fg = fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached_target {
                let _ = AttachThreadInput(cur_tid, target_tid, false);
            }
            if attached_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
        }
    }
}

/// 显示并聚焦主窗口。
fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        bring_to_front(&w);
    }
}

/// 改名前（AnyOCR，标识符 `com.anyocr.app`）的设置与模型目录：新目录不存在时整体改名迁移，
/// 避免用户重新下载模型、重新配置。
fn migrate_legacy_dirs(dirs: &[&std::path::Path]) {
    for dir in dirs {
        let Some(parent) = dir.parent() else { continue };
        let old = parent.join("com.anyocr.app");
        if !dir.exists() && old.is_dir() {
            match std::fs::rename(&old, dir) {
                Ok(()) => tracing::info!("已迁移旧数据目录 {} → {}", old.display(), dir.display()),
                Err(e) => tracing::warn!("迁移旧数据目录失败：{e}"),
            }
        }
    }
}

/// 按所在屏幕的工作区（去掉任务栏）确定主窗口初始大小并居中：
/// 默认 1200×780 逻辑像素，最多占工作区的 80%，四周留出间距。
fn fit_main_window(app: &tauri::App) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let Ok(Some(m)) = w.current_monitor().or_else(|_| w.primary_monitor()) else {
        return;
    };
    let area = m.work_area();
    let scale = m.scale_factor();
    let (aw, ah) = (f64::from(area.size.width), f64::from(area.size.height));
    let min_w = 920.0 * scale;
    let min_h = 600.0 * scale;
    let width = (1200.0 * scale).min(aw * 0.8).max(min_w.min(aw));
    let height = (780.0 * scale).min(ah * 0.8).max(min_h.min(ah));
    let x = f64::from(area.position.x) + (aw - width) / 2.0;
    let y = f64::from(area.position.y) + (ah - height) / 2.0;
    let _ = w.set_size(tauri::PhysicalSize::new(
        width.round() as u32,
        height.round() as u32,
    ));
    let _ = w.set_position(tauri::PhysicalPosition::new(
        x.round() as i32,
        y.round() as i32,
    ));
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出 AnyTools", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("AnyTools")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| match e.id.as_ref() {
            "show" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, e| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = e
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "anytools=info,anytools_lib=info,warn,lopdf=error".into()),
        )
        .init();

    tauri::Builder::default()
        // 单实例：再次启动时唤出已有窗口（须最先注册）
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app)
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        // 检查更新：从 GitHub Release 的 latest.json 获取新版本，安装后用 process 插件重启
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(|app| {
            // 安装包中 pdfium.dll 位于资源目录
            if std::env::var_os("ANYTOOLS_PDFIUM_DIR").is_none()
                && let Ok(dir) = app.path().resource_dir()
                && dir.join("pdfium.dll").exists()
            {
                // SAFETY: 启动阶段、尚未创建工作线程时设置一次。
                unsafe { std::env::set_var("ANYTOOLS_PDFIUM_DIR", dir) };
            }
            let data = app.path().app_data_dir()?;
            let config = app.path().app_config_dir()?;
            migrate_legacy_dirs(&[&data, &config]);
            app.manage(engines::EngineState::new(data.join("models")));
            app.manage(settings::SettingsState::load(config.join("settings.json")));
            app.manage(commands::PdfState::default());
            app.manage(Arc::new(jobs::Jobs::default()));
            app.manage(capture::CaptureState::default());
            app.manage(translate_cmds::LayoutState::default());
            // 注册已保存的全局快捷键
            let hk: hotkeys::Hotkeys = app
                .state::<settings::SettingsState>()
                .get()
                .get("hotkeys")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            for e in hotkeys::apply(app.handle(), &hk) {
                tracing::warn!("快捷键 {} 注册失败：{}", e.name, e.error);
            }
            setup_tray(app)?;
            fit_main_window(app);
            // 窗口在配置里默认隐藏，定好大小和位置后再显示，避免启动时跳动
            show_main(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_settings,
            commands::save_settings,
            commands::app_info,
            commands::ocr_image_file,
            commands::scan_files,
            commands::doc_start,
            commands::batch_start,
            commands::job_cancel,
            commands::capture_start,
            commands::overlay_ready,
            commands::overlay_pixels,
            commands::capture_finish,
            commands::capture_cancel,
            commands::capture_repeat,
            commands::clipboard_recognize,
            commands::recognize_image_bytes,
            commands::apply_hotkeys,
            commands::qr_read_file,
            commands::qr_write,
            online_cmds::online_presets,
            online_cmds::secret_status,
            online_cmds::secret_set,
            online_cmds::online_test,
            online_cmds::mineru_start,
            llm_cmds::llm_presets,
            llm_cmds::llm_models,
            llm_cmds::llm_test,
            translate_cmds::translate_start,
            vlm_cmds::vlm_presets,
            vlm_cmds::vlm_test,
            vlm_cmds::review_image,
        ])
        .run(tauri::generate_context!())
        .expect("启动 AnyTools 失败");
}
