//! 视觉大模型（OpenAI Chat Completions 兼容协议）。
//!
//! - [`VlmReviewer`]：模式 B，对照页面图片校对 OCR 行，只返回需要修改的行。
//! - [`VlmEngine`]：模式 A，VLM 作为识别引擎。有检测引擎时坐标来自检测框、文字由 VLM 给出；
//!   没有时只输出文字（框为占位，不能用于文字层）。
//!
//! 实测（2026-11-26）：DeepSeek `deepseek-flash` 默认先思考，一页要 12~40 s；
//! 传 `thinking: {type: disabled}` 后约 1.3 s，校对结果相同，所以预设里默认关闭思考。

use std::sync::Arc;
use std::time::Instant;

use anytools_core::review::{self, Guard, ReviewOutcome, Reviewer};
use anytools_core::{EngineError, EngineInfo, EngineKind, OcrEngine, PageResult};
use image::RgbImage;
use serde_json::Value;

pub use crate::llm::{
    LlmClient, LlmConfig, VlmClient, VlmConfig, VlmPreset, extract_json, presets,
};

/// 读取 `{"<key>":[{"id":0,"text":"..."}]}`。
pub(crate) fn id_texts(v: &Value, key: &str) -> Vec<(usize, String)> {
    v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| {
            let id = x["id"]
                .as_u64()
                .or_else(|| x["id"].as_str().and_then(|s| s.trim().parse().ok()))?;
            Some((id as usize, x["text"].as_str()?.to_owned()))
        })
        .collect()
}

/// 交给复核的行：“编号: 文本”。含公式（LaTeX）的行不送审，避免模型改写公式。
fn numbered(page: &PageResult) -> String {
    page.blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| b.formula.is_none())
        .map(|(i, b)| format!("{i}: {}", b.text))
        .collect::<Vec<_>>()
        .join("\n")
}

const REVIEW_PROMPT: &str = "下面是这张图片的 OCR 结果，每行格式为“编号: 文本”。请对照图片逐行校对，\
只返回识别有误、需要修改的行；没有错误的行不要返回。\
规则：每行只改错字、漏字、多字和错误的标点符号；不要改空格和排版；不要合并、拆分、新增或删除行；\
不要使用 LaTeX、Markdown 等标记（不要出现 $、\\、_、^、{、}），公式和上下标保持原 OCR 的纯文本写法，只改其中认错的字符；\
表格中每个编号对应固定位置的单元格，不要把相邻单元格的内容挪过来；\
看不清的地方保持原样；只纠正 OCR 认错的字，原书的用字和写法即使你认为不规范也要保留；看不清的上下标不要猜。\
只输出 JSON：{\"fixes\":[{\"id\":编号,\"text\":\"改正后的整行文字\"}]}，没有错误时输出 {\"fixes\":[]}。\n\nOCR 结果：\n";

const TRANSCRIBE_LINES_PROMPT: &str = "下面是检测到的文字行，每行格式为“编号: 初步识别结果”，按图片中从上到下的顺序排列。\
请对照图片给出每一行的准确文字（初步结果可能有错）。不要合并、拆分或新增行。\
只输出 JSON：{\"lines\":[{\"id\":编号,\"text\":\"该行文字\"}]}。\n\n";

const TRANSCRIBE_PROMPT: &str = "请按阅读顺序转写图片中的全部文字，每个视觉上的文本行作为一项，不要遗漏、不要添加。\
数学公式用 LaTeX 表示。只输出 JSON：{\"lines\":[\"第一行\",\"第二行\"]}。";

/// 模式 B：VLM 复核器。
pub struct VlmReviewer {
    client: VlmClient,
    guard: Guard,
}

impl VlmReviewer {
    pub fn new(client: VlmClient, guard: Guard) -> Self {
        Self { client, guard }
    }
}

impl Reviewer for VlmReviewer {
    fn name(&self) -> &str {
        self.client.model()
    }

    fn review(&self, image: &RgbImage, page: &PageResult) -> Result<ReviewOutcome, EngineError> {
        let start = Instant::now();
        if page.blocks.is_empty() {
            return Ok(ReviewOutcome {
                model: self.client.model().to_owned(),
                ..Default::default()
            });
        }
        let v = self
            .client
            .ask_json(image, &format!("{REVIEW_PROMPT}{}", numbered(page)))?;
        let mut fixes = id_texts(&v, "fixes");
        fixes.retain(|(i, _)| page.blocks.get(*i).is_some_and(|b| b.formula.is_none()));
        Ok(ReviewOutcome {
            changes: review::evaluate(page, &fixes, &self.guard),
            elapsed_ms: start.elapsed().as_millis() as u64,
            model: self.client.model().to_owned(),
        })
    }
}

