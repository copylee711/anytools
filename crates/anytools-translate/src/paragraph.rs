//! 段落构建：字形 → 版面区域 → 行 → 段落，识别行内公式并用占位符 `{vN}` 保护。
//!
//! 公式判定（逐级扩展）：
//! 1. 字形级：数学 / 符号字体、落在“行内公式”区域、数学符号与希腊字母、明显的上下标。
//! 2. 词级：一个“词”（无间隙的连续字形）里公式字形占多数，整个词按公式处理；
//!    夹在两个公式词之间的纯运算符词也并入公式。
//! 3. 同一行里相邻的公式词合并为一个公式片段，译文中以一个占位符出现。

use std::collections::HashMap;

use crate::content::{Color, Glyph, PageGlyphs};
use crate::layout::{Kind, Region};

/// 一个公式片段：原样保留的字形，译文排版时整体搬动。
#[derive(Debug, Clone)]
pub struct Formula {
    /// 在页面字形表中的序号。
    pub glyphs: Vec<usize>,
    pub bbox: [f32; 4],
    /// 所在行的基线（用于搬动时保持与正文基线的相对位置）。
    pub baseline: f32,
}

/// 原文中的一行（排版时参考行距与缩进）。
#[derive(Debug, Clone)]
pub struct Line {
    pub baseline: f32,
    pub x0: f32,
    pub x1: f32,
    pub size: f32,
}

/// 一个待翻译段落。
#[derive(Debug, Clone)]
pub struct Paragraph {
    pub page: usize,
    pub kind: Kind,
    /// 原文（公式处为 `{vN}`）。
    pub text: String,
    pub formulas: Vec<Formula>,
    /// 要从页面删除的字形（正文 + 公式；公式会在新位置重画）。
    pub glyphs: Vec<usize>,
    pub lines: Vec<Line>,
    /// 原文占用的区域 `[x0, y0, x1, y1]`。
    pub bbox: [f32; 4],
    /// 正文字号（中位数）。
    pub size: f32,
    pub color: Color,
    pub bold: bool,
    /// 首行缩进（相对段落左边）。
    pub indent: f32,
    /// 排版时允许向下延伸到的 y（不压到下方其他内容）。
    pub floor: f32,
    /// 扫描页：原文在图像里删不掉，先用该颜色（RGB，采样自原图背景）盖住再写译文。
    pub cover: Option<[f32; 3]>,
}

/// 构建选项。
pub struct BuildOptions<'a> {
    pub translatable: &'a dyn Fn(Kind) -> bool,
    /// 目标语言为中日韩时，原文已是中日韩文字的段落跳过。
    pub target_cjk: bool,
}

const MATH_CHARS: &str = "=≠≈≡≤≥<>±∓×÷·∑∏∫∮∂∇∞∝∈∉∋⊂⊃⊆⊇∪∩∧∨¬∀∃∅→←↔⇒⇐⇔↦√∠⊥∥∼≃≅′″‴^_|‖⟨⟩⌊⌋⌈⌉⊕⊗⊙∘";

fn is_greek(c: char) -> bool {
    ('\u{0391}'..='\u{03C9}').contains(&c) || ('\u{03D0}'..='\u{03F5}').contains(&c)
}

fn is_cjk(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
        || ('\u{3400}'..='\u{4DBF}').contains(&c)
        || ('\u{3040}'..='\u{30FF}').contains(&c)
        || ('\u{AC00}'..='\u{D7AF}').contains(&c)
}

/// 连字展开（ﬁ → fi 等），便于翻译。
pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'ﬀ' => out.push_str("ff"),
            'ﬁ' => out.push_str("fi"),
            'ﬂ' => out.push_str("fl"),
            'ﬃ' => out.push_str("ffi"),
            'ﬄ' => out.push_str("ffl"),
            'ﬅ' | 'ﬆ' => out.push_str("st"),
            '\u{00a0}' => out.push(' '),
            '\u{00ad}' => {}
            _ => out.push(c),
        }
    }
    out
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

/// 字形所属区域：保护区域优先，其次面积小的。
fn assign(g: &Glyph, regions: &[Region]) -> Option<usize> {
    let (cx, cy) = g.center();
    let pad = (g.size * 0.15).min(2.0);
    regions
        .iter()
        .enumerate()
        .filter(|(_, r)| r.kind != Kind::InlineFormula && r.contains(cx, cy, pad))
        .min_by(|(_, a), (_, b)| {
            b.kind
                .protected()
                .cmp(&a.kind.protected())
                .then(a.area().total_cmp(&b.area()))
        })
        .map(|(i, _)| i)
}

