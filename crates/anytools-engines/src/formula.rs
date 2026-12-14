//! 公式识别：版面分析找出公式区域，用 PP-FormulaNet（本地）或视觉大模型把每个区域识别成 LaTeX。
//!
//! [`FormulaEngine`] 包装任意按行识别的引擎（本地、在线、引擎链）：
//! 1. PP-DocLayoutV3 检测行内公式 `inline_formula` 与独立公式 `display_formula`；
//! 2. 裁出公式区域，PP-FormulaNet 批量识别成 LaTeX；
//! 3. 用周围的背景色涂掉公式区域，再交给被包装的引擎识别文字，避免公式被拆成零散字符；
//! 4. 公式作为带 [`FormulaKind`] 标记的文本块并回结果，`text` 为 `$…$` / `$$…$$`。
//!
//! 公式步骤出错时记录日志并退回普通识别，不让整页失败。

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anytools_core::{EngineError, EngineInfo, FormulaKind, OcrEngine, PageResult, TextBlock};
use image::{Rgb, RgbImage};
use oar_ocr::predictors::{FormulaModelKind, FormulaRecognitionPredictor};

use crate::LocalConfig;
use crate::layout::LayoutModel;
use crate::llm::{Content, LlmClient};
use crate::local::{session_config, set_models_dir};

/// 可选的公式识别模型：(键, 显示名, 约略大小 MB)。第一个为默认。
pub const MODELS: &[(&str, &str, u32)] = &[
    ("pp-formulanet_plus-m", "PP-FormulaNet_plus-M", 592),
    ("pp-formulanet_plus-s", "PP-FormulaNet_plus-S", 232),
    ("pp-formulanet_plus-l", "PP-FormulaNet_plus-L", 734),
];

/// 默认公式模型。
pub const DEFAULT_MODEL: &str = "pp-formulanet_plus-m";
/// 识别结果：(LaTeX，置信度)；识别失败为 `None`。
type Recognized = (Option<String>, Option<f32>);

/// 设置里表示“用视觉大模型识别公式”的模型名。
pub const LLM_MODEL: &str = "llm";
/// 每页同时发给大模型的公式请求数。
pub const LLM_CONCURRENCY: usize = 6;

/// 发给视觉大模型的系统提示。
const LLM_SYSTEM: &str = "你是数学公式 OCR。只输出图中公式的 LaTeX：不加 $ 等定界符，不用代码块，不解释，\
不要改正原文；多行公式用 aligned 环境和 \\\\ 换行；汉字照原样放进 \\text{}。";
/// 公式截图高度小于此值时先放大再发给大模型（小号上下标容易认错）。
const LLM_MIN_HEIGHT: u32 = 96;

const TOKENIZER: &str = "pp-formulanet-tokenizer.json";
/// 公式识别使用的版面模型（只有 V3 区分行内与独立公式）。
const LAYOUT: &str = "pp-doclayoutv3";
/// 裁剪公式时四周多留的像素。
const CROP_PAD: f32 = 4.0;
/// 涂抹公式区域时四周多涂的像素，盖住紧贴边框的笔画。
const MASK_PAD: f32 = 2.0;
/// 文字块与公式区域的重叠面积超过自身面积的这个比例时，视为公式残片丢弃。
const OVERLAP_DROP: f32 = 0.6;

/// 页面上识别出的一个公式（图像像素坐标）。
#[derive(Debug, Clone, PartialEq)]
pub struct Formula {
    /// `[x0, y0, x1, y1]`
    pub rect: [f32; 4],
    /// 不带定界符的 LaTeX。
    pub latex: String,
    pub kind: FormulaKind,
    pub score: f32,
}

/// 版面模型 + 公式识别（本地模型或视觉大模型；线程安全，本地模型内部串行推理）。
pub struct FormulaModel {
    layout: LayoutModel,
    /// 本地公式模型。用大模型时只在本地已下载过模型的情况下懒加载，作为请求失败时的后备。
    local: OnceLock<Option<Mutex<FormulaRecognitionPredictor>>>,
    local_model: String,
    local_config: LocalConfig,
    llm: Option<LlmClient>,
    name: String,
}

