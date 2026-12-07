//! 截图与剪贴板识别。
//!
//! 流程：截下所有屏幕 → 每块屏幕一个置顶遮罩窗口（显示冻结画面）→ 用户框选 → 裁剪 →
//! OCR 或二维码识别 → 按设置复制结果、唤出主窗口，并通过事件把结果发给主窗口。

use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anytools_core::PageResult;
use anytools_core::tbpu::Parser;
use anytools_qrcode::{Code, Preprocess};
use image::{RgbImage, RgbaImage};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder,
};

use crate::engines::EngineState;
use crate::settings::SettingsState;

/// 截图用途。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Ocr,
    Qrcode,
}

struct Shot {
    monitor: usize,
    /// 屏幕左上角（物理像素）。
    x: i32,
    y: i32,
    image: RgbaImage,
}

/// 选区：(屏幕序号, x, y, w, h)，物理像素。
type Region = (usize, u32, u32, u32, u32);

#[derive(Default)]
pub struct CaptureState {
    shots: Mutex<Vec<Shot>>,
    mode: Mutex<Mode>,
    /// 截图前主窗口是否可见（结束后据此恢复）。
    main_was_visible: Mutex<bool>,
    /// 上次选区。
    last: Mutex<Option<Region>>,
}

/// 截图框选完成后立即发给主窗口，用于马上展示裁剪图和识别中状态（事件名 `capture-processing`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureProcessing {
    pub mode: Mode,
    pub image: String,
}

/// 发给主窗口的识别结果（事件名 `capture-result`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureResult {
    pub mode: Mode,
    /// 识别所用图片（临时 PNG），用于预览。
    pub image: String,
    pub page: Option<PageResult>,
    pub codes: Vec<Code>,
    pub text: String,
    pub error: Option<String>,
}

/// 截图相关设置（存于设置的 `screenshot` 字段）。
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ShotSettings {
    parser: Parser,
    copy: bool,
    pop_main_window: bool,
    hide_window: bool,
}

impl Default for ShotSettings {
    fn default() -> Self {
        Self {
            parser: Parser::MultiPara,
            copy: true,
            pop_main_window: true,
            hide_window: true,
        }
    }
}

fn shot_settings(app: &AppHandle) -> ShotSettings {
    app.state::<SettingsState>()
        .get()
        .get("screenshot")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

fn qr_preprocess(app: &AppHandle) -> Preprocess {
    app.state::<SettingsState>()
        .get()
        .pointer("/qrcode/preprocess")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

fn temp_dir(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_cache_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("capture");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 快速 PNG 编码（截图要求低延迟，压缩率次要）。
fn save_png(img: &RgbaImage, path: &PathBuf) -> Result<(), String> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    PngEncoder::new_with_quality(
        BufWriter::new(f),
        CompressionType::Fast,
        FilterType::NoFilter,
    )
    .write_image(
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| e.to_string())
}

/// 开始截图：截屏并打开遮罩窗口。
pub fn start(app: &AppHandle, mode: Mode) -> Result<(), String> {
    let state = app.state::<CaptureState>();
    if !state.shots.lock().map_err(|e| e.to_string())?.is_empty() {
        return Ok(()); // 正在截图
    }
    let ss = shot_settings(app);
    let main = app.get_webview_window("main");
    let visible = main
        .as_ref()
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
        && !main
            .as_ref()
            .and_then(|w| w.is_minimized().ok())
            .unwrap_or(false);
    *state.main_was_visible.lock().map_err(|e| e.to_string())? = visible;
    if visible
        && ss.hide_window
        && let Some(w) = &main
    {
        // Windows 隐藏窗口时有约 200 ms 的淡出动画，固定等待不可靠，截到的画面会带主窗口残影。
        // 先临时关闭 DWM 过渡动画让窗口立即消失，再等 DWM 合成一帧。
        set_dwm_transitions(w, false);
        let _ = w.hide();
        dwm_flush();
        std::thread::sleep(Duration::from_millis(30));
        set_dwm_transitions(w, true);
    }

    let monitors = xcap::Monitor::all().map_err(|e| format!("无法枚举屏幕：{e}"))?;
    let mut shots = Vec::new();
    for (i, m) in monitors.iter().enumerate() {
        // 截图保存在内存中，遮罩页通过二进制 IPC 取原始像素（省去 PNG 编码与写盘）
        let image = m.capture_image().map_err(|e| format!("截屏失败：{e}"))?;
        shots.push(Shot {
            monitor: i,
            x: m.x().unwrap_or(0),
            y: m.y().unwrap_or(0),
            image,
        });
    }
    *state.mode.lock().map_err(|e| e.to_string())? = mode;

    for s in &shots {
        let label = format!("overlay-{}", s.monitor);
        let url = format!("index.html#/overlay?i={}", s.monitor);
        let win = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(url.into()))
            .title("AnyTools 截图")
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .shadow(false)
            .visible(false)
            .focused(true)
            .build()
            .map_err(|e| format!("无法创建截图窗口：{e}"))?;
        let _ = win.set_position(PhysicalPosition::new(s.x, s.y));
        let _ = win.set_size(PhysicalSize::new(s.image.width(), s.image.height()));
    }
    *state.shots.lock().map_err(|e| e.to_string())? = shots;
    Ok(())
}

/// 开关窗口的 DWM 过渡动画（最小化、隐藏时的淡出等）。
#[cfg(windows)]
fn set_dwm_transitions(w: &tauri::WebviewWindow, enabled: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
    let Ok(h) = w.hwnd() else { return };
    let disabled: i32 = i32::from(!enabled);
    // SAFETY：hwnd 来自存活的窗口，属性值是 4 字节 BOOL。
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(h.0),
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const disabled).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

#[cfg(not(windows))]
fn set_dwm_transitions(_w: &tauri::WebviewWindow, _enabled: bool) {}

/// 等待 DWM 完成下一次合成，确保已隐藏的窗口不再出现在屏幕画面中。
fn dwm_flush() {
    #[cfg(windows)]
    // SAFETY：无参数的系统调用。
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
    }
}

