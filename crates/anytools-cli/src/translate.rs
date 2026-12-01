//! `anytools translate`：保留版面翻译 PDF，输出单语与双语对照 PDF。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use anytools_engines::llm::{self, LlmClient, LlmConfig};
use anytools_engines::{Device, LocalConfig, credentials};
use anytools_pdf::PdfTool;
use anytools_translate::{LayoutModel, Resources, Stage, TranslateOptions, Translator};
use clap::Args;

#[derive(Args)]
pub struct TranslateArgs {
    /// 要翻译的 PDF（可多个）
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    /// 目标语言，如 zh-CN、en、ja
    #[arg(long, default_value = "zh-CN")]
    to: String,
    /// 源语言，auto 为自动
    #[arg(long, default_value = "auto")]
    from: String,
    /// 大模型服务预设（deepseek、openai、qwen、zhipu、siliconflow、ollama……）
    #[arg(long, default_value = "deepseek")]
    service: String,
    /// 模型名，默认用服务预设的默认模型
    #[arg(long, default_value = "")]
    model: String,
    /// 服务地址，默认用预设地址
    #[arg(long, default_value = "")]
    base_url: String,
    /// 页范围，如 1-3,5
    #[arg(long, default_value = "")]
    pages: String,
    /// 不输出单语 PDF
    #[arg(long)]
    no_mono: bool,
    /// 不输出双语 PDF
    #[arg(long)]
    no_dual: bool,
    /// 双语方式：side（左右并排）或 alternate（交替页）
    #[arg(long, default_value = "side")]
    dual_mode: String,
    /// 双语对照时译文在前
    #[arg(long)]
    translation_first: bool,
    /// 也翻译参考文献
    #[arg(long)]
    translate_references: bool,
    /// 翻译表格文字
    #[arg(long)]
    translate_tables: bool,
    /// 只保留翻译过的页
    #[arg(long)]
    only_translated: bool,
    /// 术语表 CSV（source,target[,tgt_lng]）
    #[arg(long, default_value = "")]
    glossary: String,
    /// 关闭自动术语提取
    #[arg(long)]
    no_auto_terms: bool,
    /// 追加的翻译要求
    #[arg(long, default_value = "")]
    prompt: String,
    /// 译文字体：auto、serif、sans 或字体文件路径
    #[arg(long, default_value = "auto")]
    font: String,
    /// 版面模型：pp-doclayoutv3、pp-doclayout-m、pp-doclayout-s
    #[arg(long, default_value = "pp-doclayoutv3")]
    layout_model: String,
    /// 推理设备：auto / cpu / directml[:N] / cuda[:N]
    #[arg(long, default_value = "auto")]
    device: Device,
    /// 并发请求数
    #[arg(long, default_value_t = 8)]
    concurrency: usize,
    /// 每秒请求数上限，0 为不限
    #[arg(long, default_value_t = 0.0)]
    qps: f32,
    /// 没有文字层的页（扫描件、纯图片）先用本地 OCR 识别再翻译，译文画在白底上
    #[arg(long)]
    ocr: bool,
    /// 跳过文档末尾的页数
    #[arg(long, default_value_t = 0)]
    skip_last_pages: usize,
    /// 不使用缓存的译文
    #[arg(long)]
    ignore_cache: bool,
    /// 另存术语表（含自动提取的术语）
    #[arg(long)]
    save_glossary: bool,
    /// 输出目录，默认与原文件同目录
    #[arg(long, short)]
    output_dir: Option<PathBuf>,
}

fn client(a: &TranslateArgs) -> Result<LlmClient> {
    let preset = llm::preset(&a.service).with_context(|| {
        format!(
            "未知的服务 {}，可用：{}",
            a.service,
            llm::presets()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>()
                .join("、")
        )
    })?;
    let key = credentials::vlm_key(&a.service);
    if preset.needs_key && key.is_none() {
        anyhow::bail!(
            "缺少 {} 的 API Key：请在终端运行 `anytools auth set vlm_{}`，或设置环境变量 ANYTOOLS_VLM_{}_API_KEY",
            a.service,
            a.service,
            a.service.to_uppercase()
        );
    }
    let mut cfg = LlmConfig::from_preset(&preset, key, &a.model, &a.base_url);
    cfg.timeout_secs = 180;
    cfg.qps = a.qps;
    Ok(LlmClient::new(cfg)?)
}

