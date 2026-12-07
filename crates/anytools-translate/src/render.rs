//! 输出：改写页面内容（删除原文、重画公式、写入译文），生成单语与双语对照 PDF。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::content::{
    Color, LinkTarget, PageGlyphs, PageLink, extract_links, page_resources, rewrite_with_rules,
};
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
        for (para, layout) in &p.items {
            for line in &layout.lines {
                for it in &line.items {
                    if let Item::Text { text, .. } = it {
                        for run in fonts.shape_style(text, para.sans) {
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

/// 在内容流中切换填充颜色与伪粗体描边状态。
fn emit_text_style(s: &mut String, color: &Color, bold: bool, size: f32) {
    s.push_str(&color.fill_ops());
    if bold && let Some(st) = stroke_ops(color) {
        let _ = writeln!(s, "{st}2 Tr {} w", f(size * 0.032));
    } else {
        s.push_str("0 Tr\n");
    }
}

/// 生成一页的覆盖内容（译文 + 搬动后的公式 + 译文下划线）及重排后的可点击超链接区域。
fn overlay(
    p: &PageWork,
    fonts: &FontSet,
    embedded: &[Option<Embedded>],
    underlined: &[bool],
) -> (String, Vec<PageLink>) {
    let mut s = String::new();
    let mut rendered_links: Vec<PageLink> = vec![];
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
        // 原生 PDF 已有精确字形字重，不再强行把 Title/DocTitle 渲染为粗体（避免常规字重的引导语如 "Teams are required to:" 误加粗）；
        // 仅扫描页（无原文字形）按版面标题类别加粗。
        let base_bold = para.bold
            || (para.cover.is_some()
                && matches!(
                    para.kind,
                    crate::layout::Kind::Title | crate::layout::Kind::DocTitle
                ));
        let whole_link = para
            .links
            .first()
            .is_some_and(|l| l.whole_para)
            .then_some(0usize);
        // 译文
        s.push_str("BT\n");
        let mut cur_paint: Option<(String, bool)> = None;
        let mut cur_font: Option<(usize, String)> = None;
        let mut line_spans: Vec<(f32, f32, f32)> = vec![]; // (baseline, x0, x1)
        let mut para_link_spans: Vec<(f32, usize, f32, f32)> = vec![]; // (baseline, link_idx, x0, x1)
        let mut para_inline_uls: Vec<(f32, String, f32, f32)> = vec![]; // (baseline, fill_ops, x0, x1)
        for line in &layout.lines {
            let _ = writeln!(s, "{} Tc", f(line.char_spacing));
            let mut lx0 = f32::MAX;
            let mut lx1 = f32::MIN;
            let mut line_links: Vec<(usize, f32, f32)> = vec![];
            let mut line_uls: Vec<(String, f32, f32)> = vec![];
            for it in &line.items {
                match it {
                    Item::Text {
                        x,
                        size,
                        text,
                        style,
                    } => {
                        let eff_link = style.link.filter(|&li| li < para.links.len());
                        let (eff_color, eff_bold, eff_italic, eff_ul) = match eff_link {
                            Some(li) => {
                                let ls = &para.links[li];
                                (
                                    &ls.color,
                                    ls.bold || style.bold,
                                    ls.italic || style.italic,
                                    ls.underlined || style.underline,
                                )
                            }
                            None => {
                                let c = style
                                    .color
                                    .and_then(|ci| para.inline_colors.get(ci))
                                    .unwrap_or(&para.color);
                                (
                                    c,
                                    base_bold || style.bold,
                                    para.italic || style.italic,
                                    style.underline,
                                )
                            }
                        };
                        let fill = eff_color.fill_ops();
                        let paint_key = (fill.clone(), eff_bold);
                        if cur_paint.as_ref() != Some(&paint_key) {
                            emit_text_style(&mut s, eff_color, eff_bold, layout.size);
                            cur_paint = Some(paint_key);
                        }
                        let skew = if eff_italic { "0.21" } else { "0" };
                        let start_x = *x;
                        let mut x = start_x;
                        for run in fonts.shape_style(text, para.sans) {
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
                            let _ = writeln!(
                                s,
                                "1 0 {skew} 1 {} {} Tm <{hex}> Tj",
                                f(x),
                                f(line.baseline)
                            );
                            x += run.advances.iter().sum::<f32>() * size
                                + line.char_spacing * run.gids.len() as f32;
                        }
                        if x > start_x {
                            // 末字之后不含多余的 Tc
                            let end_x = (x - line.char_spacing).max(start_x);
                            lx0 = lx0.min(start_x);
                            lx1 = lx1.max(end_x);
                            if let Some(li) = eff_link {
                                if let Some(last) = line_links.last_mut()
                                    && last.0 == li
                                    && start_x <= last.2 + layout.size * 1.5
                                {
                                    last.2 = last.2.max(end_x);
                                } else {
                                    line_links.push((li, start_x, end_x));
                                }
                            } else if eff_ul {
                                if let Some(last) = line_uls.last_mut()
                                    && last.0 == fill
                                    && start_x <= last.2 + layout.size * 1.5
                                {
                                    last.2 = last.2.max(end_x);
                                } else {
                                    line_uls.push((fill, start_x, end_x));
                                }
                            }
                        }
                    }
                    Item::Formula { x, index } => {
                        if let Some(fm) = para.formulas.get(*index) {
                            let fw = (fm.bbox[2] - fm.bbox[0]).max(0.0);
                            lx0 = lx0.min(*x);
                            lx1 = lx1.max(*x + fw);
                            if let Some(li) = whole_link {
                                if let Some(last) = line_links.last_mut()
                                    && last.0 == li
                                    && *x <= last.2 + layout.size * 1.5
                                {
                                    last.2 = last.2.max(*x + fw);
                                } else {
                                    line_links.push((li, *x, *x + fw));
                                }
                            }
                        }
                    }
                }
            }
            if lx1 > lx0 + 0.5 {
                line_spans.push((line.baseline, lx0, lx1));
            }
            for (li, sx0, sx1) in line_links {
                if sx1 > sx0 + 0.5 {
                    para_link_spans.push((line.baseline, li, sx0, sx1));
                }
            }
            for (fill, sx0, sx1) in line_uls {
                if sx1 > sx0 + 0.5 {
                    para_inline_uls.push((line.baseline, fill, sx0, sx1));
                }
            }
        }
        s.push_str("ET\n");
        let uh = (layout.size * 0.055).clamp(0.35, 0.95);
        let mut drew_whole_link_underline = false;
        for &(baseline, li, sx0, sx1) in &para_link_spans {
            let ls = &para.links[li];
            if ls.underlined {
                let uy = baseline - layout.size * 0.10 - uh;
                let _ = write!(
                    s,
                    "q\n{}{} {} {} {} re f\nQ\n",
                    ls.color.fill_ops(),
                    f(sx0),
                    f(uy),
                    f(sx1 - sx0),
                    f(uh)
                );
                if ls.whole_para {
                    drew_whole_link_underline = true;
                }
            }
            rendered_links.push(PageLink {
                rect: [
                    sx0,
                    baseline - layout.size * 0.22,
                    sx1,
                    baseline + layout.size * 0.88,
                ],
                target: ls.target.clone(),
            });
        }
        for &(baseline, ref fill, sx0, sx1) in &para_inline_uls {
            let uy = baseline - layout.size * 0.10 - uh;
            let _ = write!(
                s,
                "q\n{fill}{} {} {} {} re f\nQ\n",
                f(sx0),
                f(uy),
                f(sx1 - sx0),
                f(uh)
            );
        }
        // 非链接整段下划线（如带下划线的普通标题）或整段链接未由单字形规则检出时的兜底
        let allow_para_underline = (para.links.is_empty() && para_inline_uls.is_empty())
            || (whole_link.is_some() && !drew_whole_link_underline);
        if allow_para_underline && underlined.get(pi).copied().unwrap_or(false) {
            let color = para.color.fill_ops();
            for (baseline, lx0, lx1) in line_spans {
                let uy = baseline - layout.size * 0.10 - uh;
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
    (s, rendered_links)
}

/// 页面原始信息（改写前保存，双语输出用）。
pub struct Original {
    pub page_id: ObjectId,
    pub content: Vec<u8>,
    pub resources: Dictionary,
    pub crop: [f32; 4],
    pub media: [f32; 4],
    pub rotate: i64,
    pub links: Vec<PageLink>,
}

/// 改写后的译文页内容、资源与最终超链接列表（双语输出用）。
pub struct TranslatedPage {
    pub content: Vec<u8>,
    pub resources: Dictionary,
    pub links: Vec<PageLink>,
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

pub fn original(
    doc: &Document,
    page_id: ObjectId,
    dests: &HashMap<Vec<u8>, LinkTarget>,
) -> Original {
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
        links: extract_links(doc, page_id, dests),
    }
}

/// 创建单个 `/Subtype /Link` 注释对象。
///
/// `dx` / `dy` 为矩形坐标平移量；当提供 `page_map`（旧页 → (目标页, 目标竖直平移)）时，
/// 内部跳转目标会重定向到对应的新页与偏移坐标。
fn add_link_annot(
    doc: &mut Document,
    link: &PageLink,
    dx: f32,
    dy: f32,
    page_map: Option<&HashMap<ObjectId, (ObjectId, f32)>>,
) -> Option<ObjectId> {
    let rect = vec![
        Object::Real(link.rect[0] + dx),
        Object::Real(link.rect[1] + dy),
        Object::Real(link.rect[2] + dx),
        Object::Real(link.rect[3] + dy),
    ];
    let mut d = dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => rect,
        "Border" => vec![0.into(), 0.into(), 0.into()],
    };
    match &link.target {
        LinkTarget::Uri(uri) => {
            d.set(
                "A",
                dictionary! {
                    "Type" => "Action",
                    "S" => "URI",
                    "URI" => Object::string_literal(uri.as_str()),
                },
            );
        }
        LinkTarget::GoTo { page_id, left, top } => {
            let (target_pid, tdy) = match page_map {
                Some(m) => *m.get(page_id)?,
                None => (*page_id, 0.0),
            };
            let left_obj = match (left, page_map) {
                // 双语重排后省略水平偏移，保留阅读器当前横向视口
                (_, Some(_)) => Object::Null,
                (Some(x), None) => Object::Real(*x),
                (None, None) => Object::Null,
            };
            let top_obj = match top {
                Some(y) => Object::Real(*y + tdy),
                None => Object::Null,
            };
            d.set(
                "Dest",
                vec![
                    Object::Reference(target_pid),
                    Object::Name(b"XYZ".to_vec()),
                    left_obj,
                    top_obj,
                    Object::Null,
                ],
            );
        }
    }
    Some(doc.add_object(d))
}

/// 用给定超链接列表替换页面的 `/Link` 注释，保留页面上原有的其他注释（批注、高亮等）。
fn replace_link_annots(
    doc: &mut Document,
    page_id: ObjectId,
    links: &[PageLink],
    dx: f32,
    dy: f32,
    page_map: Option<&HashMap<ObjectId, (ObjectId, f32)>>,
) {
    let mut keep: Vec<Object> = vec![];
    if let Ok(page) = doc.get_dictionary(page_id)
        && let Ok(annots) = page.get(b"Annots").map(|o| crate::font::deref(doc, o))
        && let Ok(arr) = annots.as_array()
    {
        for item in arr {
            let is_link = crate::font::deref(doc, item)
                .as_dict()
                .ok()
                .and_then(|d| d.get(b"Subtype").and_then(Object::as_name).ok())
                == Some(b"Link");
            if !is_link {
                keep.push(item.clone());
            }
        }
    }
    for link in links {
        if let Some(id) = add_link_annot(doc, link, dx, dy, page_map) {
            keep.push(Object::Reference(id));
        }
    }
    if let Ok(d) = doc.get_dictionary_mut(page_id) {
        if keep.is_empty() {
            d.remove(b"Annots");
        } else {
            d.set("Annots", keep);
        }
    }
}

/// 把译文写进文档的页面（单语结果）。返回每页改写后的完整内容、资源与超链接（双语输出用）。
pub fn apply(
    doc: &mut Document,
    pages: &[PageWork],
    fonts: &FontSet,
    embedded: &[Option<Embedded>],
) -> HashMap<ObjectId, TranslatedPage> {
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
        let (ov, rendered_links) = overlay(p, fonts, embedded, &underlined);
        bytes.extend(ov.into_bytes());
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
        // 未被翻译段落消耗的原页链接（如图片/未翻译区）原样保留，加上重排后的译文链接
        let consumed: HashSet<usize> = p
            .items
            .iter()
            .flat_map(|(para, _)| para.links.iter())
            .flat_map(|ls| ls.orig_indices.iter().copied())
            .collect();
        let mut final_links: Vec<PageLink> = p
            .glyphs
            .links
            .iter()
            .enumerate()
            .filter(|(i, _)| !consumed.contains(i))
            .map(|(_, l)| l.clone())
            .collect();
        final_links.extend(rendered_links);
        if !p.glyphs.links.is_empty() || !final_links.is_empty() {
            replace_link_annots(doc, p.page_id, &final_links, 0.0, 0.0, None);
        }
        out.insert(
            p.page_id,
            TranslatedPage {
                content: bytes,
                resources: res,
                links: final_links,
            },
        );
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
    translated: &HashMap<ObjectId, TranslatedPage>,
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
    // 第一遍：创建所有双语页对象并建立旧页 → 新页的跳转映射
    enum DualEntry {
        Side {
            old_pid: ObjectId,
            new_pid: ObjectId,
            w: f32,
        },
        Alt {
            old_pid: ObjectId,
            orig_pid: ObjectId,
        },
        Passthrough {
            pid: ObjectId,
        },
    }
    let mut entries: Vec<DualEntry> = vec![];
    let mut side_map: HashMap<ObjectId, (ObjectId, f32)> = HashMap::new();
    let mut alt_orig_map: HashMap<ObjectId, (ObjectId, f32)> = HashMap::new();
    let mut alt_trans_map: HashMap<ObjectId, (ObjectId, f32)> = HashMap::new();

    for &pid in order {
        let Some(o) = originals.get(&pid) else {
            continue;
        };
        let Some(t) = translated.get(&pid) else {
            // 没有译文的页原样保留
            kids.push(pid);
            side_map.insert(pid, (pid, 0.0));
            alt_orig_map.insert(pid, (pid, 0.0));
            alt_trans_map.insert(pid, (pid, 0.0));
            entries.push(DualEntry::Passthrough { pid });
            continue;
        };
        match mode {
            DualMode::SideBySide => {
                let a = form(doc, o.content.clone(), o.resources.clone(), o.crop);
                let b = form(doc, t.content.clone(), t.resources.clone(), o.crop);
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
                side_map.insert(pid, (page, -o.crop[1]));
                entries.push(DualEntry::Side {
                    old_pid: pid,
                    new_pid: page,
                    w,
                });
            }
            DualMode::Alternate => {
                // 原文页：用改写前的内容建一个新页对象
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
                alt_orig_map.insert(pid, (orig, 0.0));
                alt_trans_map.insert(pid, (pid, 0.0));
                entries.push(DualEntry::Alt {
                    old_pid: pid,
                    orig_pid: orig,
                });
            }
        }
    }

    // 第二遍：把原文与译文两侧的超链接注释挂到新页，并将内部跳转重定向到新页树
    for entry in entries {
        match entry {
            DualEntry::Side {
                old_pid,
                new_pid,
                w,
            } => {
                let (Some(o), Some(t)) = (originals.get(&old_pid), translated.get(&old_pid)) else {
                    continue;
                };
                let (orig_dx, trans_dx) = if translation_first {
                    (w - o.crop[0], -o.crop[0])
                } else {
                    (-o.crop[0], w - o.crop[0])
                };
                let dy = -o.crop[1];
                let mut annots: Vec<Object> = vec![];
                for link in &o.links {
                    if let Some(id) = add_link_annot(doc, link, orig_dx, dy, Some(&side_map)) {
                        annots.push(Object::Reference(id));
                    }
                }
                for link in &t.links {
                    if let Some(id) = add_link_annot(doc, link, trans_dx, dy, Some(&side_map)) {
                        annots.push(Object::Reference(id));
                    }
                }
                if !annots.is_empty()
                    && let Ok(d) = doc.get_dictionary_mut(new_pid)
                {
                    d.set("Annots", annots);
                }
            }
            DualEntry::Alt { old_pid, orig_pid } => {
                let (Some(o), Some(t)) = (originals.get(&old_pid), translated.get(&old_pid)) else {
                    continue;
                };
                if !o.links.is_empty() {
                    replace_link_annots(doc, orig_pid, &o.links, 0.0, 0.0, Some(&alt_orig_map));
                }
                if !t.links.is_empty() || !o.links.is_empty() {
                    replace_link_annots(doc, old_pid, &t.links, 0.0, 0.0, Some(&alt_trans_map));
                }
            }
            DualEntry::Passthrough { pid } => {
                if let Some(o) = originals.get(&pid)
                    && !o.links.is_empty()
                {
                    let map = if mode == DualMode::SideBySide {
                        &side_map
                    } else {
                        &alt_trans_map
                    };
                    replace_link_annots(doc, pid, &o.links, 0.0, 0.0, Some(map));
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
            links: vec![],
            inline_colors: vec![],
            glyphs: vec![0],
            lines,
            bbox: [100.0, 690.0, 300.0, 710.0],
            size: 10.0,
            color: Color::Rgb(0.0, 0.0, 1.0),
            bold: false,
            italic: false,
            sans: false,
            indent: 0.0,
            hanging_indent: 0.0,
            align: crate::paragraph::Align::Left,
            center_x: 200.0,
            max_right: 300.0,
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
                links: vec![],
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

    #[test]
    fn make_dual_side_by_side_preserves_and_remaps_links() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into()],
                "Count" => 2,
            }),
        );
        let cat_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", cat_id);

        let uri_link = PageLink {
            rect: [10.0, 20.0, 80.0, 32.0],
            target: LinkTarget::Uri("https://example.com".into()),
        };
        let goto_link = PageLink {
            rect: [10.0, 50.0, 90.0, 62.0],
            target: LinkTarget::GoTo {
                page_id: p2,
                left: Some(15.0),
                top: Some(250.0),
            },
        };
        let mut originals = BTreeMap::new();
        originals.insert(
            p1,
            Original {
                page_id: p1,
                content: vec![],
                resources: Dictionary::new(),
                crop: [0.0, 10.0, 200.0, 300.0],
                media: [0.0, 0.0, 200.0, 300.0],
                rotate: 0,
                links: vec![uri_link.clone(), goto_link.clone()],
            },
        );
        originals.insert(
            p2,
            Original {
                page_id: p2,
                content: vec![],
                resources: Dictionary::new(),
                crop: [0.0, 10.0, 200.0, 300.0],
                media: [0.0, 0.0, 200.0, 300.0],
                rotate: 0,
                links: vec![],
            },
        );
        let mut translated = HashMap::new();
        translated.insert(
            p1,
            TranslatedPage {
                content: vec![],
                resources: Dictionary::new(),
                links: vec![uri_link, goto_link],
            },
        );
        translated.insert(
            p2,
            TranslatedPage {
                content: vec![],
                resources: Dictionary::new(),
                links: vec![],
            },
        );

        make_dual(
            &mut doc,
            &[p1, p2],
            &originals,
            &translated,
            DualMode::SideBySide,
            false,
        );

        let new_pages: Vec<ObjectId> = doc.get_pages().values().copied().collect();
        assert_eq!(new_pages.len(), 2);
        let new_p1 = new_pages[0];
        let new_p2 = new_pages[1];
        assert_ne!(new_p1, p1);
        assert_ne!(new_p2, p2);

        let extracted = extract_links(&doc, new_p1, &HashMap::new());
        // 左半（原文）2 个 + 右半（译文）2 个
        assert_eq!(extracted.len(), 4);
        // 左侧 URI 坐标平移 (0, -10)，右侧 URI 坐标平移 (200, -10)
        assert_eq!(extracted[0].rect, [10.0, 10.0, 80.0, 22.0]);
        assert_eq!(extracted[2].rect, [210.0, 10.0, 280.0, 22.0]);
        // 内部跳转已重定向到 new_p2，且目标 top 也扣除 crop[1]
        assert!(matches!(
            extracted[1].target,
            LinkTarget::GoTo {
                page_id,
                left: None,
                top: Some(t),
            } if page_id == new_p2 && (t - 240.0).abs() < 0.01
        ));
        assert!(matches!(
            extracted[3].target,
            LinkTarget::GoTo {
                page_id,
                left: None,
                top: Some(t),
            } if page_id == new_p2 && (t - 240.0).abs() < 0.01
        ));
    }
}