/// 遮罩页取截图像素：前 8 字节为宽、高（u32 小端），其后为 RGBA。
pub fn overlay_pixels(app: &AppHandle, monitor: usize) -> Result<Vec<u8>, String> {
    let state = app.state::<CaptureState>();
    let shots = state.shots.lock().map_err(|e| e.to_string())?;
    let s = shots
        .iter()
        .find(|s| s.monitor == monitor)
        .ok_or("截图已失效")?;
    let mut out = Vec::with_capacity(8 + s.image.as_raw().len());
    out.extend_from_slice(&s.image.width().to_le_bytes());
    out.extend_from_slice(&s.image.height().to_le_bytes());
    out.extend_from_slice(s.image.as_raw());
    Ok(out)
}

fn close_overlays(app: &AppHandle) {
    for (label, w) in app.webview_windows() {
        if label.starts_with("overlay-") {
            let _ = w.destroy();
        }
    }
}

fn take_shots(app: &AppHandle) -> Vec<Shot> {
    let state = app.state::<CaptureState>();
    state
        .shots
        .lock()
        .map(|mut s| std::mem::take(&mut *s))
        .unwrap_or_default()
}

fn restore_main(app: &AppHandle, pop: bool) -> bool {
    let was = app
        .state::<CaptureState>()
        .main_was_visible
        .lock()
        .map(|v| *v)
        .unwrap_or(false);
    if let Some(w) = app.get_webview_window("main")
        && (pop || was)
    {
        crate::bring_to_front(&w);
        return true;
    }
    false
}

/// 取消截图。先恢复主窗口再销毁遮罩，确保 Windows 将前台焦点无缝交还给主窗口。
pub fn cancel(app: &AppHandle) {
    let _ = take_shots(app);
    restore_main(app, false);
    close_overlays(app);
}

/// 选区（遮罩页面的 CSS 像素）与页面视口尺寸。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub monitor: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub view_width: f64,
    pub view_height: f64,
}

/// 完成框选：裁剪并识别。
///
/// 关键顺序：在销毁遮罩窗口**之前**先唤出并聚焦主窗口，让当前进程保有的前台焦点权限
/// 直接转移给主窗口（否则遮罩销毁后系统会把焦点交回其他程序，几秒后识别完成再 `set_focus`
/// 会被 Windows 前台锁拦截）。
pub fn finish(app: &AppHandle, sel: Selection) -> Result<(), String> {
    let shots = take_shots(app);
    let shot = match shots.into_iter().find(|s| s.monitor == sel.monitor) {
        Some(s) => s,
        None => {
            restore_main(app, false);
            close_overlays(app);
            return Err("截图已失效".into());
        }
    };
    let (iw, ih) = shot.image.dimensions();
    let sx = iw as f64 / sel.view_width.max(1.0);
    let sy = ih as f64 / sel.view_height.max(1.0);
    let x = ((sel.x * sx).round().max(0.0) as u32).min(iw.saturating_sub(1));
    let y = ((sel.y * sy).round().max(0.0) as u32).min(ih.saturating_sub(1));
    let w = ((sel.width * sx).round() as u32).clamp(1, iw - x);
    let h = ((sel.height * sy).round() as u32).clamp(1, ih - y);
    if let Ok(mut last) = app.state::<CaptureState>().last.lock() {
        *last = Some((sel.monitor, x, y, w, h));
    }
    let crop = image::imageops::crop_imm(&shot.image, x, y, w, h).to_image();
    let mode = app
        .state::<CaptureState>()
        .mode
        .lock()
        .map(|m| *m)
        .unwrap_or_default();
    let ss = shot_settings(app);
    let png = save_crop_png(app, &crop);
    let _ = app.emit(
        "capture-processing",
        CaptureProcessing {
            mode,
            image: png.display().to_string(),
        },
    );
    let restored = restore_main(app, ss.pop_main_window);
    close_overlays(app);
    recognize_and_report_with_png(app, crop, png, mode, restored);
    Ok(())
}

