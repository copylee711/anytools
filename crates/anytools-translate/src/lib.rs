//! PDF 翻译：保留版面与公式，输出单语与双语对照 PDF。
//!
//! 流程：
//! 1. 渲染页面 → PP-DocLayout 版面分析（正文、标题、图表、公式、参考文献……）；
//! 2. 解释内容流得到每个字形的位置与字体 → 按版面区域聚成段落，行内公式用 `{vN}` 保护；
//! 3. （可选）自动提取术语 → 大模型分批并发翻译（缓存、占位符校验）；
//! 4. 排版译文（断行、禁则、字号自适应），删除原文字形（TJ 位移保持其余字形不动），
//!    公式字形以原字体搬到新位置，译文用子集化的 CID 字体写入；
//! 5. 输出单语 PDF 与双语对照 PDF（左右并排或交替页）。
//!
//! 扫描页（没有文字层）可选先 OCR：译文画在白底上覆盖原图文字。

pub mod content;
pub mod font;
pub mod fonts;
pub mod layout;
pub mod paragraph;
pub mod render;
pub mod translator;
pub mod typeset;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anytools_core::OcrEngine;
use anytools_pdf::PdfTool;
use anytools_pdf::textlayer::PageGeometry;
use lopdf::{Document, ObjectId};
use serde::{Deserialize, Serialize};

pub use layout::{Kind, LayoutModel};
pub use translator::Translator;

#[derive(Debug, thiserror::Error)]
pub enum TranslateError {
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Model(String),
    #[error("{0}")]
    Font(String),
    #[error("大模型请求失败：{0}")]
    Llm(String),
    #[error("PDF 处理失败：{0}")]
    Pdf(String),
    #[error("已取消")]
    Cancelled,
}

impl From<anytools_core::EngineError> for TranslateError {
    fn from(e: anytools_core::EngineError) -> Self {
        TranslateError::Model(e.to_string())
    }
}

/// 翻译选项（设置文件 `translate` 字段与前端共用，camelCase）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TranslateOptions {
    pub source_lang: String,
    pub target_lang: String,
    /// 页范围，如 `1-3,5`；空为全部。
    pub pages: String,
    pub mono: bool,
    pub dual: bool,
    /// `side`：左右并排；`alternate`：原文页与译文页交替。
    pub dual_mode: String,
    pub translation_first: bool,
    pub skip_references: bool,
    pub translate_tables: bool,
    pub only_translated_pages: bool,
    /// 术语表 CSV。
    pub glossary: String,
    pub auto_terms: bool,
    pub prompt: String,
    /// `auto` / `serif` / `sans` / 字体文件路径。
    pub font: String,
    pub ocr_scanned: bool,
    pub layout_model: String,
    /// 输出目录；空为原文件所在目录。
    pub output_dir: String,
    /// 跳过文档末尾的页数（附录、参考文献等）。
    pub skip_last_pages: usize,
    /// 不使用已缓存的译文（仍会写入新结果）。
    pub ignore_cache: bool,
    /// 把（含自动提取的）术语表另存为 `<名>.<语言>.glossary.csv`。
    pub save_glossary: bool,
}

impl Default for TranslateOptions {
    fn default() -> Self {
        Self {
            source_lang: "auto".into(),
            target_lang: "zh-CN".into(),
            pages: String::new(),
            mono: true,
            dual: true,
            dual_mode: "side".into(),
            translation_first: false,
            skip_references: true,
            translate_tables: false,
            only_translated_pages: false,
            glossary: String::new(),
            auto_terms: true,
            prompt: String::new(),
            font: "auto".into(),
            ocr_scanned: false,
            layout_model: "pp-doclayoutv3".into(),
            output_dir: String::new(),
            skip_last_pages: 0,
            ignore_cache: false,
            save_glossary: false,
        }
    }
}

/// 进度阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Layout,
    Terms,
    Translate,
    Render,
}

/// 结果统计。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub pages: usize,
    pub paragraphs: usize,
    pub cached: usize,
    pub failed: usize,
    pub requests: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub terms: usize,
    pub overflow: usize,
    pub layout_ms: u64,
    pub translate_ms: u64,
    pub elapsed_ms: u64,
}

