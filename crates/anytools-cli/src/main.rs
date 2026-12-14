//! AnyTools 命令行。
//!
//! ```text
//! anytools ocr a.png b.jpg --parser multi_para --format json
//! ```

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};
use anytools_core::tbpu::Parser as Tbpu;
use anytools_core::{EngineError, OcrEngine};
use std::sync::Arc;

use anytools_engines::credentials;
use anytools_engines::formula;
use anytools_engines::online::{self, mineru};
use anytools_engines::vlm::{self, VlmClient, VlmConfig, VlmEngine};
use anytools_engines::{
    ChainEngine, Device, FormulaEngine, FormulaModel, LocalConfig, LocalEngine, LocalModel,
};
use anytools_pdf::PdfTool;
use anytools_pdf::pipeline::{PageStatus, Progress};
use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(name = "anytools", version, about = "AnyTools：本地优先的 OCR 工具")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 识别图片中的文字
    Ocr(OcrArgs),
    /// 对 PDF 页面做识别测速（渲染 + OCR），输出每页用时与汇总
    Bench(BenchArgs),
    /// 把文档转成 Markdown（公式为 LaTeX）：依次尝试 MinerU、PaddleOCR-VL、本地识别
    /// （PP-OCR + 公式识别，只支持 PDF 与图片），未配置令牌或失败时换下一个
    Md(MdArgs),
    /// 列出可用的在线引擎及其密钥环境变量
    Engines,
    /// 交互式配置在线引擎与视觉大模型的凭据（隐藏输入，存入系统凭据管理器，与桌面应用共用）
    Auth {
        #[command(subcommand)]
        cmd: Option<auth::AuthCmd>,
    },
    /// 以 stdio MCP 服务运行，供 Claude Code、Codex 等智能体调用（识别图片、读取与搜索扫描件 PDF）
    Mcp(McpArgs),
    /// 为扫描件 PDF 添加不可见文字层，生成可搜索 PDF（类似 ocrmypdf）
    Pdf(pdf::PdfArgs),
    /// 保留版面翻译 PDF（公式不动），输出单语与双语对照 PDF
    Translate(translate::TranslateArgs),
}

#[derive(Args)]
struct BenchArgs {
    /// PDF 路径
    pdf: PathBuf,
    #[command(flatten)]
    engine: EngineArgs,
    /// 页码范围（1 起始），如 1-20；默认全部
    #[arg(long, default_value = "")]
    pages: String,
    /// 渲染 DPI
    #[arg(long, default_value_t = 200.0)]
    dpi: f32,
    /// 并行识别的引擎实例数
    #[arg(long, default_value_t = 1)]
    workers: usize,
    /// 将每页识别文本写入该目录（page-0001.txt …）
    #[arg(long)]
    dump: Option<PathBuf>,
}

#[derive(Args)]
struct McpArgs {
    #[command(flatten)]
    engine: EngineArgs,
}

#[derive(Args)]
struct MdArgs {
    /// 输入文件（PDF、图片；MinerU 还支持 doc/docx、ppt/pptx）
    input: PathBuf,
    /// 输出目录，结果放在 <输出目录>/<文件名>/ 下；默认与输入同目录
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// 页码范围，如 1-10,15
    #[arg(long)]
    pages: Option<String>,
    /// 依次尝试的方式，逗号分隔：mineru（MinerU）、paddle_vl（PaddleOCR-VL，用 PaddleOCR 的令牌）、
    /// local（本地 PP-OCR + 公式识别）。未配置令牌或失败时换下一个
    #[arg(long, default_value = "mineru,paddle_vl,local")]
    via: String,
    /// 等同 `--via local`
    #[arg(long)]
    local: bool,
    /// 只用 `--via` 中的第一个方式，失败时直接报错
    #[arg(long)]
    no_fallback: bool,
    /// MinerU 模型：vlm（精度高）/ pipeline（速度快）
    #[arg(long, default_value = "vlm")]
    model: String,
    /// PaddleOCR 文档解析模型：PaddleOCR-VL-1.5 / PaddleOCR-VL / PP-StructureV3。
    /// 不指定时用 PaddleOCR-VL-1.5，排队已满再改用 PP-StructureV3
    #[arg(long, default_value = "")]
    paddle_model: String,
    /// 本地识别的公式模型：pp-formulanet_plus-m / pp-formulanet_plus-s / pp-formulanet_plus-l，
    /// 或 `llm[:服务[:模型]]` 交给视觉大模型
    #[arg(long, default_value = formula::DEFAULT_MODEL)]
    formula_model: String,
    /// 本地识别的推理设备：auto / cpu / directml[:N] / cuda[:N]
    #[arg(long, default_value = "auto")]
    device: Device,
}