impl FormulaModel {
    /// 加载模型（首次使用时下载，公式模型约 230~730 MB）。`model` 见 [`MODELS`]。
    ///
    /// 设备为 DirectML 或自动时，版面与公式模型改用 CPU：与 OCR 共用一块显卡时，
    /// 公式解码占用大量显存，实测会让 DirectML 设备被移除（887A0005），之后整个进程的 GPU 推理都失败。
    pub fn new(model: &str, local: &LocalConfig) -> Result<Self, EngineError> {
        if !MODELS.iter().any(|(k, _, _)| *k == model) {
            return Err(EngineError::Model(format!("未知的公式模型：{model}")));
        }
        let this = Self::base(model, model.to_owned(), local, None)?;
        let rec = load_local(model, &this.local_config)?;
        let _ = this.local.set(Some(Mutex::new(rec)));
        Ok(this)
    }

    /// 用视觉大模型识别公式：本地只跑版面分析（约 1 s/页），各公式截图并发发给 `client`。
    /// 请求失败的公式退回本地模型 [`DEFAULT_MODEL`]，但只在它已经下载过时才用，不会为此下载；
    /// 都不可用时这个公式交给文字引擎按普通文字识别。
    pub fn with_llm(client: LlmClient, local: &LocalConfig) -> Result<Self, EngineError> {
        let name = format!("{LLM_MODEL}:{}", client.model());
        Self::base(DEFAULT_MODEL, name, local, Some(client))
    }

    fn base(
        local_model: &str,
        name: String,
        local: &LocalConfig,
        llm: Option<LlmClient>,
    ) -> Result<Self, EngineError> {
        let local = LocalConfig {
            device: formula_device(local.device),
            ..local.clone()
        };
        if let Some(dir) = &local.models_dir {
            std::fs::create_dir_all(dir)
                .map_err(|e| EngineError::Model(format!("无法创建模型目录：{e}")))?;
            set_models_dir(dir);
        }
        Ok(Self {
            layout: LayoutModel::new(LAYOUT, &local)?,
            local: OnceLock::new(),
            local_model: local_model.to_owned(),
            local_config: local,
            llm,
            name,
        })
    }

    /// 模型名：本地模型键名，或 `llm:<模型>`。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 本地公式模型；用大模型时只加载已下载的模型。
    fn local_rec(&self) -> Option<&Mutex<FormulaRecognitionPredictor>> {
        self.local
            .get_or_init(|| {
                let dir = self.local_config.models_dir.as_ref()?;
                let ready = dir.join(format!("{}.onnx", self.local_model)).exists()
                    && dir.join(TOKENIZER).exists();
                if !ready {
                    return None;
                }
                match load_local(&self.local_model, &self.local_config) {
                    Ok(r) => Some(Mutex::new(r)),
                    Err(e) => {
                        tracing::warn!(error = %e, "本地公式模型加载失败，不作后备");
                        None
                    }
                }
            })
            .as_ref()
    }

    /// 用本地模型识别一批公式截图。
    fn recognize_local(
        &self,
        rec: &Mutex<FormulaRecognitionPredictor>,
        crops: Vec<RgbImage>,
    ) -> Result<Vec<Recognized>, EngineError> {
        let out = {
            let rec = rec
                .lock()
                .map_err(|_| EngineError::Inference("公式模型锁已损坏".into()))?;
            rec.predict(crops)
                .map_err(|e| EngineError::Inference(format!("公式识别失败：{e}")))?
        };
        Ok(out
            .formulas
            .into_iter()
            .zip(out.scores)
            .map(|(l, s)| (Some(l), s))
            .collect())
    }

