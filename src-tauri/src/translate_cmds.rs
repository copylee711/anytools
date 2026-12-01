//! PDF 翻译任务：启动、进度事件（`translate`）、取消（复用 `job_cancel`）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anytools_core::OcrEngine;
use anytools_engines::LocalConfig;
use anytools_engines::llm::feature;
use anytools_translate::{LayoutModel, Outputs, Resources, Stage, TranslateOptions, Translator};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::commands::PdfState;
use crate::engines::{EngineState, llm_client};
use crate::jobs::Jobs;
use crate::settings::SettingsState;

/// 已加载的版面模型（按模型名与设备复用）。
#[derive(Default)]
pub struct LayoutState(Mutex<Option<(String, String, Arc<LayoutModel>)>>);

/// 推送给前端的进度（事件名 `translate`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateEvent {
    pub job: u64,
    /// 文件序号（0 起始）。
    pub index: usize,
    pub file: String,
    /// `prepare` / `layout` / `terms` / `translate` / `render` / `done` / `failed` / `cancelled` / `finished`
    pub stage: String,
    pub done: usize,
    pub total: usize,
    pub message: Option<String>,
    pub outputs: Vec<String>,
    pub stats: Option<anytools_translate::Stats>,
}

fn emit(app: &AppHandle, ev: TranslateEvent) {
    let _ = app.emit("translate", ev);
}

fn layout_model(app: &AppHandle, name: &str) -> Result<Arc<LayoutModel>, String> {
    let st = app.state::<SettingsState>().engine();
    let state = app.state::<LayoutState>();
    let mut g = state
        .0
        .lock()
        .map_err(|_| "版面模型状态已损坏".to_string())?;
    if let Some((n, d, m)) = g.as_ref()
        && n == name
        && *d == st.device
    {
        return Ok(Arc::clone(m));
    }
    anytools_engines::local::set_models_dir(app.state::<EngineState>().models_dir());
    let m = Arc::new(
        LayoutModel::new(
            name,
            &LocalConfig {
                device: st.device(),
                ..Default::default()
            },
        )
        .map_err(|e| e.to_string())?,
    );
    *g = Some((name.to_owned(), st.device.clone(), Arc::clone(&m)));
    Ok(m)
}

/// 启动翻译任务（多个文件依次处理），立即返回任务 id。
#[tauri::command]
pub fn translate_start(
    app: AppHandle,
    pdf: State<'_, PdfState>,
    jobs_state: State<'_, Arc<Jobs>>,
    files: Vec<String>,
    options: TranslateOptions,
) -> Result<u64, String> {
    let pdf = pdf.get()?;
    let jobs_state = Arc::clone(&jobs_state);
    let (job, cancel) = jobs_state.register();
    std::thread::spawn(move || {
        run(&app, job, &cancel, &pdf, &files, &options);
        emit(
            &app,
            TranslateEvent {
                job,
                index: files.len(),
                file: String::new(),
                stage: "finished".into(),
                done: 0,
                total: 0,
                message: None,
                outputs: vec![],
                stats: None,
            },
        );
        jobs_state.finish(job);
    });
    Ok(job)
}