fn run_md(args: MdArgs) -> Result<()> {
    let via: Vec<String> = if args.local {
        vec!["local".into()]
    } else {
        args.via
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    };
    if via.is_empty() {
        anyhow::bail!("--via 不能为空");
    }
    let out = args
        .output
        .clone()
        .or_else(|| args.input.parent().map(PathBuf::from))
        .unwrap_or_default();
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let cancel = Arc::clone(&cancel);
        let _ =
            ctrlc::set_handler(move || cancel.store(true, std::sync::atomic::Ordering::Relaxed));
    }
    let tries = if args.no_fallback { 1 } else { via.len() };
    let mut last_err = None;
    for (k, way) in via.iter().take(tries).enumerate() {
        let t = Instant::now();
        let r = match way.as_str() {
            "mineru" => md_online(&args, &out, &cancel, true),
            "paddle_vl" => md_online(&args, &out, &cancel, false),
            "local" => run_md_local(&args, &out, &cancel),
            other => anyhow::bail!("未知方式 {other}，可选 mineru、paddle_vl、local"),
        };
        match r {
            Ok(md) => {
                eprintln!("完成（{way}），用时 {:.1} s", t.elapsed().as_secs_f64());
                println!("{}", md.display());
                return Ok(());
            }
            Err(e) => {
                let fatal = e
                    .downcast_ref::<EngineError>()
                    .is_some_and(|e| !e.should_fallback());
                if fatal || k + 1 == tries {
                    return Err(e);
                }
                eprintln!("{way} 不可用：{e:#}；改用 {}", via[k + 1]);
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("没有可用的转换方式")))
}

/// MinerU（`mineru = true`）或 PaddleOCR-VL 在线转换。未配置令牌时返回 `NotConfigured`。
fn md_online(
    args: &MdArgs,
    out: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
    mineru: bool,
) -> Result<PathBuf> {
    let t = Instant::now();
    let progress = |p: mineru::Progress| match p {
        mineru::Progress::Uploading => eprintln!("上传中…"),
        mineru::Progress::Running {
            state,
            extracted,
            total,
        } => eprintln!(
            "{state} {extracted}/{total}（{:.0} s）",
            t.elapsed().as_secs_f64()
        ),
        mineru::Progress::Downloading => eprintln!("下载结果…"),
    };
    let r = if mineru {
        let mut config = credentials::online_config(&online::mineru_preset());
        if config.get("token").is_none() {
            return Err(EngineError::NotConfigured(
                "MinerU 令牌（运行 `anytools auth` 或设置 ANYTOOLS_MINERU_TOKEN）".into(),
            )
            .into());
        }
        config
            .fields
            .insert("model_version".into(), args.model.clone());
        eprintln!("使用 MinerU…");
        mineru::convert(
            &args.input,
            out,
            &mineru::Options {
                config,
                page_ranges: args.pages.clone(),
                deadline_secs: 0,
            },
            cancel,
            progress,
        )
    } else {
        let config = credentials::online_config(&online::paddle_vl::token_preset());
        if config.get("token").is_none() {
            return Err(EngineError::NotConfigured(
                "PaddleOCR 令牌（运行 `anytools auth` 或设置 ANYTOOLS_PADDLE_TOKEN）".into(),
            )
            .into());
        }
        eprintln!("使用 PaddleOCR 文档解析…");
        online::paddle_vl::convert(
            &args.input,
            out,
            &online::paddle_vl::Options {
                config,
                model: args.paddle_model.clone(),
                page_ranges: args.pages.clone(),
                deadline_secs: 0,
            },
            cancel,
            progress,
        )
    };
    Ok(r?.markdown)
}