/// 构建一页的段落。`page` 为 0 起始页序号。
pub fn build(
    page: usize,
    pg: &PageGlyphs,
    regions: &[Region],
    opts: &BuildOptions,
) -> Vec<Paragraph> {
    let inline_formula: Vec<&Region> = regions
        .iter()
        .filter(|r| r.kind == Kind::InlineFormula)
        .collect();
    // 区域 → 字形序号（内容流顺序）
    let mut by_region: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, g) in pg.glyphs.iter().enumerate() {
        if g.in_form || g.invisible || !g.upright || g.size < 1.0 {
            continue;
        }
        if let Some(r) = assign(g, regions) {
            by_region.entry(r).or_default().push(i);
        }
    }
    let mut order: Vec<usize> = by_region.keys().copied().collect();
    order.sort_by_key(|&r| regions[r].order);
    let mut out = vec![];
    for r in order {
        let region = &regions[r];
        if !(opts.translatable)(region.kind) {
            continue;
        }
        let ids = &by_region[&r];
        for mut p in region_paragraphs(page, pg, region, ids, &inline_formula) {
            if keep(&p, opts) {
                p.floor = region.bbox[1];
                out.push(p);
            }
        }
    }
    set_floors(&mut out, pg, regions);
    out
}

/// 段落可向下延伸到：所在区域底部与下方最近的其他内容（同一水平范围内）之间的较低者。
fn set_floors(paras: &mut [Paragraph], pg: &PageGlyphs, regions: &[Region]) {
    let others: Vec<[f32; 4]> = regions
        .iter()
        .filter(|r| r.kind != Kind::InlineFormula)
        .map(|r| r.bbox)
        .collect();
    let snapshot: Vec<[f32; 4]> = paras.iter().map(|p| p.bbox).collect();
    for (i, p) in paras.iter_mut().enumerate() {
        let mut floor = p.bbox[1] - p.size * 0.6; // 默认最多再延伸约半行
        let overlaps_x = |b: &[f32; 4]| b[0] < p.bbox[2] - 1.0 && b[2] > p.bbox[0] + 1.0;
        let mut nearest_below = f32::MIN;
        for (j, b) in snapshot.iter().enumerate() {
            if j != i && overlaps_x(b) && b[3] <= p.bbox[1] + 0.5 {
                nearest_below = nearest_below.max(b[3]);
            }
        }
        for b in &others {
            if overlaps_x(b) && b[3] <= p.bbox[1] + 0.5 && !(b[1] <= p.bbox[1] && b[3] >= p.bbox[3])
            {
                nearest_below = nearest_below.max(b[3]);
            }
        }
        // 字形级兜底：段落下方最近的非本段字形
        let own: std::collections::HashSet<usize> = p.glyphs.iter().copied().collect();
        for (k, g) in pg.glyphs.iter().enumerate() {
            if !own.contains(&k)
                && !g.invisible
                && overlaps_x(&g.bbox)
                && g.bbox[3] <= p.bbox[1] + 0.5
                && g.bbox[3] > p.bbox[1] - p.size * 6.0
            {
                nearest_below = nearest_below.max(g.bbox[3]);
            }
        }
        if nearest_below > f32::MIN {
            floor = floor.max(nearest_below + p.size * 0.25).min(p.bbox[1]);
        }
        if p.floor < p.bbox[1] && p.floor > floor {
            floor = p.floor.max(floor);
        }
        p.floor = floor;
    }
}

fn keep(p: &Paragraph, opts: &BuildOptions) -> bool {
    let plain: String = strip_placeholders(&p.text);
    let letters = plain.chars().filter(|c| c.is_alphabetic()).count();
    if letters < 2 {
        return false;
    }
    if opts.target_cjk {
        let cjk = plain.chars().filter(|c| is_cjk(*c)).count();
        if cjk * 2 > letters {
            return false;
        }
    }
    // 几乎全是公式的“段落”不翻译
    let formula_chars: usize = p.formulas.iter().map(|f| f.glyphs.len()).sum();
    if formula_chars > 0 && letters * 3 < formula_chars {
        return false;
    }
    // 无法解码的字形太多：不可靠，保留原文
    plain.chars().filter(|&c| c == '\u{fffd}').count() * 4 <= letters
}