pub fn run(a: TranslateArgs) -> Result<()> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let c = Arc::clone(&cancel);
        let _ = ctrlc::set_handler(move || c.store(true, Ordering::Relaxed));
    }
    anytools_engines::local::set_models_dir(&crate::default_models_dir());
    let opts = TranslateOptions {
        source_lang: a.from.clone(),
        target_lang: a.to.clone(),
        pages: a.pages.clone(),
        mono: !a.no_mono,
        dual: !a.no_dual,
        dual_mode: a.dual_mode.clone(),
        translation_first: a.translation_first,
        skip_references: !a.translate_references,
        translate_tables: a.translate_tables,
        only_translated_pages: a.only_translated,
        glossary: a.glossary.clone(),
        auto_terms: !a.no_auto_terms,
        prompt: a.prompt.clone(),
        font: a.font.clone(),
        ocr_scanned: a.ocr,
        layout_model: a.layout_model.clone(),
        output_dir: a
            .output_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        skip_last_pages: a.skip_last_pages,
        ignore_cache: a.ignore_cache,
        save_glossary: a.save_glossary,
    };
    let pdf = PdfTool::new()?;
    eprintln!("加载版面模型 {}…", opts.layout_model);
    let layout = LayoutModel::new(
        &opts.layout_model,
        &LocalConfig {
            device: a.device,
            ..Default::default()
        },
    )?;
    let client = Arc::new(client(&a)?);
    eprintln!("翻译模型：{}", client.model());
    let cache = dirs::cache_dir().map(|d| d.join("anytools").join("translate"));
    let ocr: Option<Arc<dyn anytools_core::OcrEngine>> = if a.ocr {
        eprintln!("加载本地 OCR 引擎…");
        Some(Arc::new(anytools_engines::LocalEngine::new(LocalConfig {
            device: a.device,
            models_dir: Some(crate::default_models_dir()),
            ..Default::default()
        })?))
    } else {
        None
    };
    let res = Resources {
        pdf: &pdf,
        layout: &layout,
        ocr,
    };
    for input in &a.inputs {
        let mut tr = Translator::new(
            Arc::clone(&client),
            Arc::clone(&client),
            &opts.source_lang,
            &opts.target_lang,
            &opts.prompt,
            cache.as_deref(),
        );
        tr.concurrency = a.concurrency;
        if !opts.glossary.is_empty() {
            tr.glossary = anytools_translate::translator::load_glossary(
                std::path::Path::new(&opts.glossary),
                &opts.target_lang,
            )?;
        }
        eprintln!("翻译 {}", input.display());
        let out = anytools_translate::translate_pdf(
            input,
            &opts,
            &res,
            &mut tr,
            &cancel,
            &|stage, d, t| {
                let name = match stage {
                    Stage::Layout => "版面分析",
                    Stage::Terms => "提取术语",
                    Stage::Translate => "翻译",
                    Stage::Render => "排版输出",
                };
                eprint!("\r{name} {d}/{t}        ");
            },
        )?;
        eprintln!();
        let s = &out.stats;
        eprintln!(
            "完成：{} 页，{} 段（缓存 {}，失败 {}，排版溢出 {}），术语 {} 条，{} 次请求，token {}+{}；版面 {:.1}s，翻译 {:.1}s，总计 {:.1}s",
            s.pages,
            s.paragraphs,
            s.cached,
            s.failed,
            s.overflow,
            s.terms,
            s.requests,
            s.prompt_tokens,
            s.completion_tokens,
            s.layout_ms as f64 / 1000.0,
            s.translate_ms as f64 / 1000.0,
            s.elapsed_ms as f64 / 1000.0
        );
        for p in [&out.mono, &out.dual].into_iter().flatten() {
            println!("{}", p.display());
        }
    }
    Ok(())
}