/// 本地转 Markdown：本地 PP-OCR + 公式识别。
fn run_md_local(
    args: &MdArgs,
    out: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<PathBuf> {
    if !anytools_pdf::markdown::supported(&args.input) {
        return Err(EngineError::InvalidInput(format!(
            "本地识别只支持 PDF 和图片：{}",
            args.input.display()
        ))
        .into());
    }
    let t = Instant::now();
    eprintln!(
        "加载本地模型（公式模型 {}，首次使用需下载）…",
        args.formula_model
    );
    let models_dir = Some(default_models_dir());
    let formula = Arc::new(load_formula(
        &args.formula_model,
        &LocalConfig {
            device: args.device,
            models_dir: models_dir.clone(),
            ..Default::default()
        },
    )?);
    let local = LocalEngine::new(LocalConfig {
        device: args.device,
        models_dir,
        ..Default::default()
    })
    .context("加载本地引擎失败")?;
    let engine: Arc<dyn OcrEngine> = Arc::new(FormulaEngine::new(Arc::new(local), formula));
    let pdf = PdfTool::new()?;
    let mut done = 0usize;
    let mut total = 0usize;
    let md = anytools_pdf::markdown::convert_local(
        &pdf,
        &[engine],
        &args.input,
        out,
        args.pages.as_deref().unwrap_or(""),
        cancel,
        |p| match p {
            Progress::Planned { to_ocr, .. } => total = to_ocr,
            Progress::Page(r) => {
                done += 1;
                if let PageStatus::Failed { error } = &r.status {
                    eprintln!("第 {} 页识别失败：{error}", r.page);
                }
                eprintln!("{done}/{total}（{:.0} s）", t.elapsed().as_secs_f64());
            }
            _ => {}
        },
    )?;
    Ok(md)
}

/// 加载公式识别：本地模型键名，或 `llm[:服务[:模型]]` 用视觉大模型（服务默认 deepseek）。
fn load_formula(spec: &str, local: &LocalConfig) -> Result<FormulaModel> {
    if spec == formula::LLM_MODEL || spec.starts_with("llm:") {
        let mut parts = spec.splitn(3, ':').skip(1);
        let provider = parts.next().filter(|s| !s.is_empty()).unwrap_or("deepseek");
        let model = parts.next().unwrap_or("");
        let client = vlm_client(provider, model, "")?;
        eprintln!(
            "公式交给视觉大模型 {provider} / {} 识别（会把公式截图发给该服务）",
            client.model()
        );
        return FormulaModel::with_llm(client, local).context("加载版面模型失败");
    }
    FormulaModel::new(spec, local).context("加载公式模型失败")
}

/// 按服务预设构造 VLM 客户端。密钥、模型、地址都按“环境变量 → 凭据管理器（anytools auth）”取值。
pub(crate) fn vlm_client(provider: &str, model: &str, base_url: &str) -> Result<VlmClient> {
    let preset = vlm::presets()
        .into_iter()
        .find(|p| p.id == provider)
        .with_context(|| format!("未知的 VLM 服务 {provider}，可用：deepseek、qwen、siliconflow、zhipu、volcengine、openai、gemini、ollama、custom"))?;
    let key = credentials::vlm_key(provider);
    if preset.needs_key && key.is_none() {
        anyhow::bail!(
            "缺少 {provider} 的 API Key：请在终端运行 `anytools auth set vlm_{provider}`，或设置环境变量 ANYTOOLS_VLM_{}_API_KEY",
            provider.to_uppercase()
        );
    }
    let id = format!("vlm_{provider}");
    let saved = |field: &str, given: &str| {
        if given.trim().is_empty() {
            credentials::lookup(&id, field)
                .map(|(v, _)| v)
                .unwrap_or_default()
        } else {
            given.to_owned()
        }
    };
    let config = VlmConfig::from_preset(
        &preset,
        key,
        &saved("model", model),
        &saved("base_url", base_url),
    );
    Ok(VlmClient::new(config)?)
}

fn run_engines() {
    let mut all = online::presets();
    all.push(online::mineru_preset());
    for p in all {
        println!(
            "{:<16} {}{}",
            p.info.id,
            p.info.name,
            if p.verified { "" } else { "（未实测）" }
        );
        for f in &p.fields {
            println!(
                "    ANYTOOLS_{}_{:<14} {}{}",
                p.info.id.to_uppercase(),
                f.key.to_uppercase(),
                f.label,
                if f.default.is_empty() {
                    String::new()
                } else {
                    format!("（默认 {}）", f.default)
                }
            );
        }
        if let Some(u) = &p.info.key_url {
            println!("    获取 Key：{u}");
        }
    }
    println!("\n视觉大模型（--review <服务> 复核，或 --engine vlm_<服务> 识别）：");
    for p in vlm::presets() {
        println!(
            "{:<16} {}，默认模型 {}{}",
            p.id,
            p.name,
            if p.model.is_empty() {
                "（需填写）"
            } else {
                p.model
            },
            if p.verified { "" } else { "（未实测）" }
        );
        if p.needs_key {
            println!("    ANYTOOLS_VLM_{}_API_KEY", p.id.to_uppercase());
        }
        println!("    获取 Key：{}", p.key_url);
    }
}

#[derive(Args, Clone)]
pub(crate) struct EngineArgs {
    /// 引擎，逗号分隔即为 fallback 链，如 `paddle_aistudio,local`。local 为本地引擎；
    /// `vlm_<服务>`（如 vlm_deepseek）为视觉大模型识别（本地检测行框 + VLM 转写）；
    /// 密钥从环境变量读取（见 `anytools engines`）
    #[arg(long, default_value = "local")]
    pub(crate) engine: String,
    /// `vlm_<服务>` 引擎使用的模型（默认用预设模型）
    #[arg(long, default_value = "")]
    vlm_model: String,
    /// 本地模型：pp-ocrv6-tiny / pp-ocrv6-small / pp-ocrv6-medium / pp-ocrv5-mobile / pp-ocrv5-server
    #[arg(long, default_value = "pp-ocrv6-small")]
    pub(crate) model: LocalModel,
    /// 推理设备：auto / cpu / directml[:N] / cuda[:N]
    #[arg(long, default_value = "auto")]
    pub(crate) device: Device,
    /// CPU 线程数
    #[arg(long)]
    threads: Option<usize>,
    /// 模型目录（默认 %APPDATA%/anytools/models）
    #[arg(long)]
    models_dir: Option<PathBuf>,
    /// 启用文本行方向分类
    #[arg(long)]
    textline_orientation: bool,
    /// 识别数学公式并输出 LaTeX（行内 `$…$`，独立 `$$…$$`）。可用 `--formula=<模型>` 指定：
    /// pp-formulanet_plus-m（默认，约 590 MB）/ pp-formulanet_plus-s / pp-formulanet_plus-l，
    /// 或 `llm[:服务[:模型]]` 交给视觉大模型（如 `--formula=llm`、`--formula=llm:qwen:qwen-vl-plus`，快很多，会上传公式截图）
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = formula::DEFAULT_MODEL, value_name = "MODEL")]
    pub(crate) formula: Option<String>,
}