/// 去掉占位符后的文字。
pub fn strip_placeholders(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("{v") {
        out.push_str(&rest[..i]);
        match rest[i..].find('}') {
            Some(j) if rest[i + 2..i + j].chars().all(|c| c.is_ascii_digit()) => {
                rest = &rest[i + j + 1..]
            }
            _ => {
                out.push_str("{v");
                rest = &rest[i + 2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// 字形级公式判定。
fn glyph_is_formula(g: &Glyph, pg: &PageGlyphs, inline: &[&Region], base: f32, size: f32) -> bool {
    let font = &pg.fonts[g.font];
    if font.math {
        return true;
    }
    let (cx, cy) = g.center();
    if inline.iter().any(|r| r.contains(cx, cy, 0.5)) {
        return true;
    }
    let c = g.text.chars().next().unwrap_or(' ');
    if is_greek(c) || MATH_CHARS.contains(c) {
        return true;
    }
    // 上下标：字号明显更小，且基线偏离本行
    g.size < size * 0.85 && (g.trm[5] - base).abs() > size * 0.18
}

struct RawLine {
    baseline: f32,
    glyphs: Vec<usize>,
}

/// 把区域内的字形聚成行：主字号字形按基线聚类，上下标挂到最近的行。
fn lines_of(pg: &PageGlyphs, ids: &[usize], size: f32) -> Vec<RawLine> {
    let mut main: Vec<usize> = ids
        .iter()
        .copied()
        .filter(|&i| pg.glyphs[i].size >= size * 0.8)
        .collect();
    main.sort_by(|&a, &b| pg.glyphs[b].trm[5].total_cmp(&pg.glyphs[a].trm[5]));
    let mut lines: Vec<RawLine> = vec![];
    for i in main {
        let y = pg.glyphs[i].trm[5];
        match lines.last_mut() {
            Some(l) if (l.baseline - y).abs() <= size * 0.45 => l.glyphs.push(i),
            _ => lines.push(RawLine {
                baseline: y,
                glyphs: vec![i],
            }),
        }
    }
    // 基线取众数附近的中位数
    for l in &mut lines {
        l.baseline = median(l.glyphs.iter().map(|&i| pg.glyphs[i].trm[5]).collect());
    }
    for &i in ids {
        let g = &pg.glyphs[i];
        if g.size >= size * 0.8 {
            continue;
        }
        let y = g.trm[5];
        match lines
            .iter_mut()
            .min_by(|a, b| (a.baseline - y).abs().total_cmp(&(b.baseline - y).abs()))
        {
            Some(l) if (l.baseline - y).abs() <= size * 0.9 => l.glyphs.push(i),
            _ => lines.push(RawLine {
                baseline: y,
                glyphs: vec![i],
            }),
        }
    }
    lines.sort_by(|a, b| b.baseline.total_cmp(&a.baseline));
    for l in &mut lines {
        l.glyphs.sort_by(|&a, &b| {
            pg.glyphs[a].bbox[0]
                .total_cmp(&pg.glyphs[b].bbox[0])
                .then(a.cmp(&b))
        });
    }
    lines
}

/// 词：行内无明显间隙的连续字形。
struct Word {
    glyphs: Vec<usize>,
    formula: bool,
    /// 与前一个词之间有空格。
    space_before: bool,
}

fn words_of(pg: &PageGlyphs, line: &RawLine, size: f32, inline: &[&Region]) -> Vec<Word> {
    let mut words: Vec<Word> = vec![];
    let mut prev_x1: Option<f32> = None;
    let mut pending_space = false;
    for &i in &line.glyphs {
        let g = &pg.glyphs[i];
        if g.is_space() {
            pending_space = true;
            prev_x1 = Some(g.bbox[2]);
            continue;
        }
        let gap = prev_x1.map(|x| g.bbox[0] - x).unwrap_or(0.0);
        let new_word = words.is_empty() || pending_space || gap > size * 0.11;
        if new_word {
            words.push(Word {
                glyphs: vec![i],
                formula: false,
                space_before: !words.is_empty() && (pending_space || gap > size * 0.11),
            });
        } else if let Some(w) = words.last_mut() {
            w.glyphs.push(i);
        }
        pending_space = false;
        prev_x1 = Some(prev_x1.map_or(g.bbox[2], |x| x.max(g.bbox[2])));
    }
    for w in &mut words {
        let n = w.glyphs.len();
        let f = w
            .glyphs
            .iter()
            .filter(|&&i| glyph_is_formula(&pg.glyphs[i], pg, inline, line.baseline, size))
            .count();
        let letters: usize = w
            .glyphs
            .iter()
            .map(|&i| {
                pg.glyphs[i]
                    .text
                    .chars()
                    .filter(|c| c.is_alphabetic())
                    .count()
            })
            .sum();
        // 词内多数是公式字形，或者含公式字形且字母很少（如 “x2”、“(9)”）
        w.formula = f * 2 >= n || (f > 0 && letters <= 2);
    }
    // 紧挨公式词、字母很少且带括号或运算符的短词（如 “{h(x,” 后接 “Θ)}”）并入公式
    for _ in 0..2 {
        for k in 0..words.len() {
            if words[k].formula {
                continue;
            }
            let next_to = (k > 0 && words[k - 1].formula && !words[k].space_before)
                || (k + 1 < words.len() && words[k + 1].formula && !words[k + 1].space_before);
            if !next_to {
                continue;
            }
            let text: String = words[k]
                .glyphs
                .iter()
                .map(|&i| pg.glyphs[i].text.as_str())
                .collect();
            let letters = text.chars().filter(|c| c.is_alphabetic()).count();
            if letters <= 2 && text.chars().any(|c| "(){}[]=+-<>|/^_∗*".contains(c)) {
                words[k].formula = true;
            }
        }
    }
    // 两个公式词之间的纯运算符 / 数字词并入公式
    for k in 1..words.len().saturating_sub(1) {
        if !words[k].formula && words[k - 1].formula && words[k + 1].formula {
            let only_ops = words[k].glyphs.iter().all(|&i| {
                pg.glyphs[i]
                    .text
                    .chars()
                    .all(|c| !c.is_alphabetic() || c.is_ascii_digit())
            });
            if only_ops {
                words[k].formula = true;
            }
        }
    }
    words
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn region_paragraphs(
    page: usize,
    pg: &PageGlyphs,
    region: &Region,
    ids: &[usize],
    inline: &[&Region],
) -> Vec<Paragraph> {
    let size = median(ids.iter().map(|&i| pg.glyphs[i].size).collect());
    if size <= 0.0 {
        return vec![];
    }
    let lines = lines_of(pg, ids, size);
    if lines.is_empty() {
        return vec![];
    }
    // 行距：相邻行基线差的中位数
    let pitch = median(
        lines
            .windows(2)
            .map(|w| w[0].baseline - w[1].baseline)
            .collect::<Vec<_>>(),
    );
    let pitch = if pitch > size * 0.8 {
        pitch
    } else {
        size * 1.2
    };
    let left = lines
        .iter()
        .filter_map(|l| l.glyphs.first().map(|&i| pg.glyphs[i].bbox[0]))
        .fold(f32::MAX, f32::min);
    let right = lines
        .iter()
        .filter_map(|l| {
            l.glyphs
                .iter()
                .map(|&i| pg.glyphs[i].bbox[2])
                .reduce(f32::max)
        })
        .fold(f32::MIN, f32::max);

    // 按空行、首行缩进切段
    let mut groups: Vec<Vec<&RawLine>> = vec![];
    for (k, l) in lines.iter().enumerate() {
        let x0 = l
            .glyphs
            .first()
            .map(|&i| pg.glyphs[i].bbox[0])
            .unwrap_or(left);
        let start_new = match k {
            0 => true,
            _ => {
                let prev = &lines[k - 1];
                let gap = prev.baseline - l.baseline;
                let prev_x1 = prev
                    .glyphs
                    .iter()
                    .map(|&i| pg.glyphs[i].bbox[2])
                    .fold(f32::MIN, f32::max);
                let indented = x0 > left + size * 0.8 && (x0 - left) < size * 4.0;
                let prev_short = prev_x1 < right - size * 2.0;
                gap > pitch * 1.6
                    || (indented && prev_short)
                    || (indented && region.kind != Kind::Reference && gap > pitch * 1.15)
            }
        };
        if start_new {
            groups.push(vec![l]);
        } else if let Some(g) = groups.last_mut() {
            g.push(l);
        }
    }

    let mut out = vec![];
    for group in groups {
        let mut text = String::new();
        let mut formulas: Vec<Formula> = vec![];
        let mut glyphs = vec![];
        let mut out_lines = vec![];
        let mut bbox = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let mut colors: HashMap<String, (usize, Color)> = HashMap::new();
        let mut bold = 0usize;
        let mut total = 0usize;
        for (li, l) in group.iter().enumerate() {
            let words = words_of(pg, l, size, inline);
            if words.is_empty() {
                continue;
            }
            let lx0 = words[0]
                .glyphs
                .first()
                .map(|&i| pg.glyphs[i].bbox[0])
                .unwrap_or(left);
            let lx1 = words
                .iter()
                .flat_map(|w| w.glyphs.iter())
                .map(|&i| pg.glyphs[i].bbox[2])
                .fold(f32::MIN, f32::max);
            out_lines.push(Line {
                baseline: l.baseline,
                x0: lx0,
                x1: lx1,
                size,
            });
            // 行与行之间：连字符断词则拼回，否则加空格
            if li > 0 && !text.is_empty() {
                let first_lower = words[0]
                    .glyphs
                    .first()
                    .and_then(|&i| pg.glyphs[i].text.chars().next())
                    .is_some_and(char::is_lowercase);
                if text.ends_with('-') && first_lower && !text.ends_with("--") {
                    text.pop();
                } else if !text.ends_with(' ') {
                    text.push(' ');
                }
            }
            let mut wi = 0;
            while wi < words.len() {
                let w = &words[wi];
                if w.space_before && !text.is_empty() && !text.ends_with(' ') {
                    text.push(' ');
                }
                if w.formula {
                    // 合并相邻的公式词
                    let mut span: Vec<usize> = w.glyphs.clone();
                    let mut wj = wi + 1;
                    while wj < words.len() && words[wj].formula {
                        span.extend(&words[wj].glyphs);
                        wj += 1;
                    }
                    // 公式末尾的普通标点（非数学字体的 , . ; :）拆出来作为正文，
                    // 交给模型转成目标语言的标点，避免“x,，”这样的重复
                    let mut tail = String::new();
                    while let Some(&last) = span.last() {
                        let g = &pg.glyphs[last];
                        if span.len() > 1
                            && !pg.fonts[g.font].math
                            && matches!(g.text.as_str(), "," | "." | ";" | ":")
                        {
                            tail.insert_str(0, &g.text);
                            glyphs.push(last);
                            span.pop();
                        } else {
                            break;
                        }
                    }
                    let fb = span
                        .iter()
                        .map(|&i| pg.glyphs[i].bbox)
                        .reduce(union)
                        .unwrap_or(bbox);
                    let n = formulas.len();
                    text.push_str(&format!("{{v{n}}}"));
                    glyphs.extend(&span);
                    bbox = union(bbox, fb);
                    formulas.push(Formula {
                        glyphs: span,
                        bbox: fb,
                        baseline: l.baseline,
                    });
                    text.push_str(&tail);
                    wi = wj;
                    continue;
                }
                for &i in &w.glyphs {
                    let g = &pg.glyphs[i];
                    text.push_str(&g.text);
                    glyphs.push(i);
                    bbox = union(bbox, g.bbox);
                    total += 1;
                    if pg.fonts[g.font].bold {
                        bold += 1;
                    }
                    let key = format!("{:?}", g.color);
                    colors.entry(key).or_insert((0, g.color.clone())).0 += 1;
                }
                wi += 1;
            }
            // 行内的空格字形也要删掉
            for &i in &l.glyphs {
                if pg.glyphs[i].is_space() {
                    glyphs.push(i);
                }
            }
        }
        if out_lines.is_empty() || bbox[0] == f32::MAX {
            continue;
        }
        let color = colors
            .into_values()
            .max_by_key(|(n, _)| *n)
            .map(|(_, c)| c)
            .unwrap_or_default();
        let indent = (out_lines[0].x0 - left).max(0.0);
        out.push(Paragraph {
            page,
            kind: region.kind,
            text: normalize(text.trim()),
            formulas,
            glyphs,
            lines: out_lines,
            bbox: [bbox[0].min(left), bbox[1], bbox[2].max(right), bbox[3]],
            size,
            color,
            bold: total > 0 && bold * 2 > total,
            indent: if indent < size * 6.0 { indent } else { 0.0 },
            floor: bbox[1],
            cover: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_placeholders_and_normalizes() {
        assert_eq!(
            strip_placeholders("let {v0} be {v12} and {x}"),
            "let  be  and {x}"
        );
        assert_eq!(normalize("deﬁne ﬂow"), "define flow");
    }
}