    /// 用视觉大模型并发识别公式截图；单个失败时对应位置为 `None`。
    fn recognize_llm(&self, client: &LlmClient, crops: &[RgbImage]) -> Vec<Option<String>> {
        let n = crops.len();
        let out: Vec<Mutex<Option<String>>> = (0..n).map(|_| Mutex::new(None)).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..LLM_CONCURRENCY.min(n) {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= n {
                            break;
                        }
                        let img = upscale_small(&crops[i]);
                        let r = client.chat(
                            Some(LLM_SYSTEM),
                            Content::Image(&img, "识别这个公式。"),
                            false,
                            Some(0.0),
                        );
                        let latex = match r {
                            Ok(r) => llm_latex(&r.text),
                            Err(e) => {
                                tracing::warn!(error = %e, "大模型识别公式失败");
                                None
                            }
                        };
                        if let Ok(mut slot) = out[i].lock() {
                            *slot = latex;
                        }
                    }
                });
            }
        });
        out.into_iter()
            .map(|m| m.into_inner().ok().flatten())
            .collect()
    }

    /// 检测并识别图片中的全部公式，按版面阅读顺序返回。
    pub fn recognize(&self, image: &RgbImage) -> Result<Vec<Formula>, EngineError> {
        let regions = formula_regions(&self.layout.detect(image)?);
        if regions.is_empty() {
            return Ok(Vec::new());
        }
        let crops: Vec<RgbImage> = regions
            .iter()
            .map(|(r, _, _)| crop(image, *r, CROP_PAD))
            .collect();
        let results: Vec<Recognized> = match &self.llm {
            None => {
                let rec = self
                    .local_rec()
                    .ok_or_else(|| EngineError::Model("本地公式模型未加载".into()))?;
                self.recognize_local(rec, crops)?
            }
            Some(client) => {
                let mut res: Vec<Recognized> = self
                    .recognize_llm(client, &crops)
                    .into_iter()
                    .map(|l| (l, None))
                    .collect();
                let failed: Vec<usize> = (0..res.len()).filter(|&i| res[i].0.is_none()).collect();
                if !failed.is_empty() {
                    match self.local_rec() {
                        Some(rec) => {
                            tracing::info!(n = failed.len(), "大模型未识别的公式改用本地模型");
                            let batch = failed.iter().map(|&i| crops[i].clone()).collect();
                            match self.recognize_local(rec, batch) {
                                Ok(out) => {
                                    for (&i, r) in failed.iter().zip(out) {
                                        res[i] = r;
                                    }
                                }
                                Err(e) => tracing::warn!(error = %e, "本地公式模型后备失败"),
                            }
                        }
                        None => tracing::warn!(
                            n = failed.len(),
                            "大模型未识别的公式按普通文字处理（本地公式模型未下载）"
                        ),
                    }
                }
                res
            }
        };
        Ok(regions
            .into_iter()
            .zip(results)
            .filter_map(|((rect, kind, layout_score), (latex, score))| {
                let latex = clean_latex(&latex?)?;
                Some(Formula {
                    kind: effective_kind(kind, &latex),
                    rect,
                    latex,
                    score: score.unwrap_or(layout_score),
                })
            })
            .collect())
    }
}

fn load_local(
    model: &str,
    local: &LocalConfig,
) -> Result<FormulaRecognitionPredictor, EngineError> {
    let onnx = oar_ocr::download::resolve_path(format!("{model}.onnx"))
        .map_err(|e| EngineError::Model(format!("公式模型下载失败：{e}")))?;
    let tokenizer = oar_ocr::download::resolve_path(TOKENIZER)
        .map_err(|e| EngineError::Model(format!("公式模型词表下载失败：{e}")))?;
    let mut b = FormulaRecognitionPredictor::builder()
        .model_name(model)
        .model_kind(FormulaModelKind::PPFormulaNet)
        .tokenizer_path(&tokenizer);
    if let Some(ort) = session_config(local) {
        b = b.with_ort_config(ort);
    }
    b.build(onnx.as_path())
        .map_err(|e| EngineError::Model(format!("公式模型加载失败：{e}")))
}

/// 小截图按比例放大到 [`LLM_MIN_HEIGHT`]（最多 3 倍）。
fn upscale_small(img: &RgbImage) -> std::borrow::Cow<'_, RgbImage> {
    let (w, h) = img.dimensions();
    if h == 0 || h >= LLM_MIN_HEIGHT {
        return std::borrow::Cow::Borrowed(img);
    }
    let f = (LLM_MIN_HEIGHT as f32 / h as f32).min(3.0);
    let (nw, nh) = ((w as f32 * f).round() as u32, (h as f32 * f).round() as u32);
    std::borrow::Cow::Owned(image::imageops::resize(
        img,
        nw.max(1),
        nh.max(1),
        image::imageops::FilterType::CatmullRom,
    ))
}