impl EngineArgs {
    /// 构造 `n` 个可并行使用的引擎。在线引擎在各实例间共享，本地引擎每个实例单独加载。
    pub(crate) fn build_many(&self, n: usize) -> Result<Vec<Arc<dyn OcrEngine>>> {
        let ids: Vec<&str> = self
            .engine
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if ids.is_empty() {
            anyhow::bail!("--engine 不能为空");
        }
        let presets = online::presets();
        let mut shared: Vec<Option<Arc<dyn OcrEngine>>> = Vec::new();
        for id in &ids {
            if *id == "local" || id.starts_with("vlm_") {
                shared.push(None);
                continue;
            }
            let p = presets.iter().find(|p| p.info.id == *id).with_context(|| {
                format!("未知引擎 {id}，可用：local 以及 `anytools engines` 列出的 id")
            })?;
            let e = online::build(id, credentials::online_config(p))
                .with_context(|| format!("{id} 初始化失败"))?;
            shared.push(Some(e));
        }
        let formula_model = self.formula_model()?;
        (0..n.max(1))
            .map(|_| {
                let list = shared
                    .iter()
                    .zip(&ids)
                    .map(|(s, id)| match s {
                        Some(e) => Ok(Arc::clone(e)),
                        None => {
                            let local = Arc::new(self.build_local()?) as Arc<dyn OcrEngine>;
                            match id.strip_prefix("vlm_") {
                                // 视觉大模型识别：本地引擎提供行框，VLM 给出文字
                                Some(provider) => {
                                    let client = vlm_client(provider, &self.vlm_model, "")?;
                                    let name = format!("VLM {}", client.model());
                                    Ok(Arc::new(VlmEngine::new(id, &name, client, Some(local)))
                                        as Arc<dyn OcrEngine>)
                                }
                                None => Ok(local),
                            }
                        }
                    })
                    .collect::<Result<Vec<_>>>()?;
                let engine = if list.len() == 1 {
                    list.into_iter().next().unwrap_or_else(|| unreachable!())
                } else {
                    Arc::new(ChainEngine::new(list)) as Arc<dyn OcrEngine>
                };
                Ok(match &formula_model {
                    Some(m) => {
                        Arc::new(FormulaEngine::new(engine, Arc::clone(m))) as Arc<dyn OcrEngine>
                    }
                    None => engine,
                })
            })
            .collect()
    }