/// 模式 A：VLM 作为识别引擎。
pub struct VlmEngine {
    info: EngineInfo,
    client: VlmClient,
    detector: Option<Arc<dyn OcrEngine>>,
}

impl VlmEngine {
    /// `id` 如 `vlm_deepseek`。`detector` 提供行框（通常是本地引擎）。
    pub fn new(
        id: &str,
        name: &str,
        client: VlmClient,
        detector: Option<Arc<dyn OcrEngine>>,
    ) -> Self {
        Self {
            info: EngineInfo {
                id: id.into(),
                name: name.into(),
                kind: EngineKind::Vlm,
                key_url: None,
                homepage: None,
                has_boxes: detector.is_some(),
            },
            client,
            detector,
        }
    }
}

impl OcrEngine for VlmEngine {
    fn info(&self) -> &EngineInfo {
        &self.info
    }

    fn recognize(&self, image: &RgbImage) -> Result<PageResult, EngineError> {
        let start = Instant::now();
        let mut page = match &self.detector {
            Some(det) => {
                let mut page = det.recognize(image)?;
                if !page.blocks.is_empty() {
                    let v = self.client.ask_json(
                        image,
                        &format!("{TRANSCRIBE_LINES_PROMPT}{}", numbered(&page)),
                    )?;
                    // 转写允许比复核更大的改动，但仍拒绝整行换成无关内容
                    let guard = Guard {
                        max_edit_ratio: 0.8,
                        min_edits_allowed: 3,
                        ..Guard::default()
                    };
                    let outcome = ReviewOutcome {
                        changes: review::evaluate(&page, &id_texts(&v, "lines"), &guard),
                        ..Default::default()
                    };
                    review::apply(&mut page, &outcome);
                }
                page
            }
            None => {
                let v = self.client.ask_json(image, TRANSCRIBE_PROMPT)?;
                let lines: Vec<String> = v["lines"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l.as_str().map(str::to_owned))
                    .collect();
                PageResult {
                    width: image.width(),
                    height: image.height(),
                    blocks: crate::online::spread_lines(
                        &lines.join("\n"),
                        image.width(),
                        image.height(),
                    ),
                    ..Default::default()
                }
            }
        };
        page.elapsed_ms = start.elapsed().as_millis() as u64;
        page.engine = self.info.id.clone();
        Ok(page)
    }
}

/// 一页中最低的置信度，用于“只复核含低置信度行的页”。
pub fn min_score(page: &PageResult) -> f32 {
    page.blocks.iter().map(|b| b.score).fold(1.0, f32::min)
}

#[cfg(test)]
mod tests {
    use anytools_core::TextBlock;

    use super::*;

    #[test]
    fn extracts_json_from_fenced_reply() {
        let v =
            extract_json("好的：\n```json\n{\"fixes\":[{\"id\":\"2\",\"text\":\"干涉\"}]}\n```")
                .unwrap();
        assert_eq!(id_texts(&v, "fixes"), vec![(2, "干涉".to_owned())]);
        assert!(extract_json("没有").is_err());
    }

    /// 需要 `DEEPSEEK_API_KEY`：用样张的 OCR 结果故意改错两处，看能否改回。
    #[test]
    #[ignore]
    fn live_deepseek_review() {
        let Ok(key) = std::env::var("DEEPSEEK_API_KEY") else {
            return;
        };
        let ds = presets().into_iter().find(|p| p.id == "deepseek").unwrap();
        let reviewer = VlmReviewer::new(
            VlmClient::new(VlmConfig::from_preset(&ds, Some(key), "", "")).unwrap(),
            Guard::default(),
        );
        let img = crate::online::test_image();
        let page = PageResult {
            width: img.width(),
            height: img.height(),
            blocks: vec![
                TextBlock::from_rect("AnyTools online engine test", [30., 25., 560., 75.], 0.99),
                TextBlock::from_rect(
                    "Recognize anyth1ng. Own your dafa.",
                    [30., 90., 620., 130.],
                    0.8,
                ),
                TextBlock::from_rect("识别任何文宇 2026", [30., 150., 360., 200.], 0.7),
            ],
            ..Default::default()
        };
        let out = reviewer.review(&img, &page).unwrap();
        eprintln!("{out:#?}");
        let mut p = page.clone();
        review::apply(&mut p, &out);
        assert_eq!(p.blocks[1].text, "Recognize anything. Own your data.");
        assert_eq!(p.blocks[2].text, "识别任何文字 2026");
    }
}