/// 输出文件。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outputs {
    pub mono: Option<PathBuf>,
    pub dual: Option<PathBuf>,
    pub stats: Stats,
}

/// 运行所需的共享资源。
pub struct Resources<'a> {
    pub pdf: &'a PdfTool,
    pub layout: &'a LayoutModel,
    /// 扫描页 OCR 用的引擎（`ocr_scanned` 开启时）。
    pub ocr: Option<Arc<dyn OcrEngine>>,
}

/// 输出文件名：`<名>.<语言>.mono.pdf` / `.dual.pdf`。
pub fn output_paths(input: &Path, opts: &TranslateOptions) -> (PathBuf, PathBuf) {
    let dir = if opts.output_dir.trim().is_empty() {
        input.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        PathBuf::from(opts.output_dir.trim())
    };
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".into());
    let lang = opts.target_lang.trim();
    (
        dir.join(format!("{stem}.{lang}.mono.pdf")),
        dir.join(format!("{stem}.{lang}.dual.pdf")),
    )
}

fn geometry(o: &render::Original) -> PageGeometry {
    PageGeometry {
        crop: o.crop,
        rotate: o.rotate as i32,
    }
}

/// 把继承来的页面属性写到页面自身，重排页面树后仍然有效。
fn flatten(doc: &mut Document, o: &render::Original) {
    if let Ok(d) = doc.get_dictionary_mut(o.page_id) {
        let r = |v: [f32; 4]| {
            v.iter()
                .map(|x| lopdf::Object::Real(*x))
                .collect::<Vec<_>>()
        };
        d.set("MediaBox", r(o.media));
        if o.crop != o.media {
            d.set("CropBox", r(o.crop));
        }
        if o.rotate != 0 {
            d.set("Rotate", o.rotate);
        }
        if d.get(b"Resources").is_err() {
            d.set("Resources", o.resources.clone());
        }
    }
}

fn luminance(c: [f32; 3]) -> f32 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

/// 区域背景色：取外扩一圈边框上的像素，按亮度排序取中位数（文字像素是少数，被排除）。
fn background(img: &image::RgbImage, geo: &PageGeometry, b: [f32; 4]) -> [f32; 3] {
    let (iw, ih) = (img.width() as f32, img.height() as f32);
    // 用户空间 → 像素：反向用两点线性插值求出缩放
    let (ux0, uy0) = geo.image_to_user(0.0, 0.0, iw, ih);
    let (ux1, uy1) = geo.image_to_user(iw, ih, iw, ih);
    let to_px = |x: f32, y: f32| {
        let px = (x - ux0) / (ux1 - ux0) * iw;
        let py = (y - uy0) / (uy1 - uy0) * ih;
        (
            px.clamp(0.0, iw - 1.0) as u32,
            py.clamp(0.0, ih - 1.0) as u32,
        )
    };
    let pad = 2.0;
    let (x0, y0) = to_px(b[0] - pad, b[3] + pad);
    let (x1, y1) = to_px(b[2] + pad, b[1] - pad);
    let (x0, x1) = (x0.min(x1), x0.max(x1));
    let (y0, y1) = (y0.min(y1), y0.max(y1));
    let mut px: Vec<[u8; 3]> = vec![];
    let step = ((x1 - x0 + y1 - y0) / 200).max(1) as usize;
    for x in (x0..=x1).step_by(step) {
        px.push(img.get_pixel(x, y0).0);
        px.push(img.get_pixel(x, y1).0);
    }
    for y in (y0..=y1).step_by(step) {
        px.push(img.get_pixel(x0, y).0);
        px.push(img.get_pixel(x1, y).0);
    }
    if px.is_empty() {
        return [1.0, 1.0, 1.0];
    }
    px.sort_by_key(|p| p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114);
    let m = px[px.len() / 2];
    [
        m[0] as f32 / 255.0,
        m[1] as f32 / 255.0,
        m[2] as f32 / 255.0,
    ]
}