    /// `--formula` 指定时加载公式模型（各并行实例共用一份）。
    fn formula_model(&self) -> Result<Option<Arc<FormulaModel>>> {
        let Some(name) = self.formula.as_deref() else {
            return Ok(None);
        };
        let t = Instant::now();
        let m = load_formula(
            name,
            &LocalConfig {
                device: self.device,
                threads: self.threads,
                models_dir: Some(self.models_dir.clone().unwrap_or_else(default_models_dir)),
                ..Default::default()
            },
        )?;
        tracing::info!("公式模型加载耗时 {:?}", t.elapsed());
        Ok(Some(Arc::new(m)))
    }

    pub(crate) fn uses_local(&self) -> bool {
        self.engine
            .split(',')
            .any(|s| s.trim() == "local" || s.trim().starts_with("vlm_"))
    }

    fn build_local(&self) -> Result<LocalEngine> {
        let models_dir = self
            .models_dir
            .clone()
            .or_else(|| Some(default_models_dir()));
        let t = Instant::now();
        let engine = LocalEngine::new(LocalConfig {
            model: self.model,
            device: self.device,
            models_dir,
            threads: self.threads,
            textline_orientation: self.textline_orientation,
            ..Default::default()
        })
        .context("加载本地引擎失败")?;
        tracing::info!("引擎加载耗时 {:?}", t.elapsed());
        Ok(engine)
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    /// 纯文本
    Text,
    /// 每张图一行 JSON（与 Umi-OCR 结果字段兼容）
    Json,
}

#[derive(Args)]
struct OcrArgs {
    /// 图片路径
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    #[command(flatten)]
    engine: EngineArgs,
    /// 排版解析方案：multi_para / multi_line / multi_none / single_para / single_line / single_none / single_code / none
    #[arg(long, default_value = "multi_para")]
    parser: Tbpu,
    #[arg(long, value_enum, default_value = "text")]
    format: Format,
}

fn run_ocr(args: OcrArgs) -> Result<()> {
    let engine = args.engine.build_many(1)?.remove(0);
    for path in &args.inputs {
        let img = image::open(path)
            .with_context(|| format!("无法打开图片 {}", path.display()))?
            .to_rgb8();
        let mut page = engine.recognize(&img)?;
        page.blocks = args.parser.run(page.blocks);
        match args.format {
            Format::Text => {
                if args.inputs.len() > 1 {
                    println!("===== {} =====", path.display());
                }
                print!("{}", page.text());
            }
            Format::Json => {
                let mut v = serde_json::to_value(&page)?;
                v["path"] = serde_json::Value::String(path.display().to_string());
                println!("{}", serde_json::to_string(&v)?);
            }
        }
        tracing::info!(
            "{}：{} 个文本块，识别 {} ms",
            path.display(),
            page.blocks.len(),
            page.elapsed_ms
        );
    }
    Ok(())
}

/// 默认模型目录 `%APPDATA%/anytools/models`；改名前的 `%APPDATA%/anyocr` 存在且新目录不存在时整体迁移。
pub(crate) fn default_models_dir() -> PathBuf {
    let Some(data) = dirs::data_dir() else {
        return PathBuf::from("models");
    };
    let new = data.join("anytools");
    let old = data.join("anyocr");
    if !new.exists() && old.is_dir() {
        let _ = std::fs::rename(&old, &new);
    }
    new.join("models")
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "anytools=info,warn,lopdf=error".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Ocr(a) => run_ocr(a),
        Command::Bench(a) => bench::run(a),
        Command::Md(a) => run_md(a),
        Command::Mcp(a) => mcp::run(a.engine),
        Command::Auth { cmd } => auth::run(cmd),
        Command::Engines => {
            run_engines();
            Ok(())
        }
        Command::Pdf(a) => pdf::run(a),
        Command::Translate(a) => translate::run(a),
    }
}

