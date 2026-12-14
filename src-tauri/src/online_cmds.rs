//! 在线引擎相关命令：预设列表、密钥读写、测试连接、MinerU 文档转 Markdown 任务。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anytools_core::{EngineError, OcrEngine};
use anytools_engines::online::{self, Preset, mineru};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::commands::PdfState;
use crate::engines::{self, EngineState};
use crate::jobs::{JobEvent, Jobs};
use crate::secrets;
use crate::settings::SettingsState;

/// 测试连接用的样张（英文 + 中文）。
const SAMPLE: &[u8] = include_bytes!("../../tests/fixtures/hello.png");

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Presets {
    engines: Vec<Preset>,
    mineru: Preset,
}

#[tauri::command]
pub fn online_presets() -> Presets {
    Presets {
        engines: online::presets(),
        mineru: online::mineru_preset(),
    }
}

fn find_preset(id: &str) -> Result<Preset, String> {
    let mut all = online::presets();
    all.push(online::mineru_preset());
    all.into_iter()
        .find(|p| p.info.id == id)
        .ok_or_else(|| format!("未知的引擎：{id}"))
}

/// 该引擎的密钥字段。大模型服务商实例（`vlm_<实例 id>`）只有一个 `api_key`。
fn secret_fields(id: &str) -> Result<Vec<String>, String> {
    if let Some(instance) = id.strip_prefix("vlm_") {
        let ok = !instance.is_empty()
            && instance
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        return ok
            .then(|| vec!["api_key".to_owned()])
            .ok_or_else(|| format!("无效的服务商：{instance}"));
    }
    Ok(find_preset(id)?
        .fields
        .iter()
        .filter(|f| f.secret)
        .map(|f| f.key.to_owned())
        .collect())
}

/// 各密钥字段的保存情况：字段 → 末 4 位（未保存为 null）。
#[tauri::command]
pub async fn secret_status(engine: String) -> Result<BTreeMap<String, Option<String>>, String> {
    let fields = secret_fields(&engine)?;
    tauri::async_runtime::spawn_blocking(move || {
        // 环境变量（如 DEEPSEEK_API_KEY）也算已配置，与命令行一致
        fields
            .iter()
            .map(|f| {
                let tail = anytools_engines::credentials::lookup(&engine, f)
                    .map(|(v, _)| anytools_engines::credentials::tail(&v));
                (f.clone(), tail)
            })
            .collect::<BTreeMap<_, _>>()
    })
    .await
    .map_err(|e| e.to_string())
}

/// 保存或清除（空值）某个密钥字段。
#[tauri::command]
pub async fn secret_set(engine: String, field: String, value: String) -> Result<(), String> {
    if !secret_fields(&engine)?.contains(&field) {
        return Err(format!("{engine} 没有密钥字段 {field}"));
    }
    tauri::async_runtime::spawn_blocking(move || secrets::set(&engine, &field, &value))
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    ok: bool,
    elapsed_ms: u64,
    text: String,
    error: Option<String>,
}