/// 扫描页：OCR 文字行 → 段落（无字形，译文画在白底上）。
fn ocr_paragraphs(
    page: usize,
    engine: &dyn OcrEngine,
    img: &image::RgbImage,
    geo: &PageGeometry,
    regions: &[layout::Region],
    opts: &TranslateOptions,
) -> Vec<paragraph::Paragraph> {
    let Ok(result) = engine.recognize(img) else {
        return vec![];
    };
    let (iw, ih) = (img.width() as f32, img.height() as f32);
    // 每行：用户空间框、文字
    let lines: Vec<([f32; 4], String)> = result
        .blocks
        .iter()
        .map(|b| {
            let pts: Vec<(f32, f32)> = b
                .bbox
                .iter()
                .map(|p| geo.image_to_user(p[0], p[1], iw, ih))
                .collect();
            let xs = pts.iter().map(|p| p.0);
            let ys = pts.iter().map(|p| p.1);
            (
                [
                    xs.clone().fold(f32::MAX, f32::min),
                    ys.clone().fold(f32::MAX, f32::min),
                    xs.fold(f32::MIN, f32::max),
                    ys.fold(f32::MIN, f32::max),
                ],
                b.text.clone(),
            )
        })
        .collect();
    let mut out = vec![];
    for r in regions.iter().filter(|r| r.kind.translatable(opts)) {
        let mut mine: Vec<&([f32; 4], String)> = lines
            .iter()
            .filter(|(b, _)| r.contains((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0, 2.0))
            .collect();
        if mine.is_empty() {
            continue;
        }
        mine.sort_by(|a, b| b.0[3].total_cmp(&a.0[3]));
        let mut text = String::new();
        for (_, t) in &mine {
            if text.ends_with('-') {
                text.pop();
            } else if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(t.trim());
        }
        let heights: Vec<f32> = mine.iter().map(|(b, _)| b[3] - b[1]).collect();
        let mut hs = heights.clone();
        hs.sort_by(f32::total_cmp);
        let size = (hs[hs.len() / 2] * 0.8).max(4.0);
        let bbox = mine
            .iter()
            .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |a, (b, _)| {
                [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ]
            });
        let bg = background(img, geo, bbox);
        out.push(paragraph::Paragraph {
            page,
            kind: r.kind,
            text: paragraph::normalize(&text),
            formulas: vec![],
            links: vec![],
            inline_colors: vec![],
            glyphs: vec![],
            lines: mine
                .iter()
                .map(|(b, _)| paragraph::Line {
                    baseline: b[1] + (b[3] - b[1]) * 0.2,
                    x0: b[0],
                    x1: b[2],
                    size,
                })
                .collect(),
            bbox,
            size,
            color: if luminance(bg) > 0.5 {
                content::Color::Gray(0.0)
            } else {
                content::Color::Gray(1.0)
            },
            bold: false,
            italic: false,
            sans: false,
            indent: 0.0,
            hanging_indent: 0.0,
            align: paragraph::Align::Left,
            center_x: (bbox[0] + bbox[2]) * 0.5,
            max_right: bbox[2],
            floor: bbox[1],
            cover: Some(bg),
        });
    }
    out
}

