//! PaddleOCR-VL（百度 AI Studio 异步任务接口）：整份文档转 Markdown，公式为 LaTeX，表格为 HTML。
//!
//! 与逐页的 PaddleOCR 引擎共用访问令牌（`paddle_aistudio/token`）。流程：
//! `POST /api/v2/ocr/jobs`（multipart：`file`、`model`、`optionalPayload`、`pageRanges`）→
//! 轮询 `GET /api/v2/ocr/jobs/{id}` → 下载 `resultUrl.jsonUrl`（JSONL，每行
//! `result.layoutParsingResults[]`，每项一页：`markdown.text` 与 `markdown.images`）。
//! 本地上传不超过 50 MB、每次不超过 1000 页。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anytools_core::EngineError;
use serde_json::{Value, json};

use super::mineru::{Output, Progress};
use super::paddle::{JOBS, api_error, read_api};
use super::*;

/// 默认模型。
pub const DEFAULT_MODEL: &str = "PaddleOCR-VL-1.5";
/// PaddleOCR-VL 排队已满时改用的版面解析模型。
pub const STRUCTURE_MODEL: &str = "PP-StructureV3";
/// 可选模型（结果格式相同）。
pub const MODELS: &[&str] = &["PaddleOCR-VL-1.5", "PaddleOCR-VL", "PP-StructureV3"];
/// 本地上传的大小上限。
const MAX_UPLOAD: usize = 50 * 1024 * 1024;

/// 转换选项。
#[derive(Debug, Clone)]
pub struct Options {
    /// PaddleOCR（AI Studio）的配置，需要 `token`。
    pub config: OnlineConfig,
    /// 模型；为空时用 [`DEFAULT_MODEL`]，排队已满再改用 [`STRUCTURE_MODEL`]。
    pub model: String,
    /// 页码范围，如 `1-10,15`；为空表示全部。
    pub page_ranges: Option<String>,
    /// 等待解析完成的最长时间；为 0 时 30 分钟。
    pub deadline_secs: u64,
}

/// PaddleOCR（AI Studio）的预设，取令牌用。
pub fn token_preset() -> Preset {
    super::paddle::preset()
}