/// 整理大模型回复：去掉代码块与定界符；花括号不配对、像是在解释或拒绝时返回 `None`。
pub fn llm_latex(reply: &str) -> Option<String> {
    let mut t = reply.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        t = rest.trim_end().strip_suffix("```").unwrap_or(rest).trim();
    }
    // 多行公式合并成一行（`\\` 已表示换行），与本地模型的输出一致，也便于写入文字层
    let t = clean_latex(&t.lines().map(str::trim).collect::<Vec<_>>().join(" "))?;
    if t.contains("抱歉") || t.contains("无法识别") || t.contains("Sorry") {
        return None;
    }
    let mut depth = 0i32;
    let mut esc = false;
    for c in t.chars() {
        match c {
            _ if esc => esc = false,
            '\\' => esc = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    (depth == 0).then_some(t)
}

/// 公式模型实际使用的设备：只有 CUDA 留在显卡上，其余用 CPU。
pub fn formula_device(device: crate::Device) -> crate::Device {
    match device {
        crate::Device::Cuda(id) => crate::Device::Cuda(id),
        _ => crate::Device::Cpu,
    }
}

/// 从版面结果中挑出公式区域：(矩形, 类别, 版面置信度)。公式编号仍按文字识别。
pub fn formula_regions(layout: &[(String, [f32; 4], f32)]) -> Vec<([f32; 4], FormulaKind, f32)> {
    layout
        .iter()
        .filter_map(|(label, r, score)| {
            let kind = match label.as_str() {
                "inline_formula" => FormulaKind::Inline,
                "display_formula" | "formula" | "equation" => FormulaKind::Display,
                _ => return None,
            };
            (r[2] - r[0] >= 4.0 && r[3] - r[1] >= 4.0).then_some((*r, kind, *score))
        })
        .collect()
}

/// 版面模型有时把多行推导标成行内公式；LaTeX 里有换行或环境时按独立公式处理。
pub fn effective_kind(kind: FormulaKind, latex: &str) -> FormulaKind {
    if latex.contains(r"\\") || latex.contains(r"\begin{") {
        FormulaKind::Display
    } else {
        kind
    }
}

/// 整理模型输出的 LaTeX：去掉首尾空白和多余的定界符；空结果返回 `None`。
pub fn clean_latex(s: &str) -> Option<String> {
    let mut t = s.trim();
    for (open, close) in [("$$", "$$"), ("$", "$"), (r"\[", r"\]"), (r"\(", r"\)")] {
        if t.len() > open.len() + close.len() && t.starts_with(open) && t.ends_with(close) {
            t = t[open.len()..t.len() - close.len()].trim();
            break;
        }
    }
    let t = t.trim_end_matches(r"\\").trim();
    (!t.is_empty()).then(|| t.to_owned())
}

fn crop(image: &RgbImage, r: [f32; 4], pad: f32) -> RgbImage {
    let (w, h) = image.dimensions();
    let x0 = (r[0] - pad).max(0.0) as u32;
    let y0 = (r[1] - pad).max(0.0) as u32;
    let x1 = ((r[2] + pad).ceil() as u32).min(w).max(x0 + 1);
    let y1 = ((r[3] + pad).ceil() as u32).min(h).max(y0 + 1);
    image::imageops::crop_imm(image, x0, y0, x1 - x0, y1 - y0).to_image()
}

/// 用矩形外围一圈像素的中位色涂掉各矩形，返回新图。
pub fn mask_rects(image: &RgbImage, rects: &[[f32; 4]], pad: f32) -> RgbImage {
    let mut out = image.clone();
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 {
        return out;
    }
    for r in rects {
        let x0 = (r[0] - pad).max(0.0) as u32;
        let y0 = (r[1] - pad).max(0.0) as u32;
        let x1 = ((r[2] + pad).ceil() as u32).min(w);
        let y1 = ((r[3] + pad).ceil() as u32).min(h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let color = ring_median(image, x0, y0, x1, y1);
        for y in y0..y1 {
            for x in x0..x1 {
                out.put_pixel(x, y, color);
            }
        }
    }
    out
}

/// 矩形 `[x0,x1)×[y0,y1)` 外侧 3 像素宽一圈的逐通道中位数；取不到时为白色。
fn ring_median(image: &RgbImage, x0: u32, y0: u32, x1: u32, y1: u32) -> Rgb<u8> {
    const RING: u32 = 3;
    let (w, h) = image.dimensions();
    let (ox0, oy0) = (x0.saturating_sub(RING), y0.saturating_sub(RING));
    let (ox1, oy1) = ((x1 + RING).min(w), (y1 + RING).min(h));
    let mut ch: [Vec<u8>; 3] = Default::default();
    for y in oy0..oy1 {
        for x in ox0..ox1 {
            if x >= x0 && x < x1 && y >= y0 && y < y1 {
                continue;
            }
            let p = image.get_pixel(x, y);
            for c in 0..3 {
                ch[c].push(p[c]);
            }
        }
    }
    if ch[0].is_empty() {
        return Rgb([255, 255, 255]);
    }
    let mut px = [0u8; 3];
    for c in 0..3 {
        let v = &mut ch[c];
        let mid = v.len() / 2;
        px[c] = *v.select_nth_unstable(mid).1;
    }
    Rgb(px)
}

/// 合并文字识别结果与公式：丢弃大部分落在公式区域里的文字残片，追加公式块。
pub fn merge(mut blocks: Vec<TextBlock>, formulas: &[Formula]) -> Vec<TextBlock> {
    blocks.retain(|b| {
        let r = b.bounds();
        let area = (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
        if area <= 0.0 {
            return true;
        }
        let covered: f32 = formulas.iter().map(|f| intersect(r, f.rect)).sum();
        covered / area <= OVERLAP_DROP
    });
    blocks.extend(
        formulas
            .iter()
            .map(|f| TextBlock::formula(&f.latex, f.rect, f.score, f.kind)),
    );
    stitch_inline(blocks)
}

/// 两块是否处在同一行且左右相邻：竖直方向重叠超过较矮者的一半，水平间隙不超过较矮者高度的 1.5 倍。
fn same_line(a: [f32; 4], b: [f32; 4]) -> bool {
    let (ha, hb) = (a[3] - a[1], b[3] - b[1]);
    let h = ha.min(hb);
    if h <= 0.0 {
        return false;
    }
    let overlap = a[3].min(b[3]) - a[1].max(b[1]);
    let gap = (b[0] - a[2]).max(a[0] - b[2]);
    overlap >= 0.5 * h && gap <= 1.5 * h
}

/// 行内公式会把一行文字切成几段。把含行内公式的同行相邻块按从左到右拼成一个块，
/// 否则排版解析会把这些段当成不同的栏。合并后的块标记为 [`FormulaKind::Inline`]（含公式）。
fn stitch_inline(blocks: Vec<TextBlock>) -> Vec<TextBlock> {
    let n = blocks.len();
    let rects: Vec<[f32; 4]> = blocks.iter().map(TextBlock::bounds).collect();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    // 只从行内公式出发连边：普通文字之间的关系保持原样，交给排版解析
    for i in 0..n {
        if blocks[i].formula != Some(FormulaKind::Inline) {
            continue;
        }
        for j in 0..n {
            if i != j
                && blocks[j].formula != Some(FormulaKind::Display)
                && same_line(rects[i], rects[j])
            {
                let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                parent[a] = b;
            }
        }
    }
    let mut groups: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        let r = find(&mut parent, i);
        groups[r].push(i);
    }
    let mut slots: Vec<Option<TextBlock>> = blocks.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(n);
    for mut g in groups.into_iter().filter(|g| !g.is_empty()) {
        if g.len() == 1 {
            if let Some(b) = slots[g[0]].take() {
                out.push(b);
            }
            continue;
        }
        g.sort_by(|&a, &b| rects[a][0].total_cmp(&rects[b][0]));
        let parts: Vec<TextBlock> = g.iter().filter_map(|&i| slots[i].take()).collect();
        let mut text = String::new();
        let mut rect = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for p in &parts {
            if let (Some(prev), Some(next)) = (text.chars().last(), p.text.chars().next()) {
                text.push_str(join_sep(prev, next));
            }
            text.push_str(&p.text);
            let r = p.bounds();
            rect = [
                rect[0].min(r[0]),
                rect[1].min(r[1]),
                rect[2].max(r[2]),
                rect[3].max(r[3]),
            ];
        }
        let score = parts.iter().map(|p| p.score).sum::<f32>() / parts.len() as f32;
        let mut b = TextBlock::from_rect(text, rect, score);
        b.formula = Some(FormulaKind::Inline);
        out.push(b);
    }
    out
}

/// 拼接同一行的两段时中间的分隔：标点前后、括号内侧不加空格，其余加一个空格。
fn join_sep(prev: char, next: char) -> &'static str {
    const NO_SPACE_AFTER: &str = "([{（【《“‘—-/";
    const NO_SPACE_BEFORE: &str = ")]}）】》”’，。、；：！？,.;:!?%—";
    if prev.is_whitespace() || NO_SPACE_AFTER.contains(prev) || NO_SPACE_BEFORE.contains(next) {
        ""
    } else {
        " "
    }
}

fn intersect(a: [f32; 4], b: [f32; 4]) -> f32 {
    let w = a[2].min(b[2]) - a[0].max(b[0]);
    let h = a[3].min(b[3]) - a[1].max(b[1]);
    if w <= 0.0 || h <= 0.0 { 0.0 } else { w * h }
}

/// 给任意引擎加上公式识别（见模块文档）。
pub struct FormulaEngine {
    inner: Arc<dyn OcrEngine>,
    model: Arc<FormulaModel>,
    info: EngineInfo,
}

impl FormulaEngine {
    pub fn new(inner: Arc<dyn OcrEngine>, model: Arc<FormulaModel>) -> Self {
        let mut info = inner.info().clone();
        info.name = format!("{} + 公式", info.name);
        Self { inner, model, info }
    }
}

impl OcrEngine for FormulaEngine {
    fn info(&self) -> &EngineInfo {
        &self.info
    }

    fn recognize(&self, image: &RgbImage) -> Result<PageResult, EngineError> {
        let start = Instant::now();
        let formulas = match self.model.recognize(image) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, "公式识别失败，按普通文字识别");
                Vec::new()
            }
        };
        if formulas.is_empty() {
            return self.inner.recognize(image);
        }
        let rects: Vec<[f32; 4]> = formulas.iter().map(|f| f.rect).collect();
        let masked = mask_rects(image, &rects, MASK_PAD);
        let mut page = self.inner.recognize(&masked)?;
        page.blocks = merge(std::mem::take(&mut page.blocks), &formulas);
        page.elapsed_ms = start.elapsed().as_millis() as u64;
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_formula_regions_only() {
        let layout = vec![
            ("text".to_owned(), [0., 0., 100., 20.], 0.9),
            ("inline_formula".to_owned(), [10., 2., 40., 18.], 0.8),
            ("display_formula".to_owned(), [0., 30., 100., 60.], 0.95),
            ("formula_number".to_owned(), [90., 30., 100., 60.], 0.9),
            ("inline_formula".to_owned(), [0., 0., 2., 2.], 0.9),
        ];
        let r = formula_regions(&layout);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].1, FormulaKind::Inline);
        assert_eq!(r[1].1, FormulaKind::Display);
    }

    #[test]
    fn tidies_llm_replies() {
        assert_eq!(llm_latex("```latex\nx^{2}\n```").as_deref(), Some("x^{2}"));
        assert_eq!(llm_latex("$\\frac{1}{2}$").as_deref(), Some(r"\frac{1}{2}"));
        assert_eq!(llm_latex(r"\{a\}").as_deref(), Some(r"\{a\}"));
        assert_eq!(llm_latex("x^{2"), None);
        assert_eq!(llm_latex("抱歉，图片中没有公式"), None);
        assert_eq!(llm_latex("  "), None);
        assert_eq!(
            llm_latex("\\begin{aligned}\n  a &= b \\\\\n  &= c\n\\end{aligned}").as_deref(),
            Some(r"\begin{aligned} a &= b \\ &= c \end{aligned}")
        );
    }

    #[test]
    fn upscales_only_small_crops() {
        let small = RgbImage::new(100, 20);
        assert_eq!(upscale_small(&small).dimensions(), (300, 60));
        let mid = RgbImage::new(100, 48);
        assert_eq!(upscale_small(&mid).dimensions(), (200, 96));
        let big = RgbImage::new(100, 200);
        assert_eq!(upscale_small(&big).dimensions(), (100, 200));
    }

    #[test]
    fn formula_models_avoid_directml() {
        use crate::Device;
        assert_eq!(formula_device(Device::DirectMl(1)), Device::Cpu);
        assert_eq!(formula_device(Device::Auto), Device::Cpu);
        assert_eq!(formula_device(Device::Cuda(0)), Device::Cuda(0));
    }

    #[test]
    fn multiline_inline_becomes_display() {
        let k = effective_kind(
            FormulaKind::Inline,
            r"\begin{aligned}a&=b\\&=c\end{aligned}",
        );
        assert_eq!(k, FormulaKind::Display);
        assert_eq!(
            effective_kind(FormulaKind::Inline, "x^2"),
            FormulaKind::Inline
        );
    }

    #[test]
    fn cleans_latex() {
        assert_eq!(clean_latex("  x^2 "), Some("x^2".into()));
        assert_eq!(clean_latex("$x$"), Some("x".into()));
        assert_eq!(clean_latex("$$ a+b $$"), Some("a+b".into()));
        assert_eq!(clean_latex(r"\[ \int f \]"), Some(r"\int f".into()));
        assert_eq!(clean_latex(r"a=b \\"), Some("a=b".into()));
        assert_eq!(clean_latex("  "), None);
    }

    #[test]
    fn masks_with_surrounding_color() {
        let mut img = RgbImage::from_pixel(40, 20, Rgb([250, 248, 240]));
        for x in 10..20 {
            for y in 5..15 {
                img.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
        let out = mask_rects(&img, &[[10., 5., 20., 15.]], 1.0);
        assert_eq!(*out.get_pixel(15, 10), Rgb([250, 248, 240]));
        assert_eq!(*out.get_pixel(0, 0), Rgb([250, 248, 240]));
        // 越界的矩形不出错
        let _ = mask_rects(&img, &[[35., 15., 80., 90.]], 2.0);
    }

    #[test]
    fn merge_drops_fragments_inside_formulas() {
        let text = vec![
            TextBlock::from_rect("设", [0., 0., 10., 20.], 0.9),
            TextBlock::from_rect("ⁿ", [22., 2., 28., 18.], 0.4),
            TextBlock::from_rect("，证明：", [45., 0., 80., 20.], 0.9),
        ];
        let f = [Formula {
            rect: [12., 0., 42., 20.],
            latex: "|x|<1".into(),
            kind: FormulaKind::Inline,
            score: 0.9,
        }];
        let out = merge(text, &f);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "设 $|x|<1$，证明：");
        assert_eq!(out[0].formula, Some(FormulaKind::Inline));
        assert_eq!(out[0].bounds(), [0., 0., 80., 20.]);
    }

    #[test]
    fn stitch_keeps_other_lines_apart() {
        let blocks = vec![
            TextBlock::from_rect("左栏", [0., 0., 40., 20.], 0.9),
            TextBlock::from_rect("右栏", [300., 0., 340., 20.], 0.9),
            TextBlock::formula("a", [45., 2., 55., 18.], 0.9, FormulaKind::Inline),
            TextBlock::formula(r"\sum x", [0., 40., 100., 80.], 0.9, FormulaKind::Display),
            TextBlock::from_rect("下一行", [0., 85., 60., 105.], 0.9),
        ];
        let out = stitch_inline(blocks);
        let texts: Vec<&str> = out.iter().map(|b| b.text.as_str()).collect();
        assert!(texts.contains(&"左栏 $a$"));
        assert!(texts.contains(&"右栏"));
        assert!(texts.contains(&r"$$\sum x$$"));
        assert!(texts.contains(&"下一行"));
        assert_eq!(out.len(), 4);
    }

    #[test]
    fn join_separators() {
        assert_eq!(join_sep('设', '$'), " ");
        assert_eq!(join_sep('$', '，'), "");
        assert_eq!(join_sep('（', '$'), "");
        assert_eq!(join_sep('$', ')'), "");
    }

    struct Echo(EngineInfo);
    impl OcrEngine for Echo {
        fn info(&self) -> &EngineInfo {
            &self.0
        }
        fn recognize(&self, image: &RgbImage) -> Result<PageResult, EngineError> {
            Ok(PageResult {
                width: image.width(),
                height: image.height(),
                blocks: vec![TextBlock::from_rect("文字", [0., 0., 10., 10.], 1.0)],
                ..Default::default()
            })
        }
    }

    /// 需要下载约 700 MB 模型：`cargo test -p anytools-engines formula -- --ignored`
    #[test]
    #[ignore]
    fn loads_models_and_passes_blank_page_through() {
        // 与命令行共用模型目录，避免重复下载
        let models_dir = std::env::var_os("APPDATA")
            .map(|d| std::path::PathBuf::from(d).join("anytools").join("models"));
        let config = LocalConfig {
            models_dir,
            ..Default::default()
        };
        let model = Arc::new(FormulaModel::new(DEFAULT_MODEL, &config).unwrap());
        let engine = FormulaEngine::new(
            Arc::new(Echo(EngineInfo {
                id: "echo".into(),
                name: "echo".into(),
                kind: anytools_core::EngineKind::Local,
                key_url: None,
                homepage: None,
                has_boxes: true,
            })),
            model,
        );
        let page = engine
            .recognize(&RgbImage::from_pixel(200, 100, Rgb([255, 255, 255])))
            .unwrap();
        assert_eq!(page.blocks[0].text, "文字");
    }
}
