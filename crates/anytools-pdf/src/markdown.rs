//! 本地转 Markdown：逐页渲染、识别（配合公式识别引擎得到 LaTeX），按段落拼成 Markdown。
//!
//! 输出位置与 MinerU 一致：`<输出目录>/<文件名>/<文件名>.md`，便于两者互为后备。
//! 本地方式不导出图片和表格结构，只有文字与公式。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anytools_core::tbpu::Parser;
use anytools_core::{FormulaKind, OcrEngine, PageResult};

use crate::pipeline::{LayerMode, Progress, SearchableOptions, make_searchable};
use crate::{PdfError, PdfTool};

/// 能直接识别的图片扩展名。
const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "bmp", "webp", "tif", "tiff", "gif"];

/// 是否为本地转换支持的输入（PDF 或常见图片）。
pub fn supported(input: &Path) -> bool {
    let ext = input
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    ext == "pdf" || IMAGE_EXTS.contains(&ext.as_str())
}

/// 把一页已经过排版解析（多栏段落）的结果写成 Markdown：段落之间空一行，独立公式单独成段。
pub fn page_markdown(page: &PageResult) -> String {
    let mut s = String::new();
    let blank = |s: &mut String| {
        let t = s.trim_end_matches([' ', '\n']).len();
        s.truncate(t);
        if !s.is_empty() {
            s.push_str("\n\n");
        }
    };
    for b in &page.blocks {
        let text = b.text.trim();
        if text.is_empty() {
            continue;
        }
        if b.formula == Some(FormulaKind::Display) {
            blank(&mut s);
            s.push_str(text);
            blank(&mut s);
            continue;
        }
        s.push_str(text);
        if b.end.contains('\n') {
            blank(&mut s);
        } else {
            s.push_str(&b.end);
        }
    }
    s.trim_end().to_owned()
}

/// 本地转换。`engines` 的个数即并行识别线程数；`pages` 为页范围（空为全部，图片忽略）。
/// 进度事件同 [`make_searchable`]；返回生成的 Markdown 文件路径。
pub fn convert_local(
    pdf: &PdfTool,
    engines: &[Arc<dyn OcrEngine>],
    input: &Path,
    out_dir: &Path,
    pages: &str,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(Progress),
) -> Result<PathBuf, PdfError> {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("document")
        .to_owned();
    let dir = out_dir.join(&stem);
    std::fs::create_dir_all(&dir).map_err(|e| PdfError::Save(format!("无法创建输出目录：{e}")))?;
    let md_path = dir.join(format!("{stem}.md"));
    let is_pdf = input
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

    let mut parts: Vec<(usize, String)> = Vec::new();
    if is_pdf {
        let opts = SearchableOptions {
            mode: LayerMode::Force,
            pages: pages.to_owned(),
            parser: Parser::MultiPara,
            write_pdf: false,
            ..Default::default()
        };
        let mut first_err = None;
        make_searchable(pdf, engines, input, &md_path, &opts, cancel, |p| {
            if let Progress::Recognized { index, result } = &p {
                parts.push((*index, page_markdown(result)));
            }
            if let Progress::Page(r) = &p
                && let crate::pipeline::PageStatus::Failed { error } = &r.status
            {
                first_err.get_or_insert_with(|| error.clone());
            }
            on_progress(p);
        })?;
        if parts.is_empty()
            && let Some(e) = first_err
        {
            return Err(PdfError::Render(format!("识别失败：{e}")));
        }
    } else {
        let engine = engines
            .first()
            .ok_or_else(|| PdfError::Render("没有可用的识别引擎".into()))?;
        let image = image::open(input)
            .map_err(|e| PdfError::Open(format!("{}：{e}", input.display())))?
            .to_rgb8();
        let mut page = engine
            .recognize(&image)
            .map_err(|e| PdfError::Render(format!("识别失败：{e}")))?;
        page.blocks = Parser::MultiPara.run(page.blocks);
        parts.push((0, page_markdown(&page)));
    }
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(PdfError::Cancelled);
    }

    parts.sort_by_key(|(i, _)| *i);
    let multi = parts.len() > 1;
    let mut md = String::new();
    for (i, text) in parts {
        if multi {
            md.push_str(&format!("<!-- page {} -->\n\n", i + 1));
        }
        if !text.is_empty() {
            md.push_str(&text);
            md.push_str("\n\n");
        }
    }
    std::fs::write(&md_path, md.trim_end().to_owned() + "\n")
        .map_err(|e| PdfError::Save(format!("{}：{e}", md_path.display())))?;
    Ok(md_path)
}

#[cfg(test)]
mod tests {
    use anytools_core::TextBlock;

    use super::*;

    fn tb(text: &str, end: &str) -> TextBlock {
        let mut b = TextBlock::from_rect(text, [0., 0., 10., 10.], 1.0);
        b.end = end.into();
        b
    }

    #[test]
    fn paragraphs_and_display_formulas() {
        let mut inline = tb("设 $|x|<1$，证明：", "\n");
        inline.formula = Some(FormulaKind::Inline);
        let display = TextBlock::formula(r"\sum x", [0.; 4], 1.0, FormulaKind::Display);
        let page = PageResult {
            blocks: vec![
                tb("第一段第一行", ""),
                tb("第一段第二行", "\n"),
                inline,
                display,
                tb("Hello", " "),
                tb("world.", "\n"),
            ],
            ..Default::default()
        };
        assert_eq!(
            page_markdown(&page),
            "第一段第一行第一段第二行\n\n设 $|x|<1$，证明：\n\n$$\\sum x$$\n\nHello world."
        );
    }

    #[test]
    fn display_formula_inside_paragraph_is_split_out() {
        let mut d = TextBlock::formula("a=b", [0.; 4], 1.0, FormulaKind::Display);
        d.end = " ".into();
        let page = PageResult {
            blocks: vec![tb("可得", " "), d, tb("于是", "\n")],
            ..Default::default()
        };
        assert_eq!(page_markdown(&page), "可得\n\n$$a=b$$\n\n于是");
    }

    #[test]
    fn supported_inputs() {
        assert!(supported(Path::new("a.PDF")));
        assert!(supported(Path::new("a.jpeg")));
        assert!(!supported(Path::new("a.docx")));
    }
}