/// 用内置样张调用一次引擎，验证密钥与网络。会消耗一次调用额度。
#[tauri::command]
pub async fn online_test(
    settings: State<'_, SettingsState>,
    engine: String,
) -> Result<TestResult, String> {
    let online_settings = settings.online();
    tauri::async_runtime::spawn_blocking(move || {
        let start = Instant::now();
        let sample = image::load_from_memory(SAMPLE)
            .map_err(|e| e.to_string())?
            .to_rgb8();
        let r = if engine == "mineru" {
            mineru_check(&online_settings)
        } else {
            engines::build_online(&engine, &online_settings)
                .and_then(|e| e.recognize(&sample).map_err(|e| e.to_string()))
                .map(|p| p.text())
        };
        let elapsed_ms = start.elapsed().as_millis() as u64;
        Ok(match r {
            Ok(text) => TestResult {
                ok: true,
                elapsed_ms,
                text,
                error: None,
            },
            Err(e) => TestResult {
                ok: false,
                elapsed_ms,
                text: String::new(),
                error: Some(e),
            },
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// MinerU 解析一份文档要几十秒，测试连接只验证令牌：申请上传地址（不上传文件）。
fn mineru_check(online_settings: &crate::settings::OnlineSettings) -> Result<String, String> {
    let preset = online::mineru_preset();
    let cfg = engines::online_config(&preset, online_settings);
    mineru::check_token(&cfg).map_err(|e| e.to_string())?;
    Ok("令牌有效".into())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MineruJob {
    pub files: Vec<String>,
    #[serde(default)]
    pub pages: String,
    /// 为空时输出到源文件所在目录。
    #[serde(default)]
    pub out_dir: String,
}

/// 启动转 Markdown 任务，逐个文件串行处理（服务端排队，本地并发意义不大）。依次尝试：
/// MinerU → PaddleOCR-VL（用 PaddleOCR 的令牌）→ 本地识别（PDF 与图片，开启公式识别）。
/// 未配置令牌或遇到网络、额度、超时等错误时换下一个。
#[tauri::command]
pub fn mineru_start(
    app: AppHandle,
    settings: State<'_, SettingsState>,
    jobs_state: State<'_, Arc<Jobs>>,
    pdf: State<'_, PdfState>,
    args: MineruJob,
) -> Result<u64, String> {
    let preset = online::mineru_preset();
    let config = engines::online_config(&preset, &settings.online());
    let has_token = config.get("token").is_some();
    let paddle_config =
        engines::online_config(&online::paddle_vl::token_preset(), &settings.online());
    let pdf = pdf.get()?;
    let jobs_state = Arc::clone(&jobs_state);
    let (job, cancel) = jobs_state.register();
    std::thread::spawn(move || {
        let emit = |e: JobEvent| {
            let _ = app.emit("job", e);
        };
        let mut outputs = Vec::new();
        // 本地后备引擎，第一次需要时才加载
        let mut local: Option<Result<Vec<Arc<dyn OcrEngine>>, String>> = None;
        for (i, f) in args.files.iter().enumerate() {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            emit(JobEvent::FileStart { job, file: i });
            let input = Path::new(f);
            let out = if args.out_dir.trim().is_empty() {
                input.parent().map(Path::to_path_buf).unwrap_or_default()
            } else {
                PathBuf::from(args.out_dir.trim())
            };
            let start = Instant::now();
            let opts = mineru::Options {
                config: config.clone(),
                page_ranges: Some(args.pages.clone()),
                deadline_secs: 0,
            };
            let progress = |p: mineru::Progress| {
                let (stage, done, total) = match p {
                    mineru::Progress::Uploading => ("uploading".to_owned(), 0, 0),
                    mineru::Progress::Running {
                        state,
                        extracted,
                        total,
                    } => (state, extracted as usize, total as usize),
                    mineru::Progress::Downloading => ("downloading".to_owned(), 0, 0),
                };
                emit(JobEvent::Progress {
                    job,
                    file: i,
                    stage,
                    done,
                    total,
                });
            };
            let r = if !has_token {
                Err(EngineError::NotConfigured(
                    "未配置 MinerU 的 API Token".into(),
                ))
            } else {
                mineru::convert(input, &out, &opts, &cancel, progress).map(|o| o.markdown)
            };
            // 第二顺位：PaddleOCR-VL（与逐页 PaddleOCR 共用令牌）
            let r = match r {
                Err(e) if e.should_fallback() && paddle_config.get("token").is_some() => {
                    tracing::warn!(error = %e, "MinerU 不可用，改用 PaddleOCR-VL");
                    online::paddle_vl::convert(
                        input,
                        &out,
                        &online::paddle_vl::Options {
                            config: paddle_config.clone(),
                            model: String::new(),
                            page_ranges: Some(args.pages.clone()),
                            deadline_secs: 0,
                        },
                        &cancel,
                        progress,
                    )
                    .map(|o| o.markdown)
                }
                other => other,
            };
            let r = match r {
                Err(e) if e.should_fallback() && anytools_pdf::markdown::supported(input) => {
                    tracing::warn!(error = %e, "在线解析不可用，改用本地识别");
                    emit(JobEvent::Progress {
                        job,
                        file: i,
                        stage: "local".into(),
                        done: 0,
                        total: 0,
                    });
                    let engines = local.get_or_insert_with(|| local_engines(&app));
                    match engines {
                        Ok(engines) => {
                            let (mut done, mut total) = (0usize, 0usize);
                            anytools_pdf::markdown::convert_local(
                                &pdf,
                                engines,
                                input,
                                &out,
                                &args.pages,
                                &cancel,
                                |p| {
                                    use anytools_pdf::pipeline::Progress;
                                    match p {
                                        Progress::Planned { to_ocr, .. } => total = to_ocr,
                                        Progress::Page(_) => done += 1,
                                        _ => return,
                                    }
                                    emit(JobEvent::Progress {
                                        job,
                                        file: i,
                                        stage: "local".into(),
                                        done,
                                        total,
                                    });
                                },
                            )
                            .map_err(|le| format!("在线解析：{e}；本地识别：{le}"))
                        }
                        Err(le) => Err(format!("在线解析：{e}；本地引擎：{le}")),
                    }
                }
                other => other.map_err(|e| e.to_string()),
            };
            let elapsed_ms = start.elapsed().as_millis() as u64;
            match r {
                Ok(md) => {
                    let md = md.display().to_string();
                    outputs.push(md.clone());
                    emit(JobEvent::FileDone {
                        job,
                        file: i,
                        ok: true,
                        error: None,
                        elapsed_ms,
                        outputs: vec![md],
                        report: None,
                        text: None,
                        blocks: 0,
                    });
                }
                Err(e) => emit(JobEvent::FileDone {
                    job,
                    file: i,
                    ok: false,
                    error: Some(e),
                    elapsed_ms,
                    outputs: vec![],
                    report: None,
                    text: None,
                    blocks: 0,
                }),
            }
        }
        emit(JobEvent::JobDone {
            job,
            cancelled: cancel.load(std::sync::atomic::Ordering::Relaxed),
            outputs,
            error: None,
        });
        jobs_state.finish(job);
    });
    Ok(job)
}

/// 本地转 Markdown 用的引擎：设置里的引擎链，强制开启公式识别。
fn local_engines(app: &AppHandle) -> Result<Vec<Arc<dyn OcrEngine>>, String> {
    let st = app.state::<SettingsState>();
    let mut es = st.engine();
    es.formula = true;
    app.state::<EngineState>()
        .task_engines(&es, &st.online(), &st.vlm(), None)
}
