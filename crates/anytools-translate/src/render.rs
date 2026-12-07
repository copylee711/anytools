//! 输出：改写页面内容（删除原文、重画公式、写入译文），生成单语与双语对照 PDF。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::content::{Color, PageGlyphs, page_resources, rewrite_with_rules};
use crate::fonts::{Embedded, FontSet, Usage};
use crate::paragraph::Paragraph;
use crate::typeset::{Item, Layout};

/// 一页的翻译结果。
pub struct PageWork {
    pub index: usize,
    pub page_id: ObjectId,
    pub glyphs: PageGlyphs,
    /// (段落, 排版)
    pub items: Vec<(Paragraph, Layout)>,
}

fn stroke_ops(c: &Color) -> Option<String> {
    Some(match c {
        Color::Gray(g) => format!("{g:.3} G\n"),
        Color::Rgb(r, g, b) => format!("{r:.3} {g:.3} {b:.3} RG\n"),
        Color::Cmyk(c, m, y, k) => format!("{c:.3} {m:.3} {y:.3} {k:.3} K\n"),
        Color::Other(_) => return None,
    })
}

/// 第一遍：统计译文用到的字形。
pub fn collect_usage(pages: &[PageWork], fonts: &FontSet, usage: &mut Usage) {
    for p in pages {
        for (_, layout) in &p.items {
            for line in &layout.lines {
                for it in &line.items {
                    if let Item::Text { text, .. } = it {
                        for run in fonts.shape(text) {
                            for (g, c) in run.gids.iter().zip(&run.chars) {
                                usage.add(run.font, *g, *c);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn f(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

/// 合并水平区间并计算总覆盖宽度。
fn merged_width(mut spans: Vec<(f32, f32)>) -> f32 {
    if spans.is_empty() {
        return 0.0;
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut total = 0.0f32;
    let (mut cur0, mut cur1) = spans[0];
    for (a, b) in spans.into_iter().skip(1) {
        if a <= cur1 + 0.5 {
            cur1 = cur1.max(b);
        } else {
            total += (cur1 - cur0).max(0.0);
            cur0 = a;
            cur1 = b;
        }
    }
    total + (cur1 - cur0).max(0.0)
}

/// 找出属于已翻译段落的原文下划线（要从原内容流中移除），并判断哪些段落整段带下划线（重绘到译文上）。
///
/// 判断条件同时约束竖直位置（基线下方约 0..0.42 倍字号）、线条粗细与水平边界（不超出该行文字范围），
/// 因此不会误删页宽分隔线、表格边框或公式分数线。
fn find_underlines(p: &PageWork) -> (HashSet<usize>, Vec<bool>) {
    let mut remove_rules = HashSet::new();
    let mut underlined = vec![false; p.items.len()];
    if p.glyphs.rules.is_empty() {
        return (remove_rules, underlined);
    }
    for (pi, (para, _)) in p.items.iter().enumerate() {
        if para.cover.is_some() || para.glyphs.is_empty() {
            continue;
        }
        let mut total_w = 0.0f32;
        let mut covered_w = 0.0f32;
        for line in &para.lines {
            let lw = (line.x1 - line.x0).max(0.0);
            total_w += lw;
            let mut spans: Vec<(f32, f32)> = vec![];
            let pad = line.size * 0.65;
            for (ri, rule) in p.glyphs.rules.iter().enumerate() {
                let h = rule.bbox[3] - rule.bbox[1];
                let w = rule.bbox[2] - rule.bbox[0];
                let mid_y = (rule.bbox[1] + rule.bbox[3]) * 0.5;
                if h > (line.size * 0.25).max(2.2) {
                    continue;
                }
                if mid_y < line.baseline - line.size * 0.42
                    || mid_y > line.baseline + line.size * 0.08
                {
                    continue;
                }
                if rule.bbox[0] < line.x0 - pad || rule.bbox[2] > line.x1 + pad {
                    continue;
                }
                let ov = rule.bbox[2].min(line.x1) - rule.bbox[0].max(line.x0);
                if ov <= 0.0 || (ov < w * 0.5 && w > line.size) {
                    continue;
                }
                // 若完全落在单个行内公式框内部，保留给公式
                let in_formula = para.formulas.iter().any(|fm| {
                    rule.bbox[0] >= fm.bbox[0] - 1.0
                        && rule.bbox[2] <= fm.bbox[2] + 1.0
                        && mid_y >= fm.bbox[1] - 1.0
                        && mid_y <= fm.bbox[3] + 1.0
                });
                if in_formula {
                    continue;
                }
                remove_rules.insert(ri);
                spans.push((rule.bbox[0].max(line.x0), rule.bbox[2].min(line.x1)));
            }
            covered_w += merged_width(spans);
        }
        underlined[pi] = total_w > 0.0 && covered_w >= total_w * 0.80;
    }
    (remove_rules, underlined)
}

/// 生成一页的覆盖内容（译文 + 搬动后的公式 + 整段译文下划线）。
fn overlay(
    p: &PageWork,
    fonts: &FontSet,
    embedded: &[Option<Embedded>],
    underlined: &[bool],
) -> String {
    let mut s = String::new();
    for (pi, (para, layout)) in p.items.iter().enumerate() {
        if let Some([r, g, b_]) = para.cover {
            // 扫描页：先用背景色盖住原文
            let b = para.bbox;
            let _ = writeln!(
                s,
                "q {} {} {} rg {} {} {} {} re f Q",
                f(r),
                f(g),
                f(b_),
                f(b[0] - 1.0),
                f(b[1] - 1.0),
                f(b[2] - b[0] + 2.0),
                f(b[3] - b[1] + 2.0)
            );
        }
        let color = para.color.fill_ops();
        let bold = para.bold
            || matches!(
                para.kind,
                crate::layout::Kind::Title | crate::layout::Kind::DocTitle
            );
        // 译文
        s.push_str("BT\n");
        s.push_str(&color);
        if bold && let Some(st) = stroke_ops(&para.color) {
            let _ = writeln!(s, "{st}2 Tr {} w", f(layout.size * 0.035));
        } else {
            s.push_str("0 Tr\n");
        }
        let mut cur_font: Option<(usize, String)> = None;
        let mut line_spans: Vec<(f32, f32, f32)> = vec![]; // (baseline, x0, x1)
        for line in &layout.lines {
            let _ = writeln!(s, "{} Tc", f(line.char_spacing));
            let mut lx0 = f32::MAX;
            let mut lx1 = f32::MIN;
            for it in &line.items {
                match it {
                    Item::Text { x, size, text } => {
                        let start_x = *x;
                        let mut x = start_x;
                        for run in fonts.shape(text) {
                            let Some(Some(e)) = embedded.get(run.font) else {
                                continue;
                            };
                            let key = (run.font, f(*size));
                            if cur_font.as_ref() != Some(&key) {
                                let _ = writeln!(s, "/ATF{} {} Tf", run.font, key.1);
                                cur_font = Some(key);
                            }
                            let hex: String = run
                                .gids
                                .iter()
                                .map(|g| format!("{:04X}", e.remap.get(*g).unwrap_or(0)))
                                .collect();
                            let _ =
                                writeln!(s, "1 0 0 1 {} {} Tm <{hex}> Tj", f(x), f(line.baseline));
                            x += run.advances.iter().sum::<f32>() * size
                                + line.char_spacing * run.gids.len() as f32;
                        }
                        if x > start_x {
                            // 末字之后不含多余的 Tc
                            let end_x = (x - line.char_spacing).max(start_x);
                            lx0 = lx0.min(start_x);
                            lx1 = lx1.max(end_x);
                        }
                    }
                    Item::Formula { x, index } => {
                        if let Some(fm) = para.formulas.get(*index) {
                            let fw = (fm.bbox[2] - fm.bbox[0]).max(0.0);
                            lx0 = lx0.min(*x);
                            lx1 = lx1.max(*x + fw);
                        }
                    }
                }
            }
            if lx1 > lx0 + 0.5 {
                line_spans.push((line.baseline, lx0, lx1));
            }
        }
        s.push_str("ET\n");
        if underlined.get(pi).copied().unwrap_or(false) {
            let uh = (layout.size * 0.06).clamp(0.45, 1.35);
            for (baseline, lx0, lx1) in line_spans {
                let uy = baseline - layout.size * 0.16 - uh;
                let _ = write!(
                    s,
                    "q\n{color}{} {} {} {} re f\nQ\n",
                    f(lx0),
                    f(uy),
                    f(lx1 - lx0),
                    f(uh)
                );
            }
        }
        // 公式：原字形按原字体、原颜色画到新位置
        for line in &layout.lines {
            for it in &line.items {
                let Item::Formula { x, index } = it else {
                    continue;
                };
                let Some(fm) = para.formulas.get(*index) else {
                    continue;
                };
                let dx = x - fm.bbox[0];
                let dy = line.baseline - fm.baseline;
                for &gi in &fm.glyphs {
                    let g = &p.glyphs.glyphs[gi];
                    if g.is_space() {
                        continue;
                    }
                    let t = g.trm;
                    let mut code = String::new();
                    for k in (0..g.code_len).rev() {
                        let _ = write!(code, "{:02X}", (g.code >> (8 * k as u32)) & 0xFF);
                    }
                    let _ = write!(
                        s,
                        "BT\n{}{} Tr 100 Tz 0 Tc 0 Tw 0 Ts\n/{} 1 Tf\n{} {} {} {} {} {} Tm <{code}> Tj\nET\n",
                        g.color.fill_ops(),
                        g.render_mode,
                        String::from_utf8_lossy(&g.font_res),
                        f(t[0]),
                        f(t[1]),
                        f(t[2]),
                        f(t[3]),
                        f(t[4] + dx),
                        f(t[5] + dy),
                    );
                }
            }
        }
    }
    s
}

/// 页面原始信息（改写前保存，双语输出用）。
pub struct Original {
    pub page_id: ObjectId,
    pub content: Vec<u8>,
    pub resources: Dictionary,
    pub crop: [f32; 4],
    pub media: [f32; 4],
    pub rotate: i64,
}

fn rect(doc: &Document, page: ObjectId, key: &[u8]) -> Option<[f32; 4]> {
    let mut id = page;
    for _ in 0..32 {
        let d = doc.get_dictionary(id).ok()?;
        if let Ok(o) = d.get(key) {
            let o = crate::font::deref(doc, o);
            let v: Vec<f32> = o
                .as_array()
                .ok()?
                .iter()
                .filter_map(|x| crate::font::num(crate::font::deref(doc, x)))
                .collect();
            if v.len() == 4 {
                return Some([
                    v[0].min(v[2]),
                    v[1].min(v[3]),
                    v[0].max(v[2]),
                    v[1].max(v[3]),
                ]);
            }
        }
        id = d.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

fn inherited_num(doc: &Document, page: ObjectId, key: &[u8]) -> Option<f32> {
    let mut id = page;
    for _ in 0..32 {
        let d = doc.get_dictionary(id).ok()?;
        if let Ok(o) = d.get(key) {
            return crate::font::num(crate::font::deref(doc, o));
        }
        id = d.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

pub fn original(doc: &Document, page_id: ObjectId) -> Original {
    let media = rect(doc, page_id, b"MediaBox").unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let crop = rect(doc, page_id, b"CropBox")
        .map(|c| {
            [
                c[0].max(media[0]),
                c[1].max(media[1]),
                c[2].min(media[2]),
                c[3].min(media[3]),
            ]
        })
        .filter(|c| c[2] > c[0] && c[3] > c[1])
        .unwrap_or(media);
    Original {
        page_id,
        content: doc.get_page_content(page_id),
        resources: page_resources(doc, page_id),
        crop,
        media,
        rotate: (inherited_num(doc, page_id, b"Rotate").unwrap_or(0.0) as i64).rem_euclid(360),
    }
}

/// 把译文写进文档的页面（单语结果）。返回每页改写后的完整内容与资源（双语输出用）。
pub fn apply(
    doc: &mut Document,
    pages: &[PageWork],
    fonts: &FontSet,
    embedded: &[Option<Embedded>],
) -> HashMap<ObjectId, (Vec<u8>, Dictionary)> {
    let mut out = HashMap::new();
    for p in pages {
        if p.items.is_empty() {
            continue;
        }
        let remove: HashSet<(usize, usize)> = p
            .items
            .iter()
            .flat_map(|(para, _)| para.glyphs.iter())
            .map(|&i| (p.glyphs.glyphs[i].op, p.glyphs.glyphs[i].sub))
            .collect();
        let (remove_rules, underlined) = find_underlines(p);
        let ops = rewrite_with_rules(&p.glyphs, &remove, &remove_rules);
        let mut bytes = b"q\n".to_vec();
        bytes.extend(Content { operations: ops }.encode().unwrap_or_default());
        bytes.extend_from_slice(b"\nQ\n");
        bytes.extend(overlay(p, fonts, embedded, &underlined).into_bytes());
        let mut res = page_resources(doc, p.page_id);
        let mut font_dict = match res.get(b"Font").ok().map(|o| crate::font::deref(doc, o)) {
            Some(Object::Dictionary(d)) => d.clone(),
            _ => Dictionary::new(),
        };
        for (i, e) in embedded.iter().enumerate() {
            if let Some(e) = e {
                font_dict.set(format!("ATF{i}"), e.id);
            }
        }
        res.set("Font", font_dict);
        let mut stream = Stream::new(Dictionary::new(), bytes.clone());
        let _ = stream.compress();
        let cid = doc.add_object(stream);
        if let Ok(d) = doc.get_dictionary_mut(p.page_id) {
            d.set("Contents", cid);
            d.set("Resources", res.clone());
        }
        out.insert(p.page_id, (bytes, res));
    }
    out
}

fn form(doc: &mut Document, content: Vec<u8>, res: Dictionary, crop: [f32; 4]) -> ObjectId {
    let mut s = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => crop.iter().map(|v| Object::Real(*v)).collect::<Vec<_>>(),
            "Resources" => res,
        },
        content,
    );
    let _ = s.compress();
    doc.add_object(s)
}

fn pages_root(doc: &Document) -> Option<ObjectId> {
    doc.catalog().ok()?.get(b"Pages").ok()?.as_reference().ok()
}

/// 重建页面树为给定的页序列。
fn set_pages(doc: &mut Document, kids: Vec<ObjectId>) {
    let Some(root) = pages_root(doc) else { return };
    for k in &kids {
        if let Ok(d) = doc.get_dictionary_mut(*k) {
            d.set("Parent", root);
        }
    }
    if let Ok(d) = doc.get_dictionary_mut(root) {
        d.set("Count", kids.len() as i64);
        d.set(
            "Kids",
            kids.into_iter().map(Object::Reference).collect::<Vec<_>>(),
        );
    }
}

/// 双语输出方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualMode {
    SideBySide,
    Alternate,
}

/// 把（已写入译文的）文档改成双语对照：左右并排或原文 / 译文交替。
/// `order` 为输出的页面（原文档页对象），`translated` 为有译文的页及其改写后内容。
pub fn make_dual(
    doc: &mut Document,
    order: &[ObjectId],
    originals: &BTreeMap<ObjectId, Original>,
    translated: &HashMap<ObjectId, (Vec<u8>, Dictionary)>,
    mode: DualMode,
    translation_first: bool,
) {
    // 有旋转页时左右并排的坐标处理复杂，改为交替
    let mode = if mode == DualMode::SideBySide && originals.values().any(|o| o.rotate != 0) {
        DualMode::Alternate
    } else {
        mode
    };
    let mut kids = vec![];
    for &pid in order {
        let Some(o) = originals.get(&pid) else {
            continue;
        };
        let Some((tc, tr)) = translated.get(&pid) else {
            // 没有译文的页原样保留
            kids.push(pid);
            continue;
        };
        match mode {
            DualMode::SideBySide => {
                let a = form(doc, o.content.clone(), o.resources.clone(), o.crop);
                let b = form(doc, tc.clone(), tr.clone(), o.crop);
                let (left, right) = if translation_first { (b, a) } else { (a, b) };
                let (w, h) = (o.crop[2] - o.crop[0], o.crop[3] - o.crop[1]);
                let content = format!(
                    "q 1 0 0 1 {} {} cm /L Do Q\nq 1 0 0 1 {} {} cm /R Do Q\n",
                    f(-o.crop[0]),
                    f(-o.crop[1]),
                    f(w - o.crop[0]),
                    f(-o.crop[1])
                );
                let mut cs = Stream::new(Dictionary::new(), content.into_bytes());
                let _ = cs.compress();
                let cid = doc.add_object(cs);
                let page = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "MediaBox" => vec![0.into(), 0.into(), Object::Real(w * 2.0), Object::Real(h)],
                    "Contents" => cid,
                    "Resources" => dictionary! { "XObject" => dictionary! { "L" => left, "R" => right } },
                });
                kids.push(page);
            }
            DualMode::Alternate => {
                // 原文页：用改写前的内容建一个新页对象（注释只留在译文页上）
                let mut cs = Stream::new(Dictionary::new(), o.content.clone());
                let _ = cs.compress();
                let cid = doc.add_object(cs);
                let mut d = dictionary! {
                    "Type" => "Page",
                    "MediaBox" => o.media.iter().map(|v| Object::Real(*v)).collect::<Vec<_>>(),
                    "CropBox" => o.crop.iter().map(|v| Object::Real(*v)).collect::<Vec<_>>(),
                    "Contents" => cid,
                    "Resources" => o.resources.clone(),
                };
                if o.rotate != 0 {
                    d.set("Rotate", o.rotate);
                }
                let orig = doc.add_object(d);
                if translation_first {
                    kids.extend([pid, orig]);
                } else {
                    kids.extend([orig, pid]);
                }
            }
        }
    }
    set_pages(doc, kids);
    // 书签指向的页已不在页树里，去掉以免阅读器报错
    if let Ok(cat) = doc.catalog_mut() {
        cat.remove(b"Outlines");
    }
}

/// 只保留指定的页。
pub fn keep_pages(doc: &mut Document, kids: Vec<ObjectId>) {
    set_pages(doc, kids);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::Rule;
    use crate::layout::Kind;
    use crate::paragraph::Line;

    fn dummy_para(lines: Vec<Line>) -> Paragraph {
        Paragraph {
            page: 0,
            kind: Kind::Text,
            text: "hello".into(),
            formulas: vec![],
            glyphs: vec![0],
            lines,
            bbox: [100.0, 690.0, 300.0, 710.0],
            size: 10.0,
            color: Color::Rgb(0.0, 0.0, 1.0),
            bold: false,
            indent: 0.0,
            floor: 680.0,
            cover: None,
        }
    }

    #[test]
    fn detects_full_and_partial_underlines_and_keeps_dividers() {
        let rules = vec![
            // 0: 整段下划线（匹配第 0 段）
            Rule {
                paint_op: 1,
                ops: vec![0],
                total_subpaths: 1,
                clipped: false,
                bbox: [100.0, 698.0, 200.0, 698.8],
            },
            // 1: 行内局部链接下划线（仅覆盖第 1 段 25% 宽度）
            Rule {
                paint_op: 3,
                ops: vec![2],
                total_subpaths: 1,
                clipped: false,
                bbox: [250.0, 658.0, 300.0, 658.8],
            },
            // 2: 整页宽水平分隔线（远超行宽，不得误删）
            Rule {
                paint_op: 5,
                ops: vec![4],
                total_subpaths: 1,
                clipped: false,
                bbox: [50.0, 698.0, 550.0, 699.0],
            },
        ];
        let pw = PageWork {
            index: 0,
            page_id: (1, 0),
            glyphs: PageGlyphs {
                ops: vec![],
                glyphs: vec![],
                fonts: vec![],
                font_refs: HashMap::new(),
                rules,
            },
            items: vec![
                (
                    dummy_para(vec![Line {
                        baseline: 700.0,
                        x0: 100.0,
                        x1: 200.0,
                        size: 10.0,
                    }]),
                    Layout {
                        lines: vec![],
                        size: 10.0,
                        overflow: false,
                    },
                ),
                (
                    dummy_para(vec![Line {
                        baseline: 660.0,
                        x0: 100.0,
                        x1: 300.0,
                        size: 10.0,
                    }]),
                    Layout {
                        lines: vec![],
                        size: 10.0,
                        overflow: false,
                    },
                ),
            ],
        };
        let (removed, underlined) = find_underlines(&pw);
        assert!(removed.contains(&0));
        assert!(removed.contains(&1));
        assert!(!removed.contains(&2));
        assert_eq!(underlined, vec![true, false]);
    }
}