/// 过滤真正的页眉/页脚（跨页重复、页码、网址、小号灰字元数据），
/// 保留被版面模型误标为页眉/页脚的页顶/页底真实章节标题（仅单页出现、粗体或彩色、有实质标题文字）。
fn filter_running_headers_footers(page_paras: &mut [Vec<paragraph::Paragraph>]) {
    use std::collections::{HashMap, HashSet};

    let norm = |s: &str| -> String {
        paragraph::strip_placeholders(s)
            .chars()
            .map(|c| {
                if c.is_ascii_digit() {
                    '#'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };

    // 统计每种归一化文本出现在多少个不同页
    let mut pages_by_text: HashMap<String, HashSet<usize>> = HashMap::new();
    let mut body_sizes: Vec<f32> = vec![];
    for (pi, paras) in page_paras.iter().enumerate() {
        for p in paras {
            if matches!(p.kind, Kind::Header | Kind::Footer) {
                pages_by_text.entry(norm(&p.text)).or_default().insert(pi);
            } else {
                body_sizes.push(p.size);
            }
        }
    }
    body_sizes.sort_by(f32::total_cmp);
    let body_size = body_sizes
        .get(body_sizes.len() / 2)
        .copied()
        .unwrap_or(10.0);

    for paras in page_paras.iter_mut() {
        paras.retain(|p| {
            if !matches!(p.kind, Kind::Header | Kind::Footer) {
                return true;
            }
            let key = norm(&p.text);
            // 跨页重复：真正的运行页眉/页脚
            if pages_by_text.get(&key).is_some_and(|s| s.len() >= 2) {
                return false;
            }
            let lower = paragraph::strip_placeholders(&p.text)
                .trim()
                .to_ascii_lowercase();
            // 浏览器打印页眉/页脚或页码
            if lower.contains("http://")
                || lower.contains("https://")
                || lower.starts_with("page ")
                || lower.contains(" of ")
                    && lower.chars().filter(|c| c.is_ascii_digit()).count() >= 2
            {
                return false;
            }
            let letters = lower.chars().filter(|c| c.is_alphabetic()).count();
            if letters < 4 {
                return false;
            }
            let rgb = paragraph::color_rgb(&p.color);
            let is_colored = paragraph::color_dist(rgb, [0.0, 0.0, 0.0]) > 0.25
                && (rgb[0] - rgb[1]).abs().max((rgb[1] - rgb[2]).abs()) > 0.15;
            // 仅保留明显像章节标题的：粗体、有彩色或字号不小于正文
            p.bold || is_colored || p.size >= body_size * 1.05
        });
    }
}

/// 翻译一个 PDF。`on_progress(阶段, 完成, 总数)`。
pub fn translate_pdf(
    input: &Path,
    opts: &TranslateOptions,
    res: &Resources,
    translator: &mut Translator,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn(Stage, usize, usize) + Sync),
) -> Result<Outputs, TranslateError> {
    let start = Instant::now();
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err(TranslateError::Cancelled)
        } else {
            Ok(())
        }
    };
    let mut doc = Document::load(input)
        .map_err(|e| TranslateError::Pdf(format!("{}：{e}", input.display())))?;
    if doc.is_encrypted() {
        doc.decrypt("")
            .map_err(|_| TranslateError::Pdf("PDF 已加密，需要密码".into()))?;
    }
    let page_ids: BTreeMap<u32, ObjectId> = doc.get_pages();
    let n = page_ids.len();
    let mut selected =
        anytools_pdf::parse_page_ranges(&opts.pages, n).map_err(TranslateError::Config)?;
    if opts.skip_last_pages > 0 {
        let limit = n.saturating_sub(opts.skip_last_pages);
        selected.retain(|&i| i < limit);
    }
    translator.read_cache = !opts.ignore_cache;
    let dests = content::named_dests(&doc);
    let originals: BTreeMap<ObjectId, render::Original> = page_ids
        .values()
        .map(|&id| (id, render::original(&doc, id, &dests)))
        .collect();
    let fonts = fonts::choose(&opts.font, &opts.target_lang)?;
    let target_cjk = fonts::is_cjk_lang(&opts.target_lang);

    // ---- 1. 版面分析 + 段落 ----
    let t_layout = Instant::now();
    let mut works: Vec<render::PageWork> = vec![];
    let mut page_paras: Vec<Vec<paragraph::Paragraph>> = vec![];
    // 版面模型偶尔把落在页顶/页底的真实章节标题误标为 header/footer；
    // 先一并收集，待全部页面分析完后按“跨页重复页眉/页脚 vs 唯一章节标题”过滤。
    let translatable = |k: Kind| k.translatable(opts) || matches!(k, Kind::Header | Kind::Footer);
    let total_pages = selected.len();
    let mut err: Option<TranslateError> = None;
    res.pdf
        .render_pages(input, None, &selected, 110.0, 900, |rp| {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let pid = page_ids[&(rp.index as u32 + 1)];
            let o = &originals[&pid];
            let geo = geometry(o);
            let (iw, ih) = (rp.image.width() as f32, rp.image.height() as f32);
            let regions: Vec<layout::Region> = match res.layout.detect(&rp.image) {
                Ok(v) => v
                    .into_iter()
                    .enumerate()
                    .map(|(order, (label, b, score))| {
                        let (x0, y0) = geo.image_to_user(b[0], b[1], iw, ih);
                        let (x1, y1) = geo.image_to_user(b[2], b[3], iw, ih);
                        layout::Region {
                            kind: Kind::from_label(&label),
                            label,
                            bbox: [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)],
                            score,
                            order,
                        }
                    })
                    .collect(),
                Err(e) => {
                    err = Some(e.into());
                    return false;
                }
            };
            let glyphs = content::extract_with_dests(&doc, pid, &dests);
            let visible = glyphs
                .glyphs
                .iter()
                .filter(|g| !g.invisible && !g.is_space())
                .count();
            let build_opts = paragraph::BuildOptions {
                translatable: &translatable,
                target_cjk,
                page_box: o.crop,
            };
            let mut paras = paragraph::build(rp.index, &glyphs, &regions, &build_opts);
            if paras.is_empty()
                && visible < 20
                && opts.ocr_scanned
                && let Some(engine) = &res.ocr
            {
                paras = ocr_paragraphs(rp.index, engine.as_ref(), &rp.image, &geo, &regions, opts);
            }
            works.push(render::PageWork {
                index: rp.index,
                page_id: pid,
                glyphs,
                items: vec![],
            });
            page_paras.push(paras);
            on_progress(Stage::Layout, works.len(), total_pages);
            true
        })
        .map_err(|e| TranslateError::Pdf(e.to_string()))?;
    if let Some(e) = err {
        return Err(e);
    }
    check()?;
    filter_running_headers_footers(&mut page_paras);
    let mut paras_all: Vec<(usize, usize)> = vec![]; // (works 序号, 段落序号)
    for (wi, paras) in page_paras.iter().enumerate() {
        for k in 0..paras.len() {
            paras_all.push((wi, k));
        }
    }
    let layout_ms = t_layout.elapsed().as_millis() as u64;

    // ---- 2. 术语与翻译 ----
    let texts: Vec<String> = paras_all
        .iter()
        .map(|&(w, k)| page_paras[w][k].text.clone())
        .collect();
    if translator.context.is_empty() {
        // 文档标题作为上下文
        translator.context = paras_all
            .iter()
            .map(|&(w, k)| &page_paras[w][k])
            .find(|p| p.kind == Kind::DocTitle)
            .map(|p| paragraph::strip_placeholders(&p.text))
            .unwrap_or_default();
    }
    let mut terms = 0;
    if opts.auto_terms && !texts.is_empty() {
        on_progress(Stage::Terms, 0, 1);
        let sample: String = texts
            .iter()
            .map(|t| paragraph::strip_placeholders(t))
            .collect::<Vec<_>>()
            .join("\n");
        match translator.extract_terms(&sample) {
            Ok(n) => terms = n,
            Err(e) => tracing::warn!("自动术语提取失败：{e}"),
        }
        on_progress(Stage::Terms, 1, 1);
    }
    if opts.save_glossary && !translator.glossary.is_empty() {
        let (mono, _) = output_paths(input, opts);
        let path = mono.with_file_name(
            mono.file_name()
                .map(|n| n.to_string_lossy().replace(".mono.pdf", ".glossary.csv"))
                .unwrap_or_else(|| "glossary.csv".into()),
        );
        let csv: String = std::iter::once("source,target,tgt_lng".to_owned())
            .chain(translator.glossary.iter().map(|t| {
                let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
                format!("{},{},{}", q(&t.source), q(&t.target), opts.target_lang)
            }))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        // 带 BOM，Excel 打开不乱码
        if let Err(e) = std::fs::write(&path, format!("\u{feff}{csv}\n")) {
            tracing::warn!("术语表保存失败：{e}");
        }
    }
    check()?;
    let t_translate = Instant::now();
    let results =
        translator.translate_all(&texts, cancel, &|d, t| on_progress(Stage::Translate, d, t));
    check()?;
    let translate_ms = t_translate.elapsed().as_millis() as u64;
    // 调试：ANYTOOLS_TRANSLATE_DEBUG=1 时输出每段原文与译文
    if std::env::var_os("ANYTOOLS_TRANSLATE_DEBUG").is_some() {
        for (i, &(w, k)) in paras_all.iter().enumerate() {
            let p = &page_paras[w][k];
            eprintln!(
                "[p{} {:?} 公式 {}] {}\n  → {}",
                p.page + 1,
                p.kind,
                p.formulas.len(),
                p.text,
                results[i].as_deref().unwrap_or("（失败）")
            );
        }
    }

    // ---- 3. 排版 ----
    on_progress(Stage::Render, 0, 1);
    let params = typeset::Params {
        cjk_indent: target_cjk,
        min_scale: 0.55,
    };
    let mut overflow = 0;
    let mut translated_paras = 0;
    for (i, &(w, k)) in paras_all.iter().enumerate() {
        let Some(t) = &results[i] else { continue };
        let p = page_paras[w][k].clone();
        let fw: Vec<f32> = p.formulas.iter().map(|f| f.bbox[2] - f.bbox[0]).collect();
        let lay = typeset::layout(&p, t, &fonts, &fw, &params);
        if lay.overflow {
            overflow += 1;
        }
        translated_paras += 1;
        works[w].items.push((p, lay));
    }
    // ---- 4. 字体与输出 ----
    let mut usage = fonts::Usage::default();
    render::collect_usage(&works, &fonts, &mut usage);
    let mut embedded = vec![];
    for (i, f) in fonts.fonts.iter().enumerate() {
        match usage.glyphs.get(i).filter(|g| !g.is_empty()) {
            Some(used) => {
                // 子集字体名前缀：6 个大写字母
                let tag = format!("ANYTF{}", (b'A' + i as u8) as char);
                embedded.push(Some(fonts::embed(&mut doc, f, used, &tag)?));
            }
            None => embedded.push(None),
        }
    }
    for o in originals.values() {
        flatten(&mut doc, o);
    }
    let translated = render::apply(&mut doc, &works, &fonts, &embedded);
    let selected_ids: Vec<ObjectId> = selected
        .iter()
        .map(|&i| page_ids[&(i as u32 + 1)])
        .collect();
    let order: Vec<ObjectId> = if opts.only_translated_pages {
        selected_ids
            .into_iter()
            .filter(|id| translated.contains_key(id))
            .collect()
    } else {
        page_ids.values().copied().collect()
    };
    let (mono_path, dual_path) = output_paths(input, opts);
    if let Some(dir) = mono_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut outputs = Outputs::default();
    let save = |doc: &mut Document, path: &Path| -> Result<(), TranslateError> {
        doc.compress();
        let tmp = path.with_extension("pdf.tmp");
        doc.save(&tmp)
            .map_err(|e| TranslateError::Pdf(format!("保存失败：{e}")))?;
        std::fs::rename(&tmp, path).map_err(|e| TranslateError::Pdf(format!("保存失败：{e}")))?;
        Ok(())
    };
    if opts.mono {
        let mut mono = doc.clone();
        if opts.only_translated_pages {
            render::keep_pages(&mut mono, order.clone());
        }
        save(&mut mono, &mono_path)?;
        outputs.mono = Some(mono_path);
    }
    if opts.dual {
        let mode = if opts.dual_mode == "alternate" {
            render::DualMode::Alternate
        } else {
            render::DualMode::SideBySide
        };
        render::make_dual(
            &mut doc,
            &order,
            &originals,
            &translated,
            mode,
            opts.translation_first,
        );
        save(&mut doc, &dual_path)?;
        outputs.dual = Some(dual_path);
    }
    on_progress(Stage::Render, 1, 1);
    let u = translator.usage();
    outputs.stats = Stats {
        pages: works.len(),
        paragraphs: translated_paras,
        cached: u.cached,
        failed: u.failed,
        requests: u.requests,
        prompt_tokens: u.prompt_tokens,
        completion_tokens: u.completion_tokens,
        terms,
        overflow,
        layout_ms,
        translate_ms,
        elapsed_ms: start.elapsed().as_millis() as u64,
    };
    Ok(outputs)
}