/// 重复上次选区（不弹遮罩，直接截取同一区域）。
pub fn repeat_last(app: &AppHandle, mode: Mode) -> Result<(), String> {
    let last = app
        .state::<CaptureState>()
        .last
        .lock()
        .map_err(|e| e.to_string())?
        .ok_or("还没有截过图")?;
    let (mi, x, y, w, h) = last;
    let monitors = xcap::Monitor::all().map_err(|e| e.to_string())?;
    let m = monitors.get(mi).ok_or("屏幕已变化，请重新截图")?;
    let img = m
        .capture_region(x, y, w, h)
        .map_err(|e| format!("截屏失败：{e}"))?;
    recognize_and_report(app, img, mode);
    Ok(())
}

/// 识别剪贴板中的图片：位图数据优先，其次是资源管理器中复制的图片文件。
pub fn from_clipboard(app: &AppHandle, mode: Mode) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let img = match cb.get_image() {
        Ok(data) => RgbaImage::from_raw(
            data.width as u32,
            data.height as u32,
            data.bytes.into_owned(),
        )
        .ok_or("剪贴板图片格式无效")?,
        Err(_) => {
            let files = cb
                .get()
                .file_list()
                .map_err(|_| "剪贴板中没有图片".to_string())?;
            let path = files
                .iter()
                .find(|p| image::ImageFormat::from_path(p).is_ok())
                .ok_or("剪贴板中没有图片")?;
            image::open(path)
                .map_err(|e| format!("无法打开图片：{e}"))?
                .to_rgba8()
        }
    };
    recognize_and_report(app, img, mode);
    Ok(())
}

/// 识别一段已编码的图片（前端粘贴事件拿到的 png / jpg 等）。
pub fn from_bytes(app: &AppHandle, bytes: &[u8], mode: Mode) -> Result<(), String> {
    let img = image::load_from_memory(bytes)
        .map_err(|e| format!("无法解析剪贴板图片：{e}"))?
        .to_rgba8();
    recognize_and_report(app, img, mode);
    Ok(())
}

fn save_crop_png(app: &AppHandle, img: &RgbaImage) -> PathBuf {
    let png = temp_dir(app).join(format!(
        "crop-{}.png",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    let _ = save_png(img, &png);
    png
}

/// 在后台线程识别，完成后发事件、复制、唤出主窗口。
fn recognize_and_report(app: &AppHandle, img: RgbaImage, mode: Mode) {
    let png = save_crop_png(app, &img);
    let _ = app.emit(
        "capture-processing",
        CaptureProcessing {
            mode,
            image: png.display().to_string(),
        },
    );
    recognize_and_report_with_png(app, img, png, mode, false);
}

fn recognize_and_report_with_png(
    app: &AppHandle,
    img: RgbaImage,
    png: PathBuf,
    mode: Mode,
    already_restored: bool,
) {
    let app = app.clone();
    std::thread::spawn(move || {
        let ss = shot_settings(&app);
        let rgb: RgbImage = image::DynamicImage::ImageRgba8(img).to_rgb8();
        let mut result = CaptureResult {
            mode,
            image: png.display().to_string(),
            page: None,
            codes: vec![],
            text: String::new(),
            error: None,
        };
        match mode {
            Mode::Ocr => {
                let st = app.state::<SettingsState>();
                match app
                    .state::<EngineState>()
                    .task_engines(&st.engine(), &st.online(), &st.vlm(), Some(1))
                    .and_then(|mut e| {
                        let engine = e.remove(0);
                        engine.recognize(&rgb).map_err(|e| e.to_string())
                    }) {
                    Ok(mut page) => {
                        page.blocks = ss.parser.run(page.blocks);
                        result.text = anytools_output::data_text(&page);
                        result.page = Some(page);
                    }
                    Err(e) => result.error = Some(e),
                }
            }
            Mode::Qrcode => match anytools_qrcode::read(&rgb, &qr_preprocess(&app)) {
                Ok(codes) => {
                    result.text = codes
                        .iter()
                        .map(|c| c.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    result.codes = codes;
                }
                Err(e) => result.error = Some(e.to_string()),
            },
        }
        if ss.copy
            && !result.text.is_empty()
            && let Ok(mut cb) = arboard::Clipboard::new()
        {
            let _ = cb.set_text(result.text.clone());
        }
        let _ = app.emit("capture-result", result);
        if !already_restored || ss.pop_main_window {
            restore_main(&app, ss.pop_main_window);
        }
    });
}

#[cfg(test)]
mod tests {
    /// 需要真实桌面环境：`cargo test -p anytools-desktop -- --ignored capture_all_monitors`
    #[test]
    #[ignore]
    fn capture_all_monitors() {
        let monitors = xcap::Monitor::all().unwrap();
        assert!(!monitors.is_empty());
        for m in monitors {
            let t = std::time::Instant::now();
            let img = m.capture_image().unwrap();
            println!(
                "屏幕 {:?} 位置 ({}, {}) 缩放 {} → {}x{}，截屏 {} ms",
                m.name().ok(),
                m.x().unwrap_or(0),
                m.y().unwrap_or(0),
                m.scale_factor().unwrap_or(1.0),
                img.width(),
                img.height(),
                t.elapsed().as_millis()
            );
            assert!(img.width() > 0 && img.height() > 0);
        }
    }
}
