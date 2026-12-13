//! 版面分析：渲染页面 → PP-DocLayout 检测 → 区域换算到 PDF 用户空间。
//!
//! 默认 PP-DocLayoutV3（25 类，含行内公式与阅读顺序）；可选更小的 PP-DocLayout-M（23 类）。
//! 模型首次使用时由 oar-ocr 从 ModelScope 下载并校验。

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

pub use anytools_engines::layout::{LayoutModel, MODELS};
