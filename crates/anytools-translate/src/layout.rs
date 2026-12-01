//! 版面分析：渲染页面 → PP-DocLayout 检测 → 区域换算到 PDF 用户空间。
//!
//! 默认 PP-DocLayoutV3（25 类，含行内公式与阅读顺序）；可选更小的 PP-DocLayout-M（23 类）。
//! 模型首次使用时由 oar-ocr 从 ModelScope 下载并校验。

use std::sync::Mutex;

use anytools_engines::LocalConfig;
use image::RgbImage;
use oar_ocr::domain::tasks::layout_detection::LayoutDetectionConfig;
use oar_ocr::predictors::LayoutDetectionPredictor;

use crate::TranslateError;

/// 区域类别（统一不同模型的标签）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Text,
    Title,
    DocTitle,
    Abstract,
    Caption,
    Footnote,
    Reference,
    Table,
    Figure,
    DisplayFormula,
    InlineFormula,
    FormulaNumber,
    Header,
    Footer,
    PageNumber,
    Algorithm,
    Aside,
    Other,
}

impl Kind {
    pub fn from_label(l: &str) -> Kind {
        match l {
            "text" | "content" | "paragraph" => Kind::Text,
            "paragraph_title" | "title" => Kind::Title,
            "doc_title" => Kind::DocTitle,
            "abstract" => Kind::Abstract,
            "figure_title" | "table_title" | "chart_title" | "figure_caption" | "table_caption" => {
                Kind::Caption
            }
            "footnote" | "vision_footnote" => Kind::Footnote,
            "reference" | "reference_content" => Kind::Reference,
            "table" => Kind::Table,
            "image" | "chart" | "figure" | "header_image" | "footer_image" | "seal" => Kind::Figure,
            "display_formula" | "formula" | "equation" => Kind::DisplayFormula,
            "inline_formula" => Kind::InlineFormula,
            "formula_number" => Kind::FormulaNumber,
            "header" => Kind::Header,
            "footer" => Kind::Footer,
            "number" => Kind::PageNumber,
            "algorithm" => Kind::Algorithm,
            "aside_text" => Kind::Aside,
            _ => Kind::Other,
        }
    }

    /// 是否为需要翻译的文字类区域。
    pub fn translatable(self, opts: &crate::TranslateOptions) -> bool {
        match self {
            Kind::Text
            | Kind::Title
            | Kind::DocTitle
            | Kind::Abstract
            | Kind::Caption
            | Kind::Footnote => true,
            Kind::Aside => true,
            Kind::Reference => !opts.skip_references,
            Kind::Table => opts.translate_tables,
            _ => false,
        }
    }

    /// 区域内的文字不应被搬动（公式、图表、页眉页脚等）。
    pub fn protected(self) -> bool {
        matches!(
            self,
            Kind::DisplayFormula | Kind::FormulaNumber | Kind::Figure | Kind::Algorithm
        )
    }
}

/// 页面上的一个区域（PDF 用户空间）。
#[derive(Debug, Clone)]
pub struct Region {
    pub kind: Kind,
    pub label: String,
    /// `[x0, y0, x1, y1]`
    pub bbox: [f32; 4],
    pub score: f32,
    /// 阅读顺序（模型给出时有效，否则为检测顺序）。
    pub order: usize,
}

impl Region {
    pub fn contains(&self, x: f32, y: f32, pad: f32) -> bool {
        x >= self.bbox[0] - pad
            && x <= self.bbox[2] + pad
            && y >= self.bbox[1] - pad
            && y <= self.bbox[3] + pad
    }
    pub fn area(&self) -> f32 {
        (self.bbox[2] - self.bbox[0]).max(0.0) * (self.bbox[3] - self.bbox[1]).max(0.0)
    }
}

/// 可选的版面模型。
pub const MODELS: &[(&str, &str)] = &[
    ("pp-doclayoutv3", "pp-doclayoutv3.onnx"),
    ("pp-doclayout-m", "pp-doclayout-m.onnx"),
    ("pp-doclayout-s", "pp-doclayout-s.onnx"),
];

/// 版面检测器（线程安全，内部串行推理）。
pub struct LayoutModel {
    predictor: Mutex<LayoutDetectionPredictor>,
}

impl LayoutModel {
    /// `name` 见 [`MODELS`]；`local` 提供设备与线程设置。
    pub fn new(name: &str, local: &LocalConfig) -> Result<Self, TranslateError> {
        let file = MODELS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, f)| *f)
            .ok_or_else(|| TranslateError::Config(format!("未知的版面模型：{name}")))?;
        let path = oar_ocr::download::resolve_path(file)
            .map_err(|e| TranslateError::Model(format!("版面模型下载失败：{e}")))?;
        let (preset, config) = match name {
            "pp-doclayoutv3" => (
                "pp_doclayoutv3",
                LayoutDetectionConfig::with_pp_doclayoutv3_defaults(),
            ),
            "pp-doclayout-m" => (
                "pp_doclayout_m",
                LayoutDetectionConfig::with_pp_structurev3_thresholds(),
            ),
            _ => (
                "pp_doclayout_s",
                LayoutDetectionConfig::with_pp_structurev3_thresholds(),
            ),
        };
        let mut builder = LayoutDetectionPredictor::builder()
            .model_name(preset)
            .with_config(config);
        if let Some(ort) = anytools_engines::local::session_config(local) {
            builder = builder.with_ort_config(ort);
        }
        let predictor = builder
            .build(path.as_path())
            .map_err(|e| TranslateError::Model(format!("版面模型加载失败：{e}")))?;
        Ok(Self {
            predictor: Mutex::new(predictor),
        })
    }

    /// 检测一张页面图片，返回 (标签, 像素框 [x0,y0,x1,y1], 置信度)，按阅读顺序。
    pub fn detect(&self, img: &RgbImage) -> Result<Vec<(String, [f32; 4], f32)>, TranslateError> {
        let p = self
            .predictor
            .lock()
            .map_err(|_| TranslateError::Model("版面模型锁已损坏".into()))?;
        let r = p
            .predict(vec![img.clone()])
            .map_err(|e| TranslateError::Model(format!("版面分析失败：{e}")))?;
        let mut out: Vec<(String, [f32; 4], f32)> = r
            .elements
            .into_iter()
            .next()
            .unwrap_or_default()
            .into_iter()
            .map(|e| {
                let xs = e.bbox.points.iter().map(|p| p.x);
                let ys = e.bbox.points.iter().map(|p| p.y);
                let b = [
                    xs.clone().fold(f32::MAX, f32::min),
                    ys.clone().fold(f32::MAX, f32::min),
                    xs.fold(f32::MIN, f32::max),
                    ys.fold(f32::MIN, f32::max),
                ];
                (e.element_type, b, e.score)
            })
            .collect();
        if !r.is_reading_order_sorted {
            // 没有阅读顺序时按“上到下、左到右”的粗略顺序
            out.sort_by(|a, b| {
                (a.1[1] / 20.0)
                    .floor()
                    .total_cmp(&(b.1[1] / 20.0).floor())
                    .then(a.1[0].total_cmp(&b.1[0]))
            });
        }
        Ok(out)
    }
}