mod auth;
mod index;
mod mcp;
mod pdf;
mod translate;

mod bench {
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use anyhow::{Context, Result};
    use anytools_core::PageResult;
    use anytools_pdf::{PdfTool, RenderedPage, parse_page_ranges};

    use super::BenchArgs;

    pub fn run(args: BenchArgs) -> Result<()> {
        let pdf = PdfTool::new()?;
        let count = pdf.page_count(&args.pdf, None)?;
        let pages = parse_page_ranges(&args.pages, count).map_err(anyhow::Error::msg)?;
        if let Some(d) = &args.dump {
            std::fs::create_dir_all(d).context("无法创建输出目录")?;
        }
        let workers = args.workers.max(1);
        let engines = args.engine.build_many(workers)?;
        eprintln!(
            "文档 {} 页，测试 {} 页，DPI {}，{} 个引擎实例",
            count,
            pages.len(),
            args.dpi,
            workers
        );

        let total = Instant::now();
        let (tx, rx) = mpsc::sync_channel::<RenderedPage>(workers * 2);
        let rx = Arc::new(Mutex::new(rx));
        let (rtx, rrx) = mpsc::channel::<(usize, PageResult, u128)>();
        let handles: Vec<_> = engines
            .into_iter()
            .map(|engine| {
                let rx = Arc::clone(&rx);
                let rtx = rtx.clone();
                std::thread::spawn(move || {
                    loop {
                        let job = rx.lock().ok().and_then(|r| r.recv().ok());
                        let Some(page) = job else { break };
                        let t = Instant::now();
                        match engine.recognize(&page.image) {
                            Ok(mut res) => {
                                res.blocks = anytools_core::tbpu::Parser::MultiPara.run(res.blocks);
                                let _ = rtx.send((page.index, res, t.elapsed().as_millis()));
                            }
                            Err(e) => eprintln!("第 {} 页识别失败：{e}", page.index + 1),
                        }
                    }
                })
            })
            .collect();
        drop(rtx);

        let mut render_ms = 0u128;
        let mut t = Instant::now();
        pdf.render_pages(&args.pdf, None, &pages, args.dpi, 1080, |p| {
            render_ms += t.elapsed().as_millis();
            let ok = tx.send(p).is_ok();
            t = Instant::now();
            ok
        })?;
        drop(tx);

        let mut results: Vec<(usize, PageResult, u128)> = rrx.iter().collect();
        for h in handles {
            let _ = h.join();
        }
        let wall = total.elapsed();
        results.sort_by_key(|r| r.0);

        let mut ocr_ms = 0u128;
        let mut chars = 0usize;
        let mut score = 0f32;
        for (i, res, ms) in &results {
            ocr_ms += ms;
            let text = res.text();
            chars += text.chars().filter(|c| !c.is_whitespace()).count();
            score += res.mean_score();
            eprintln!(
                "第 {:>4} 页  {:>5} ms  {:>4} 块  均分 {:.3}  {}x{}",
                i + 1,
                ms,
                res.blocks.len(),
                res.mean_score(),
                res.width,
                res.height
            );
            if let Some(d) = &args.dump {
                std::fs::write(d.join(format!("page-{:04}.txt", i + 1)), text)?;
            }
        }
        let n = results.len().max(1) as f64;
        println!(
            "汇总：{} 页，总耗时 {:.1} s（{:.2} s/页），渲染累计 {:.1} s，OCR 累计 {:.1} s（单页均 {:.0} ms），字符 {}，平均置信度 {:.3}",
            results.len(),
            wall.as_secs_f64(),
            wall.as_secs_f64() / n,
            render_ms as f64 / 1000.0,
            ocr_ms as f64 / 1000.0,
            ocr_ms as f64 / n,
            chars,
            score as f64 / n
        );
        Ok(())
    }
}