/// 把 `input`（PDF 或图片）转成 Markdown，结果放在 `out_dir/<文件名>/` 下：`<文件名>.md` 与图片。
pub fn convert(
    input: &Path,
    out_dir: &Path,
    opts: &Options,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(Progress),
) -> Result<Output, EngineError> {
    let token = opts.config.require("token", "访问令牌")?;
    let auth = format!("bearer {token}");
    let data = std::fs::read(input)
        .map_err(|e| EngineError::InvalidInput(format!("无法读取 {}：{e}", input.display())))?;
    if data.len() > MAX_UPLOAD {
        // 超限属于服务端限制，交给后备方式处理
        return Err(EngineError::Inference(format!(
            "文件 {} MB，超过 PaddleOCR-VL 本地上传上限 50 MB",
            data.len() / 1024 / 1024
        )));
    }
    let name = input
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document.pdf")
        .to_owned();
    let stem = input
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("document")
        .to_owned();
    let mime = match input
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("bmp") => "image/bmp",
        Some("webp") => "image/webp",
        Some("tif" | "tiff") => "image/tiff",
        _ => "application/octet-stream",
    };
    // 未指定模型时：PaddleOCR-VL 排队已满就改用 PP-StructureV3（同一接口、同样输出 Markdown + LaTeX）
    let models: Vec<&str> = if opts.model.trim().is_empty() {
        vec![DEFAULT_MODEL, STRUCTURE_MODEL]
    } else {
        vec![opts.model.trim()]
    };
    let payload = json!({
        "useDocOrientationClassify": false,
        "useDocUnwarping": false,
        "useChartRecognition": false,
        "prettifyMarkdown": true,
    })
    .to_string();

    on_progress(Progress::Uploading);
    let upload = agent(Duration::from_secs(900));
    let mut v = None;
    for (mi, model) in models.iter().enumerate() {
        let last_model = mi + 1 == models.len();
        let mut form = Multipart::new()
            .text("model", model)
            .text("optionalPayload", &payload);
        if let Some(r) = opts.page_ranges.as_deref().filter(|r| !r.trim().is_empty()) {
            form = form.text("pageRanges", r.trim());
        }
        let (ct, body) = form.file("file", &name, mime, &data).finish();
        // 队列已满、限流时稍等再提交：最后一个模型最多重试 3 次（间隔 5 / 10 / 20 s），其余 1 次
        let retries = if last_model { 3 } else { 1 };
        let mut attempt = 0;
        let r = loop {
            let r = read_api(
                upload
                    .post(JOBS)
                    .header("Authorization", &auth)
                    .header("Content-Type", &ct)
                    .send(&body[..]),
            );
            match r {
                Err(EngineError::RateLimited(msg)) if attempt < retries => {
                    let wait = 5u64 << attempt;
                    tracing::info!(%msg, model, wait, "PaddleOCR 繁忙，稍后重试提交");
                    on_progress(Progress::Running {
                        state: "queue-full".into(),
                        extracted: 0,
                        total: 0,
                    });
                    for _ in 0..wait * 2 {
                        if cancel.load(Ordering::Relaxed) {
                            return Err(EngineError::Cancelled);
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    attempt += 1;
                }
                r => break r,
            }
        };
        match r {
            Ok(x) => {
                tracing::info!(model, "PaddleOCR 任务已提交");
                v = Some(x);
                break;
            }
            Err(EngineError::RateLimited(msg)) if !last_model => {
                tracing::warn!(%msg, model, "排队已满，换下一个模型");
            }
            Err(e) => return Err(e),
        }
    }
    let v = v.ok_or_else(|| EngineError::RateLimited("PaddleOCR 任务队列已满".into()))?;
    let job = v
        .pointer("/data/jobId")
        .and_then(Value::as_str)
        .ok_or_else(|| EngineError::Inference("提交任务后没有返回 jobId".into()))?
        .to_owned();

    let http = agent(Duration::from_secs(60));
    let deadline = Duration::from_secs(if opts.deadline_secs == 0 {
        1800
    } else {
        opts.deadline_secs
    });
    let start = Instant::now();
    let json_url = loop {
        for _ in 0..6 {
            if cancel.load(Ordering::Relaxed) {
                return Err(EngineError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if start.elapsed() > deadline {
            return Err(EngineError::Timeout(format!(
                "解析超过 {} 秒",
                deadline.as_secs()
            )));
        }
        let s = read_api(
            http.get(format!("{JOBS}/{job}"))
                .header("Authorization", &auth)
                .call(),
        )?;
        api_error(&s)?;
        let d = &s["data"];
        match d["state"].as_str().unwrap_or("pending") {
            "done" => {
                break d
                    .pointer("/resultUrl/jsonUrl")
                    .and_then(Value::as_str)
                    .ok_or_else(|| EngineError::Inference("任务完成但没有结果地址".into()))?
                    .to_owned();
            }
            "failed" => {
                return Err(EngineError::Inference(
                    d["errorMsg"].as_str().unwrap_or("解析失败").to_owned(),
                ));
            }
            state => on_progress(Progress::Running {
                state: state.to_owned(),
                extracted: count(&d["extractProgress"]["extractedPages"]),
                total: count(&d["extractProgress"]["totalPages"]),
            }),
        }
    };

    on_progress(Progress::Downloading);
    let (status, text) = read_text(agent(Duration::from_secs(300)).get(&json_url).call())?;
    check_status(status, &text)?;
    if let Some(dump) = std::env::var_os("ANYTOOLS_PADDLE_VL_DUMP") {
        let _ = std::fs::write(dump, &text);
    }
    let pages = parse_jsonl(&text)?;
    let dir = out_dir.join(&stem);
    let io = |e: std::io::Error| EngineError::Inference(format!("写入结果失败：{e}"));
    std::fs::create_dir_all(&dir).map_err(io)?;
    let img_http = agent(Duration::from_secs(120));
    let mut markdown = String::new();
    for p in &pages {
        for (rel, url) in &p.images {
            // 只接受相对路径，防止写到输出目录以外
            let rel_path = Path::new(rel);
            if rel_path.is_absolute()
                || rel_path
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                continue;
            }
            let target = dir.join(rel_path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(io)?;
            }
            match download(&img_http, url) {
                Ok(bytes) => std::fs::write(&target, bytes).map_err(io)?,
                Err(e) => tracing::warn!(image = %rel, error = %e, "PaddleOCR-VL 图片下载失败"),
            }
        }
        let t = p.text.trim();
        if !t.is_empty() {
            markdown.push_str(t);
            markdown.push_str("\n\n");
        }
    }
    let md_path = dir.join(format!("{stem}.md"));
    std::fs::write(&md_path, markdown.trim_end().to_owned() + "\n").map_err(io)?;
    Ok(Output {
        markdown: md_path,
        dir,
    })
}

fn download(http: &ureq::Agent, url: &str) -> Result<Vec<u8>, EngineError> {
    let mut resp = http.get(url).call().map_err(transport)?;
    let status = resp.status().as_u16();
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(100 * 1024 * 1024)
        .read_to_vec()
        .map_err(transport)?;
    check_status(status, "")?;
    Ok(bytes)
}

/// 页数字段可能是数字也可能是字符串。
fn count(v: &Value) -> u32 {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0) as u32
}

/// 一页的 Markdown 与图片（相对路径 → 下载地址）。
#[derive(Debug, Clone, PartialEq)]
pub struct PageMarkdown {
    pub text: String,
    pub images: Vec<(String, String)>,
}

/// 解析结果 JSONL：每行 `result.layoutParsingResults[]`，按出现顺序即页序。
pub fn parse_jsonl(text: &str) -> Result<Vec<PageMarkdown>, EngineError> {
    let mut pages = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v = parse_json(line)?;
        api_error(&v)?;
        let Some(list) = v
            .pointer("/result/layoutParsingResults")
            .and_then(Value::as_array)
        else {
            return Err(EngineError::Inference(
                "结果中没有 layoutParsingResults".into(),
            ));
        };
        for r in list {
            let md = &r["markdown"];
            let images = md["images"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            pages.push(PageMarkdown {
                text: md["text"].as_str().unwrap_or_default().to_owned(),
                images,
            });
        }
    }
    if pages.is_empty() {
        return Err(EngineError::Inference("结果为空".into()));
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_layout_results() {
        let text = r##"{"result":{"layoutParsingResults":[{"markdown":{"text":"# 标题\n\n$$x^2$$","images":{"imgs/a.jpg":"https://e/a.jpg"}}},{"markdown":{"text":"第二页","images":{}}}]},"errorCode":0}

{"result":{"layoutParsingResults":[{"markdown":{"text":"第三页"}}]}}"##;
        let p = parse_jsonl(text).unwrap();
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].text, "# 标题\n\n$$x^2$$");
        assert_eq!(
            p[0].images,
            vec![("imgs/a.jpg".to_owned(), "https://e/a.jpg".to_owned())]
        );
        assert_eq!(p[2].text, "第三页");
    }

    #[test]
    fn empty_or_error_results() {
        assert!(parse_jsonl("").is_err());
        assert!(matches!(
            parse_jsonl(r#"{"errorCode":12001,"errorMsg":"quota"}"#),
            Err(EngineError::QuotaExceeded(_))
        ));
    }

    #[test]
    fn page_counts_accept_strings() {
        assert_eq!(count(&json!("12")), 12);
        assert_eq!(count(&json!(3)), 3);
        assert_eq!(count(&Value::Null), 0);
    }
}