fn run(
    app: &AppHandle,
    job: u64,
    cancel: &AtomicBool,
    pdf: &anytools_pdf::PdfTool,
    files: &[String],
    opts: &TranslateOptions,
) {
    let fail_all = |msg: String| {
        for (i, f) in files.iter().enumerate() {
            emit(
                app,
                TranslateEvent {
                    job,
                    index: i,
                    file: f.clone(),
                    stage: "failed".into(),
                    done: 0,
                    total: 0,
                    message: Some(msg.clone()),
                    outputs: vec![],
                    stats: None,
                },
            );
        }
    };
    let settings = app.state::<SettingsState>();
    let llm_settings = settings.llm();
    // 客户端：翻译与术语提取（术语未单独设置时与翻译相同）
    let client = match llm_client(&llm_settings, feature::TRANSLATE) {
        Ok(c) => Arc::new(c),
        Err(e) => return fail_all(e),
    };
    let terms_client = llm_client(&llm_settings, feature::TERMS)
        .map(Arc::new)
        .unwrap_or_else(|_| Arc::clone(&client));
    let concurrency = llm_settings
        .target(feature::TRANSLATE)
        .map(|(p, _)| p.concurrency)
        .unwrap_or(8);
    if let Some(first) = files.first() {
        emit(
            app,
            TranslateEvent {
                job,
                index: 0,
                file: first.clone(),
                stage: "prepare".into(),
                done: 0,
                total: 0,
                message: Some("加载版面模型（首次使用需下载约 130 MB）".into()),
                outputs: vec![],
                stats: None,
            },
        );
    }
    let layout = match layout_model(app, &opts.layout_model) {
        Ok(m) => m,
        Err(e) => return fail_all(e),
    };
    let ocr: Option<Arc<dyn OcrEngine>> = if opts.ocr_scanned {
        app.state::<EngineState>()
            .engines(&settings.engine(), 1)
            .ok()
            .and_then(|mut v| v.pop())
    } else {
        None
    };
    let cache: Option<PathBuf> = app.path().app_cache_dir().ok().map(|d| d.join("translate"));
    let glossary = if opts.glossary.trim().is_empty() {
        Ok(vec![])
    } else {
        anytools_translate::translator::load_glossary(
            std::path::Path::new(opts.glossary.trim()),
            &opts.target_lang,
        )
        .map_err(|e| e.to_string())
    };
    let glossary = match glossary {
        Ok(g) => g,
        Err(e) => return fail_all(e),
    };
    let res = Resources {
        pdf,
        layout: &layout,
        ocr,
    };
    for (index, file) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            emit(
                app,
                TranslateEvent {
                    job,
                    index,
                    file: file.clone(),
                    stage: "cancelled".into(),
                    done: 0,
                    total: 0,
                    message: None,
                    outputs: vec![],
                    stats: None,
                },
            );
            continue;
        }
        let mut tr = Translator::new(
            Arc::clone(&client),
            Arc::clone(&terms_client),
            &opts.source_lang,
            &opts.target_lang,
            &opts.prompt,
            cache.as_deref(),
        );
        tr.concurrency = concurrency;
        tr.glossary = glossary.clone();
        // 进度事件节流：同一阶段 100 ms 内只发一次（阶段切换和完成总会发）
        let last = Mutex::new((String::new(), Instant::now()));
        let progress = |stage: Stage, done: usize, total: usize| {
            let name = match stage {
                Stage::Layout => "layout",
                Stage::Terms => "terms",
                Stage::Translate => "translate",
                Stage::Render => "render",
            };
            if let Ok(mut l) = last.lock() {
                if l.0 == name && done < total && l.1.elapsed().as_millis() < 100 {
                    return;
                }
                *l = (name.to_owned(), Instant::now());
            }
            emit(
                app,
                TranslateEvent {
                    job,
                    index,
                    file: file.clone(),
                    stage: name.into(),
                    done,
                    total,
                    message: None,
                    outputs: vec![],
                    stats: None,
                },
            );
        };
        let r = anytools_translate::translate_pdf(
            std::path::Path::new(file),
            opts,
            &res,
            &mut tr,
            cancel,
            &progress,
        );
        let (stage, message, outputs, stats) = match r {
            Ok(Outputs { mono, dual, stats }) => (
                "done",
                None,
                [mono, dual]
                    .into_iter()
                    .flatten()
                    .map(|p| p.display().to_string())
                    .collect(),
                Some(stats),
            ),
            Err(anytools_translate::TranslateError::Cancelled) => ("cancelled", None, vec![], None),
            Err(e) => ("failed", Some(e.to_string()), vec![], None),
        };
        emit(
            app,
            TranslateEvent {
                job,
                index,
                file: file.clone(),
                stage: stage.into(),
                done: 1,
                total: 1,
                message,
                outputs,
                stats,
            },
        );
    }
}
