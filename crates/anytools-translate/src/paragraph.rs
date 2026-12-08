//! 段落构建：字形 → 版面区域 → 行 → 段落，识别行内公式并用占位符 `{vN}` 保护。
//!
//! 公式判定（逐级扩展）：
//! 1. 字形级：数学 / 符号字体、落在“行内公式”区域、数学符号与希腊字母、明显的上下标。
//! 2. 词级：一个“词”（无间隙的连续字形）里公式字形占多数，整个词按公式处理；
//!    夹在两个公式词之间的纯运算符词也并入公式。
//! 3. 同一行里相邻的公式词合并为一个公式片段，译文中以一个占位符出现。

use std::collections::{HashMap, HashSet};

use crate::content::{Color, Glyph, LinkTarget, PageGlyphs, PageLink, Rule};
use crate::layout::{Kind, Region};

/// 段落中的一个超链接片段（整段链接或行内 `<aN>...</aN>` 链接）。
#[derive(Debug, Clone)]
pub struct LinkSpan {
    pub target: LinkTarget,
    /// 原文链接文字颜色（通常为蓝色）。
    pub color: Color,
    pub bold: bool,
    pub italic: bool,
    pub underlined: bool,
    /// 对应原页 `pg.links` 的下标（重排后用新坐标替换这些旧注释）。
    pub orig_indices: Vec<usize>,
    /// 原文链接文字（模型偶发漏掉标签时的精确子串兜底匹配）。
    pub orig_text: String,
    /// 是否覆盖整段（整段链接不给模型发送 `<a0>` 标签）。
    pub whole_para: bool,
}

/// 段落水平对齐方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
}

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
    /// 原文（公式处为 `{vN}`，行内超链接以 `<aN>...</aN>` 标记，行内样式以 `<b>`/`<i>`/`<u>`/`<cN>` 标记）。
    pub text: String,
    pub formulas: Vec<Formula>,
    /// 段落中的超链接（整段链接或行内 `<aN>...</aN>` 链接）。
    pub links: Vec<LinkSpan>,
    /// 段落中与主色不同的行内彩色表（对应文本中的 `<c0>...</c0>` 等）。
    pub inline_colors: Vec<Color>,
    /// 要从页面删除的字形（正文 + 公式；公式会在新位置重画）。
    pub glyphs: Vec<usize>,
    pub lines: Vec<Line>,
    /// 原文占用的区域 `[x0, y0, x1, y1]`。
    pub bbox: [f32; 4],
    /// 正文字号（中位数）。
    pub size: f32,
    pub color: Color,
    pub bold: bool,
    pub italic: bool,
    /// 原段落主要为无衬线字体（`auto` 字体模式下自动匹配黑体/雅黑）。
    pub sans: bool,
    /// 首行缩进（相对段落左边 `bbox[0]`）。
    pub indent: f32,
    /// 悬挂缩进：第 2 行及以后相对 `bbox[0]` 的右移量（如编号列表 `1. ...` 的续行）。
    pub hanging_indent: f32,
    /// 水平对齐方式。
    pub align: Align,
    /// 居中对齐时的水平中心坐标。
    pub center_x: f32,
    /// 排版时允许向右延伸到的 x（单行标题、目录项与短列表项可利用右侧空白，避免被迫缩小字号）。
    pub max_right: f32,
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
    /// 页面裁剪框 `[x0, y0, x1, y1]`（用于判断居中对齐与右侧可扩展边界）。
    pub page_box: [f32; 4],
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

/// 颜色的近似 RGB，用于判断相邻行颜色是否发生突变（如黑字与红字/蓝字）。
pub fn color_rgb(c: &Color) -> [f32; 3] {
    match *c {
        Color::Gray(g) => [g, g, g],
        Color::Rgb(r, g, b) => [r, g, b],
        Color::Cmyk(c, m, y, k) => [
            (1.0 - c) * (1.0 - k),
            (1.0 - m) * (1.0 - k),
            (1.0 - y) * (1.0 - k),
        ],
        Color::Other(_) => [0.0, 0.0, 0.0],
    }
}

pub fn color_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    (dr * dr + dg * dg + db * db).sqrt()
}

/// 判断一行非空文字开头是否为明显的列表项/章节编号（`•`、`1. `、`a. `、`A. `、`IV. ` 等）。
fn starts_list_item(s: &str) -> bool {
    let s = s.trim_start();
    let Some(first) = s.chars().next() else {
        return false;
    };
    if matches!(first, '•' | '▪' | '▫' | '◦' | '●' | '○' | '‣' | '⁃') {
        return true;
    }
    // 括号编号：(1) / (a)
    if let Some(rest) = s.strip_prefix('(')
        && let Some((head, tail)) = rest.split_once(')')
        && !head.is_empty()
        && head.len() <= 3
        && (head.chars().all(|c| c.is_ascii_digit())
            || (head.len() == 1 && head.chars().all(|c| c.is_ascii_alphabetic())))
        && tail.starts_with(' ')
    {
        return true;
    }
    // `1. ` / `12) ` / `a. ` / `A. ` / `IV. `
    let mut chars = s.char_indices();
    let mut end = 0usize;
    let mut delim = None;
    for (idx, c) in &mut chars {
        if c == '.' || c == ')' {
            end = idx;
            delim = Some(c);
            break;
        }
        if idx >= 4 {
            return false;
        }
    }
    let Some(d) = delim else {
        return false;
    };
    let head = &s[..end];
    let after = &s[end + d.len_utf8()..];
    if head.is_empty() || !after.starts_with(' ') {
        return false;
    }
    if head.len() <= 3 && head.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    if head.len() == 1 && head.chars().all(|c| c.is_ascii_alphabetic()) {
        return true;
    }
    // 罗马数字标题：I. / II. / III. / IV. / ... / X.
    d == '.' && (1..=4).contains(&head.len()) && head.chars().all(|c| matches!(c, 'I' | 'V' | 'X'))
}

/// 推算页面正文的左右边界 `[content_x0, content_x1]`。
fn page_content_x(pg: &PageGlyphs, page_box: [f32; 4]) -> (f32, f32) {
    let mut xs0 = f32::MAX;
    let mut xs1 = f32::MIN;
    for g in &pg.glyphs {
        if !g.in_form && !g.invisible && g.upright && !g.is_space() && g.size >= 1.0 {
            xs0 = xs0.min(g.bbox[0]);
            xs1 = xs1.max(g.bbox[2]);
        }
    }
    if xs0 < xs1 {
        (xs0.max(page_box[0]), xs1.min(page_box[2]))
    } else {
        let w = (page_box[2] - page_box[0]).max(100.0);
        (page_box[0] + w * 0.08, page_box[2] - w * 0.08)
    }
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
    let content_x = page_content_x(pg, opts.page_box);
    // 先按版面框分配每个字形
    let mut assigned: Vec<Option<usize>> = vec![None; pg.glyphs.len()];
    for (i, g) in pg.glyphs.iter().enumerate() {
        if g.in_form || g.invisible || !g.upright || g.size < 1.0 {
            continue;
        }
        assigned[i] = assign(g, regions);
    }
    // 同行残字吸收：版面框边缘偶尔略窄 2–5pt，会把行尾两三个字母漏在框外（如残留 "te."）。
    // 将同一基线上紧邻已分配可译字形的未分配字形拉入同一区域（避开受保护区域）。
    let is_translatable_region = |r: usize| (opts.translatable)(regions[r].kind);
    let in_protected = |g: &Glyph| {
        let (cx, cy) = g.center();
        regions.iter().any(|r| {
            (r.kind.protected() || (r.kind == Kind::Table && !(opts.translatable)(Kind::Table)))
                && r.contains(cx, cy, 1.0)
        })
    };
    for _ in 0..8 {
        let mut newly: Vec<(usize, usize)> = vec![];
        for (i, g) in pg.glyphs.iter().enumerate() {
            if assigned[i].is_some()
                || g.in_form
                || g.invisible
                || !g.upright
                || g.size < 1.0
                || in_protected(g)
            {
                continue;
            }
            let mut best: Option<(f32, usize)> = None;
            for (j, h) in pg.glyphs.iter().enumerate() {
                let Some(r) = assigned[j] else { continue };
                if !is_translatable_region(r) || h.is_space() {
                    continue;
                }
                let sz = g.size.max(h.size);
                if (g.trm[5] - h.trm[5]).abs() > sz * 0.35 {
                    continue;
                }
                if (g.size - h.size).abs() > sz * 0.25 {
                    continue;
                }
                let gap = (g.bbox[0] - h.bbox[2]).max(h.bbox[0] - g.bbox[2]);
                if gap <= sz * 1.6 && best.is_none_or(|(d, _)| gap < d) {
                    best = Some((gap, r));
                }
            }
            if let Some((_, r)) = best {
                newly.push((i, r));
            }
        }
        if newly.is_empty() {
            break;
        }
        for (i, r) in newly {
            assigned[i] = Some(r);
        }
    }
    // 区域 → 字形序号（内容流顺序）
    let mut by_region: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, r) in assigned.into_iter().enumerate() {
        if let Some(r) = r {
            by_region.entry(r).or_default().push(i);
        }
    }
    let mut order: Vec<usize> = by_region.keys().copied().collect();
    order.sort_by_key(|&r| regions[r].order);
    struct RegionEdge {
        size: f32,
        first_base: f32,
        last_base: f32,
        x0: f32,
        x1: f32,
        first_rgb: [f32; 3],
        last_rgb: [f32; 3],
        first_ch: char,
        last_ch: char,
        first_prefix: String,
    }

    fn region_edge(pg: &PageGlyphs, ids: &[usize]) -> Option<RegionEdge> {
        let sizes: Vec<f32> = ids
            .iter()
            .copied()
            .filter(|&i| !pg.glyphs[i].is_space())
            .map(|i| pg.glyphs[i].size)
            .collect();
        let size = median(sizes);
        if size <= 0.0 {
            return None;
        }
        let lines = lines_of(pg, ids, size);
        let first = lines.first()?;
        let last = lines.last()?;
        struct LineEdge {
            x0: f32,
            x1: f32,
            first_rgb: [f32; 3],
            last_rgb: [f32; 3],
            first_ch: char,
            last_ch: char,
            prefix: String,
        }
        let line_info = |l: &RawLine| -> Option<LineEdge> {
            let mut x0 = f32::MAX;
            let mut x1 = f32::MIN;
            let mut first_rgb = [0.0; 3];
            let mut last_rgb = [0.0; 3];
            let mut first_ch = None;
            let mut last_ch = ' ';
            let mut prefix = String::new();
            for &i in &l.glyphs {
                let g = &pg.glyphs[i];
                if g.is_space() {
                    if !prefix.is_empty() && prefix.len() < 16 && !prefix.ends_with(' ') {
                        prefix.push(' ');
                    }
                    continue;
                }
                let rgb = color_rgb(&g.color);
                if first_ch.is_none() {
                    first_ch = g.text.chars().next();
                    first_rgb = rgb;
                }
                last_rgb = rgb;
                if let Some(c) = g.text.chars().last() {
                    last_ch = c;
                }
                if prefix.len() < 16 {
                    prefix.push_str(&g.text);
                }
                x0 = x0.min(g.bbox[0]);
                x1 = x1.max(g.bbox[2]);
            }
            Some(LineEdge {
                x0,
                x1,
                first_rgb,
                last_rgb,
                first_ch: first_ch?,
                last_ch,
                prefix,
            })
        };
        let fe = line_info(first)?;
        let le = line_info(last)?;
        Some(RegionEdge {
            size,
            first_base: first.baseline,
            last_base: last.baseline,
            x0: fe.x0.min(le.x0),
            x1: fe.x1.max(le.x1),
            first_rgb: fe.first_rgb,
            last_rgb: le.last_rgb,
            first_ch: fe.first_ch,
            last_ch: le.last_ch,
            first_prefix: fe.prefix,
        })
    }

    /// 判断紧邻的下一版面区域是否为上一区域未完句子的折行延续（用于修正版面模型把完整句子误切为多框，如居中提示框）。
    fn should_merge_continuation(
        pg: &PageGlyphs,
        prev_region: &Region,
        prev_ids: &[usize],
        curr_region: &Region,
        curr_ids: &[usize],
    ) -> bool {
        let ok_kind = |k: Kind| {
            matches!(
                k,
                Kind::Text | Kind::Title | Kind::DocTitle | Kind::Caption | Kind::Abstract
            )
        };
        if !ok_kind(prev_region.kind) || !ok_kind(curr_region.kind) {
            return false;
        }
        let (Some(p), Some(c)) = (region_edge(pg, prev_ids), region_edge(pg, curr_ids)) else {
            return false;
        };
        let sz = p.size.max(c.size);
        let dy = p.last_base - c.first_base;
        if dy < sz * 0.8 || dy > sz * 1.75 {
            return false;
        }
        if (p.size - c.size).abs() > sz * 0.12 {
            return false;
        }
        if p.x1 <= c.x0 || c.x1 <= p.x0 {
            return false;
        }
        if color_dist(p.last_rgb, c.first_rgb) > 0.25 {
            return false;
        }
        if matches!(
            p.last_ch,
            '.' | '!' | '?' | ':' | ';' | '。' | '！' | '？' | '：' | '；'
        ) {
            return false;
        }
        c.first_ch.is_ascii_lowercase() && !starts_list_item(&c.first_prefix)
    }

    // 合并被版面模型误拆为多框的连续未完句子
    let mut merged: Vec<(Region, Vec<usize>)> = vec![];
    for r in order {
        let region = &regions[r];
        if !(opts.translatable)(region.kind) {
            continue;
        }
        let ids = by_region[&r].clone();
        if ids.iter().all(|&i| pg.glyphs[i].is_space()) {
            continue;
        }
        if let Some((prev_r, prev_ids)) = merged.last_mut()
            && should_merge_continuation(pg, prev_r, prev_ids, region, &ids)
        {
            prev_r.bbox = union(prev_r.bbox, region.bbox);
            if prev_r.kind == Kind::Text || region.kind == Kind::Text {
                prev_r.kind = Kind::Text;
            }
            prev_ids.extend(ids);
            continue;
        }
        merged.push((region.clone(), ids));
    }
    let mut out = vec![];
    for (region, ids) in &merged {
        for mut p in region_paragraphs(page, pg, region, ids, &inline_formula, content_x) {
            if keep(&p, opts) {
                p.floor = region.bbox[1];
                out.push(p);
            }
        }
    }
    set_bounds(&mut out, pg, regions, content_x);
    out
}

/// 计算每个段落允许向下（`floor`）与向右（`max_right`）延伸的安全边界，不压到其他内容。
fn set_bounds(paras: &mut [Paragraph], pg: &PageGlyphs, regions: &[Region], content_x: (f32, f32)) {
    let others: Vec<[f32; 4]> = regions
        .iter()
        .filter(|r| r.kind != Kind::InlineFormula)
        .map(|r| r.bbox)
        .collect();
    let snapshot: Vec<[f32; 4]> = paras.iter().map(|p| p.bbox).collect();
    for (i, p) in paras.iter_mut().enumerate() {
        let mut floor = p.bbox[1] - p.size * 0.6; // 默认最多再延伸约半行
        let overlaps_x = |b: &[f32; 4]| b[0] < p.bbox[2] - 1.0 && b[2] > p.bbox[0] + 1.0;
        // 纵向重叠需超过 0.35 倍字号，避免紧邻上下行（字框上下伸部轻微重叠 1–2pt）误当成右侧邻居锁死 max_right
        let y_margin = (p.size * 0.35).max(2.0);
        let overlaps_y = |b: &[f32; 4]| b[1] < p.bbox[3] - y_margin && b[3] > p.bbox[1] + y_margin;
        let mut nearest_below = f32::MIN;
        let mut max_right = content_x.1.max(p.bbox[2]);
        for (j, b) in snapshot.iter().enumerate() {
            if j == i {
                continue;
            }
            if overlaps_x(b) && b[3] <= p.bbox[1] + 0.5 {
                nearest_below = nearest_below.max(b[3]);
            }
            if overlaps_y(b) && b[0] >= p.bbox[2] - 1.0 {
                max_right = max_right.min(b[0] - p.size * 1.2);
            }
        }
        for b in &others {
            let contains_self = b[1] <= p.bbox[1] + 1.0
                && b[3] >= p.bbox[3] - 1.0
                && b[0] <= p.bbox[0] + 1.0
                && b[2] >= p.bbox[2] - 1.0;
            if contains_self {
                continue;
            }
            if overlaps_x(b) && b[3] <= p.bbox[1] + 0.5 {
                nearest_below = nearest_below.max(b[3]);
            }
            if overlaps_y(b) && b[0] >= p.bbox[2] - 1.0 {
                max_right = max_right.min(b[0] - p.size * 1.2);
            }
        }
        // 字形级兜底：下方与右侧最近的非本段字形
        let own: HashSet<usize> = p.glyphs.iter().copied().collect();
        for (k, g) in pg.glyphs.iter().enumerate() {
            if own.contains(&k) || g.invisible || g.is_space() {
                continue;
            }
            if overlaps_x(&g.bbox)
                && g.bbox[3] <= p.bbox[1] + 0.5
                && g.bbox[3] > p.bbox[1] - p.size * 6.0
            {
                nearest_below = nearest_below.max(g.bbox[3]);
            }
            if overlaps_y(&g.bbox) && g.bbox[0] >= p.bbox[2] - 1.0 {
                max_right = max_right.min(g.bbox[0] - p.size * 1.2);
            }
        }
        if nearest_below > f32::MIN {
            floor = floor.max(nearest_below + p.size * 0.25).min(p.bbox[1]);
        }
        if p.floor < p.bbox[1] && p.floor > floor {
            floor = p.floor.max(floor);
        }
        p.floor = floor;
        p.max_right = max_right.max(p.bbox[2]);
        if p.align == Align::Center {
            // 居中段落左右对称扩展，不超过页面内容边界与右侧邻居
            let half = (p.center_x - content_x.0)
                .min(p.max_right - p.center_x)
                .max((p.bbox[2] - p.bbox[0]) * 0.5);
            p.max_right = (p.center_x + half).max(p.bbox[2]);
        }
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

/// 去掉公式占位符 `{vN}` 与行内样式/链接标签（`<aN>`、`<b>`、`<i>`、`<u>`、`</cN>` 等）后的纯文字。
pub fn strip_placeholders(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' && i + 2 < b.len() && b[i + 1] == b'v' {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 && j < b.len() && b[j] == b'}' {
                i = j + 1;
                continue;
            }
        }
        if b[i] == b'<'
            && let Some(end) = s[i + 1..].find('>')
        {
            let inner = &s[i + 1..i + 1 + end];
            let body = inner.strip_prefix('/').unwrap_or(inner);
            let is_tag = matches!(body, "b" | "B" | "i" | "I" | "u" | "U")
                || ((body.starts_with('a') || body.starts_with('c'))
                    && body[1..].bytes().all(|c| c.is_ascii_digit())
                    && (inner.starts_with('/') || body.len() >= 2));
            if is_tag {
                i += end + 2;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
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

struct LineMeta {
    x0: f32,
    x1: f32,
    size: f32,
    rgb: [f32; 3],
    first_rgb: [f32; 3],
    last_rgb: [f32; 3],
    bold: bool,
    italic: bool,
    centered: bool,
    prefix: String,
    starts_lower: bool,
    ends_colon: bool,
}

/// 判断字形是否为粗体（字体本身加粗，或 PDF 内容流使用 `2 Tr` / `6 Tr` 描边伪粗体）。
fn glyph_bold(g: &Glyph, pg: &PageGlyphs) -> bool {
    pg.fonts[g.font].bold || matches!(g.render_mode, 2 | 6)
}

/// 判断字形是否为斜体（字体本身斜体，或文本矩阵带水平倾斜的伪斜体）。
fn glyph_italic(g: &Glyph, pg: &PageGlyphs) -> bool {
    pg.fonts[g.font].italic || (g.trm[3] > 0.0 && g.trm[2] > 0.08 * g.trm[3])
}

fn line_meta(pg: &PageGlyphs, l: &RawLine, content_x: (f32, f32)) -> Option<LineMeta> {
    let mut x0 = f32::MAX;
    let mut x1 = f32::MIN;
    let mut sizes = vec![];
    let mut colors: HashMap<String, (usize, [f32; 3])> = HashMap::new();
    let mut first_rgb = [0.0, 0.0, 0.0];
    let mut last_rgb = [0.0, 0.0, 0.0];
    let mut bold = 0usize;
    let mut italic = 0usize;
    let mut total = 0usize;
    let mut prefix = String::new();
    let mut starts_lower = false;
    let mut last_char = ' ';
    for &i in &l.glyphs {
        let g = &pg.glyphs[i];
        if g.is_space() {
            if !prefix.is_empty() && prefix.len() < 16 && !prefix.ends_with(' ') {
                prefix.push(' ');
            }
            continue;
        }
        let rgb = color_rgb(&g.color);
        if total == 0 {
            starts_lower = g.text.chars().next().is_some_and(char::is_lowercase);
            first_rgb = rgb;
        }
        last_rgb = rgb;
        if let Some(c) = g.text.chars().last() {
            last_char = c;
        }
        if prefix.len() < 16 {
            prefix.push_str(&g.text);
        }
        x0 = x0.min(g.bbox[0]);
        x1 = x1.max(g.bbox[2]);
        sizes.push(g.size);
        if glyph_bold(g, pg) {
            bold += 1;
        }
        if glyph_italic(g, pg) {
            italic += 1;
        }
        let key = format!("{:.2},{:.2},{:.2}", rgb[0], rgb[1], rgb[2]);
        colors.entry(key).or_insert((0, rgb)).0 += 1;
        total += 1;
    }
    if total == 0 {
        return None;
    }
    let size = median(sizes);
    let rgb = colors
        .into_values()
        .max_by_key(|(n, _)| *n)
        .map(|(_, c)| c)
        .unwrap_or([0.0, 0.0, 0.0]);
    let content_w = (content_x.1 - content_x.0).max(1.0);
    let page_mid = (content_x.0 + content_x.1) * 0.5;
    let line_mid = (x0 + x1) * 0.5;
    let line_w = (x1 - x0).max(0.0);
    let centered = line_w < content_w * 0.85
        && (line_mid - page_mid).abs() <= size * 2.0
        && x0 > content_x.0 + size * 2.0
        && x1 < content_x.1 - size * 2.0
        && ((x0 - content_x.0) - (content_x.1 - x1)).abs() <= size * 2.5;
    Some(LineMeta {
        x0,
        x1,
        size,
        rgb,
        first_rgb,
        last_rgb,
        bold: bold * 2 > total,
        italic: italic * 2 > total,
        centered,
        prefix,
        starts_lower,
        ends_colon: matches!(last_char, ':' | '：'),
    })
}

/// 判断字形中心是否落在某个原页超链接注释矩形内（重叠时优先面积最小者）。
fn glyph_link(g: &Glyph, links: &[PageLink]) -> Option<usize> {
    if links.is_empty() {
        return None;
    }
    let (cx, cy) = g.center();
    let pad = 1.5;
    links
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            cx >= l.rect[0] - pad
                && cx <= l.rect[2] + pad
                && cy >= l.rect[1] - pad
                && cy <= l.rect[3] + pad
        })
        .min_by(|(_, a), (_, b)| {
            let aa = (a.rect[2] - a.rect[0]).max(0.0) * (a.rect[3] - a.rect[1]).max(0.0);
            let ab = (b.rect[2] - b.rect[0]).max(0.0) * (b.rect[3] - b.rect[1]).max(0.0);
            aa.total_cmp(&ab)
        })
        .map(|(i, _)| i)
}

/// 判断字形下方是否存在属于本行文字的水平下划线细线（排除页宽分隔线）。
fn glyph_has_underline(
    g: &Glyph,
    baseline: f32,
    line_x0: f32,
    line_x1: f32,
    rules: &[Rule],
) -> bool {
    let pad = g.size * 0.65;
    rules.iter().any(|r| {
        let h = r.bbox[3] - r.bbox[1];
        let mid_y = (r.bbox[1] + r.bbox[3]) * 0.5;
        h <= (g.size * 0.25).max(2.2)
            && mid_y >= baseline - g.size * 0.42
            && mid_y <= baseline + g.size * 0.08
            && r.bbox[0] >= line_x0 - pad
            && r.bbox[2] <= line_x1 + pad
            && r.bbox[2] > g.bbox[0]
            && r.bbox[0] < g.bbox[2]
    })
}

struct LinkAcc {
    target: LinkTarget,
    orig_indices: Vec<usize>,
    colors: HashMap<String, (usize, Color)>,
    bold: usize,
    italic: usize,
    underlined: usize,
    total: usize,
    orig_text: String,
}

impl LinkAcc {
    fn finish(self, whole_para: bool) -> LinkSpan {
        let color = self
            .colors
            .into_values()
            .max_by_key(|(n, _)| *n)
            .map(|(_, c)| c)
            .unwrap_or(Color::Rgb(0.0, 0.0, 1.0));
        LinkSpan {
            target: self.target,
            color,
            bold: self.total > 0 && self.bold * 2 > self.total,
            italic: self.total > 0 && self.italic * 2 > self.total,
            underlined: self.total > 0 && self.underlined * 2 >= self.total,
            orig_indices: self.orig_indices,
            orig_text: normalize(self.orig_text.trim()),
            whole_para,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct InlineTag {
    bold: bool,
    italic: bool,
    underline: bool,
    color: Option<usize>,
}

struct WordSeg {
    space_before: bool,
    hyphen_join: bool,
    /// 每个字形对应的段落链接下标（无链接为 `None`）与文字。
    glyphs: Vec<(Option<usize>, String)>,
    bold: bool,
    italic: bool,
    underlined: bool,
    color: Option<Color>,
    has_alnum: bool,
}

enum ParaSeg {
    Formula {
        space_before: bool,
        index: usize,
        tail: String,
    },
    Word(WordSeg),
}

fn close_inline_tags(text: &mut String, open: &mut InlineTag) {
    if let Some(ci) = open.color.take() {
        text.push_str(&format!("</c{ci}>"));
    }
    if open.underline {
        text.push_str("</u>");
        open.underline = false;
    }
    if open.italic {
        text.push_str("</i>");
        open.italic = false;
    }
    if open.bold {
        text.push_str("</b>");
        open.bold = false;
    }
}

fn open_inline_tags(text: &mut String, target: InlineTag, open: &mut InlineTag) {
    if target.bold {
        text.push_str("<b>");
    }
    if target.italic {
        text.push_str("<i>");
    }
    if target.underline {
        text.push_str("<u>");
    }
    if let Some(ci) = target.color {
        text.push_str(&format!("<c{ci}>"));
    }
    *open = target;
}

fn region_paragraphs(
    page: usize,
    pg: &PageGlyphs,
    region: &Region,
    ids: &[usize],
    inline: &[&Region],
    content_x: (f32, f32),
) -> Vec<Paragraph> {
    let non_space_sizes: Vec<f32> = ids
        .iter()
        .copied()
        .filter(|&i| !pg.glyphs[i].is_space())
        .map(|i| pg.glyphs[i].size)
        .collect();
    let size = median(non_space_sizes);
    if size <= 0.0 {
        return vec![];
    }
    let lines = lines_of(pg, ids, size);
    let lines_with_meta: Vec<(&RawLine, LineMeta)> = lines
        .iter()
        .filter_map(|l| line_meta(pg, l, content_x).map(|m| (l, m)))
        .collect();
    if lines_with_meta.is_empty() {
        return vec![];
    }
    // 行距：相邻行基线差的中位数
    let pitch = median(
        lines_with_meta
            .windows(2)
            .map(|w| w[0].0.baseline - w[1].0.baseline)
            .collect::<Vec<_>>(),
    );
    let pitch = if pitch > size * 0.8 {
        pitch
    } else {
        size * 1.2
    };
    let left = lines_with_meta
        .iter()
        .map(|(_, m)| m.x0)
        .fold(f32::MAX, f32::min);
    let right = lines_with_meta
        .iter()
        .map(|(_, m)| m.x1)
        .fold(f32::MIN, f32::max);

    // 按空行、缩进、颜色/字号突变、居中标题行与列表项切段
    let mut groups: Vec<Vec<(&RawLine, &LineMeta)>> = vec![];
    for (k, (l, m)) in lines_with_meta.iter().enumerate() {
        let start_new = match k {
            0 => true,
            _ => {
                let (prev_l, prev_m) = &lines_with_meta[k - 1];
                let gap = prev_l.baseline - l.baseline;
                let prev_short = prev_m.x1 < right - size * 2.0;
                // 仅当本行相对上一行“新增缩进”且非居中/非小写续行时才视为新段首行，避免把悬挂缩进或居中折行误切
                let newly_indented = !m.centered
                    && !m.starts_lower
                    && m.x0 > prev_m.x0 + size * 0.7
                    && (m.x0 - left) < size * 5.0;
                let outdented = m.x0 < prev_m.x0 - size * 0.5;
                // 颜色切段：避免把跨行延续的行内链接（上行末尾与本行开头同色）或满行正文末尾链接误切
                let color_changed = color_dist(prev_m.rgb, m.rgb) > 0.25
                    && color_dist(prev_m.last_rgb, m.first_rgb) > 0.25
                    && !m.starts_lower
                    && (prev_short || prev_m.centered || m.centered || prev_m.ends_colon);
                let size_changed = (prev_m.size - m.size).abs() > prev_m.size.max(m.size) * 0.12;
                // 居中折行若以小写字母开头且样式未变，属于同一句延续（如居中提示框），不拆成逐行段落
                let centered_break = prev_m.centered
                    && m.centered
                    && (prev_m.bold != m.bold
                        || prev_m.italic != m.italic
                        || (!m.starts_lower
                            && ((prev_m.x0 - m.x0).abs() > size * 1.2 || prev_short)));
                let list_break = starts_list_item(&m.prefix)
                    && (outdented || m.x0 <= prev_m.x0 + size * 0.6 || prev_short);
                let style_break = prev_m.x1 < right - size * 6.0
                    && !m.starts_lower
                    && (prev_m.bold != m.bold || prev_m.italic != m.italic);
                gap > pitch * 1.6
                    || (newly_indented && prev_short)
                    || (newly_indented && region.kind != Kind::Reference && gap > pitch * 1.15)
                    || color_changed
                    || size_changed
                    || centered_break
                    || list_break
                    || style_break
            }
        };
        if start_new {
            groups.push(vec![(l, m)]);
        } else if let Some(g) = groups.last_mut() {
            g.push((l, m));
        }
    }

    let mut out = vec![];
    for group in groups {
        let group_size = median(group.iter().map(|(_, m)| m.size).collect());
        let p_size = if group_size > 0.0 { group_size } else { size };
        let mut formulas: Vec<Formula> = vec![];
        let mut glyphs = vec![];
        let mut out_lines = vec![];
        let mut bbox = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let mut colors: HashMap<String, (usize, Color)> = HashMap::new();
        let mut non_link_colors: HashMap<String, (usize, Color)> = HashMap::new();
        let mut bold = 0usize;
        let mut non_link_bold = 0usize;
        let mut italic = 0usize;
        let mut non_link_italic = 0usize;
        let mut underlined = 0usize;
        let mut non_link_underlined = 0usize;
        let mut non_link_total = 0usize;
        let mut non_link_alnum = 0usize;
        let mut linked_total = 0usize;
        let mut sans = 0usize;
        let mut total = 0usize;
        let mut link_accs: Vec<LinkAcc> = vec![];
        let mut active_link: Option<usize> = None;
        let mut segs: Vec<ParaSeg> = vec![];
        let mut prev_ends_hyphen = false;
        let mut prev_ends_double_hyphen = false;

        // 第一遍：收集公式、字形、超链接及每词的样式统计
        for (li, (l, m)) in group.iter().enumerate() {
            let words = words_of(pg, l, p_size, inline);
            if words.is_empty() {
                continue;
            }
            let lx0 = words[0]
                .glyphs
                .first()
                .map(|&i| pg.glyphs[i].bbox[0])
                .unwrap_or(m.x0);
            let lx1 = words
                .iter()
                .flat_map(|w| w.glyphs.iter())
                .map(|&i| pg.glyphs[i].bbox[2])
                .fold(f32::MIN, f32::max);
            out_lines.push(Line {
                baseline: l.baseline,
                x0: lx0,
                x1: lx1,
                size: m.size,
            });
            let mut line_start_space = false;
            let mut line_start_hyphen_join = false;
            if li > 0 && !segs.is_empty() {
                let first_lower = words[0]
                    .glyphs
                    .first()
                    .and_then(|&i| pg.glyphs[i].text.chars().next())
                    .is_some_and(char::is_lowercase);
                if prev_ends_hyphen && first_lower && !prev_ends_double_hyphen {
                    line_start_hyphen_join = true;
                    if let Some(cur) = active_link
                        && link_accs[cur].orig_text.ends_with('-')
                    {
                        link_accs[cur].orig_text.pop();
                    }
                } else {
                    line_start_space = true;
                }
            }
            let mut wi = 0;
            while wi < words.len() {
                let w = &words[wi];
                let space_before = if wi == 0 {
                    line_start_space
                } else {
                    w.space_before
                };
                let hyphen_join = wi == 0 && line_start_hyphen_join;
                if w.formula {
                    active_link = None;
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
                    glyphs.extend(&span);
                    bbox = union(bbox, fb);
                    formulas.push(Formula {
                        glyphs: span,
                        bbox: fb,
                        baseline: l.baseline,
                    });
                    prev_ends_hyphen = tail.ends_with('-');
                    prev_ends_double_hyphen = tail.ends_with("--");
                    segs.push(ParaSeg::Formula {
                        space_before,
                        index: n,
                        tail,
                    });
                    wi = wj;
                    continue;
                }

                let mut word_glyphs: Vec<(Option<usize>, String)> =
                    Vec::with_capacity(w.glyphs.len());
                let mut w_alnum_total = 0usize;
                let mut w_alnum_bold = 0usize;
                let mut w_alnum_italic = 0usize;
                let mut w_alnum_underlined = 0usize;
                let mut w_all_total = 0usize;
                let mut w_all_bold = 0usize;
                let mut w_all_italic = 0usize;
                let mut w_all_underlined = 0usize;
                let mut w_colors: HashMap<String, (usize, Color)> = HashMap::new();
                let mut last_txt = String::new();

                for (gi_in_w, &i) in w.glyphs.iter().enumerate() {
                    let g = &pg.glyphs[i];
                    let font = &pg.fonts[g.font];
                    let g_bold = glyph_bold(g, pg);
                    let g_italic = glyph_italic(g, pg);
                    let ul = glyph_has_underline(g, l.baseline, lx0, lx1, &pg.rules);
                    let pl = glyph_link(g, &pg.links);
                    let link_idx = match pl {
                        Some(orig_li) => {
                            let target = &pg.links[orig_li].target;
                            let same =
                                active_link.is_some_and(|cur| link_accs[cur].target == *target);
                            if !same {
                                let new_idx = link_accs.len();
                                link_accs.push(LinkAcc {
                                    target: target.clone(),
                                    orig_indices: vec![orig_li],
                                    colors: HashMap::new(),
                                    bold: 0,
                                    italic: 0,
                                    underlined: 0,
                                    total: 0,
                                    orig_text: String::new(),
                                });
                                active_link = Some(new_idx);
                            } else if let Some(cur) = active_link {
                                if gi_in_w == 0
                                    && space_before
                                    && !link_accs[cur].orig_text.is_empty()
                                    && !link_accs[cur].orig_text.ends_with(' ')
                                {
                                    link_accs[cur].orig_text.push(' ');
                                }
                                if !link_accs[cur].orig_indices.contains(&orig_li) {
                                    link_accs[cur].orig_indices.push(orig_li);
                                }
                            }
                            if let Some(cur) = active_link {
                                let acc = &mut link_accs[cur];
                                acc.total += 1;
                                acc.orig_text.push_str(&g.text);
                                if g_bold {
                                    acc.bold += 1;
                                }
                                if g_italic {
                                    acc.italic += 1;
                                }
                                if ul {
                                    acc.underlined += 1;
                                }
                                let key = format!("{:?}", g.color);
                                acc.colors.entry(key).or_insert((0, g.color.clone())).0 += 1;
                            }
                            linked_total += 1;
                            active_link
                        }
                        None => {
                            active_link = None;
                            non_link_total += 1;
                            if g_bold {
                                non_link_bold += 1;
                            }
                            if g_italic {
                                non_link_italic += 1;
                            }
                            if ul {
                                non_link_underlined += 1;
                            }
                            let key = format!("{:?}", g.color);
                            non_link_colors.entry(key).or_insert((0, g.color.clone())).0 += 1;

                            let is_alnum = g.text.chars().any(char::is_alphanumeric);
                            if is_alnum {
                                non_link_alnum += 1;
                            }
                            w_all_total += 1;
                            if g_bold {
                                w_all_bold += 1;
                            }
                            if g_italic {
                                w_all_italic += 1;
                            }
                            if ul {
                                w_all_underlined += 1;
                            }
                            if is_alnum {
                                w_alnum_total += 1;
                                if g_bold {
                                    w_alnum_bold += 1;
                                }
                                if g_italic {
                                    w_alnum_italic += 1;
                                }
                                if ul {
                                    w_alnum_underlined += 1;
                                }
                                let ck = format!("{:?}", g.color);
                                w_colors.entry(ck).or_insert((0, g.color.clone())).0 += 1;
                            } else if w_alnum_total == 0 {
                                let ck = format!("{:?}", g.color);
                                w_colors.entry(ck).or_insert((0, g.color.clone())).0 += 1;
                            }
                            None
                        }
                    };
                    word_glyphs.push((link_idx, g.text.clone()));
                    last_txt.push_str(&g.text);
                    glyphs.push(i);
                    bbox = union(bbox, g.bbox);
                    total += 1;
                    if g_bold {
                        bold += 1;
                    }
                    if g_italic {
                        italic += 1;
                    }
                    if ul {
                        underlined += 1;
                    }
                    if font.sans {
                        sans += 1;
                    }
                    let key = format!("{:?}", g.color);
                    colors.entry(key).or_insert((0, g.color.clone())).0 += 1;
                }
                prev_ends_hyphen = last_txt.ends_with('-');
                prev_ends_double_hyphen = last_txt.ends_with("--");
                let (st_total, st_bold, st_italic, st_ul) = if w_alnum_total > 0 {
                    (
                        w_alnum_total,
                        w_alnum_bold,
                        w_alnum_italic,
                        w_alnum_underlined,
                    )
                } else {
                    (w_all_total, w_all_bold, w_all_italic, w_all_underlined)
                };
                let w_color = w_colors
                    .into_values()
                    .max_by_key(|(n, _)| *n)
                    .map(|(_, c)| c);
                segs.push(ParaSeg::Word(WordSeg {
                    space_before,
                    hyphen_join,
                    glyphs: word_glyphs,
                    bold: st_total > 0 && st_bold * 2 >= st_total,
                    italic: st_total > 0 && st_italic * 2 >= st_total,
                    underlined: st_total > 0 && st_ul * 2 >= st_total,
                    color: w_color,
                    has_alnum: w_alnum_total > 0,
                }));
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
        // 仅当段落内无任何非链接字母/数字时视为整段超链接（避免把 `https://... (Asia)` 整行染蓝）
        let whole_para_link =
            link_accs.len() == 1 && total > 0 && linked_total > 0 && non_link_alnum == 0;
        let links: Vec<LinkSpan> = link_accs
            .into_iter()
            .map(|a| a.finish(whole_para_link))
            .collect();
        // 含行内超链接的段落，正文底色与字重按非链接正文统计，避免被长链接染成整段蓝色粗体
        let use_non_link = !whole_para_link && !links.is_empty() && non_link_total > 0;
        let color_map = if use_non_link {
            non_link_colors
        } else {
            colors
        };
        let color = color_map
            .into_values()
            .max_by_key(|(n, _)| *n)
            .map(|(_, c)| c)
            .unwrap_or_default();
        let base_rgb = color_rgb(&color);
        let (eff_total, eff_bold, eff_italic, eff_ul) = if use_non_link {
            (
                non_link_total,
                non_link_bold,
                non_link_italic,
                non_link_underlined,
            )
        } else {
            (total, bold, italic, underlined)
        };
        // 整段占比 ≥ 85% 视为段落基准粗体/斜体，否则将局部粗体/斜体以行内标签传给模型
        let is_bold = eff_total > 0 && eff_bold * 100 >= eff_total * 85;
        let is_italic = eff_total > 0 && eff_italic * 100 >= eff_total * 85;
        let para_underlined = eff_total > 0 && eff_ul * 100 >= eff_total * 80;

        // 计算每个非链接词的行内样式标签，并过滤孤立标点噪声、桥接同样式词之间的标点
        let mut inline_colors: Vec<Color> = vec![];
        let mut seg_tags: Vec<InlineTag> = vec![InlineTag::default(); segs.len()];
        if !whole_para_link {
            for (si, seg) in segs.iter().enumerate() {
                let ParaSeg::Word(w) = seg else { continue };
                if !w.has_alnum {
                    continue;
                }
                let ci = w.color.as_ref().and_then(|c| {
                    let rgb = color_rgb(c);
                    if color_dist(rgb, base_rgb) <= 0.25 {
                        return None;
                    }
                    if let Some(pos) = inline_colors
                        .iter()
                        .position(|ec| color_dist(color_rgb(ec), rgb) <= 0.08)
                    {
                        Some(pos)
                    } else {
                        let pos = inline_colors.len();
                        inline_colors.push(c.clone());
                        Some(pos)
                    }
                });
                seg_tags[si] = InlineTag {
                    bold: !is_bold && w.bold,
                    italic: !is_italic && w.italic,
                    underline: !para_underlined && w.underlined,
                    color: ci,
                };
            }
            // 纯标点词（如 `,` / `-` / `:`）若夹在两个具相同行内样式的词之间，继承公共样式以避免拆散标签
            for si in 1..segs.len().saturating_sub(1) {
                let ParaSeg::Word(w) = &segs[si] else {
                    continue;
                };
                if w.has_alnum || w.glyphs.iter().any(|(l, _)| l.is_some()) {
                    continue;
                }
                let prev = seg_tags[si - 1];
                let next = seg_tags[si + 1];
                seg_tags[si] = InlineTag {
                    bold: prev.bold && next.bold,
                    italic: prev.italic && next.italic,
                    underline: prev.underline && next.underline,
                    color: if prev.color == next.color {
                        prev.color
                    } else {
                        None
                    },
                };
            }
        }

        // 第二遍：按规范嵌套顺序输出含行内标签的文本
        let mut text = String::new();
        let mut open_link: Option<usize> = None;
        let mut open_style = InlineTag::default();
        let mut pending_space = false;

        let flush_space = |text: &mut String, pending_space: &mut bool| {
            if *pending_space {
                if !text.is_empty() && !text.ends_with(' ') {
                    text.push(' ');
                }
                *pending_space = false;
            }
        };
        let close_link = |text: &mut String, open_link: &mut Option<usize>| {
            if let Some(li) = open_link.take() {
                text.push_str(&format!("</a{li}>"));
            }
        };

        for (si, seg) in segs.into_iter().enumerate() {
            match seg {
                ParaSeg::Formula {
                    space_before,
                    index,
                    tail,
                } => {
                    if space_before && !text.is_empty() {
                        pending_space = true;
                    }
                    close_link(&mut text, &mut open_link);
                    close_inline_tags(&mut text, &mut open_style);
                    flush_space(&mut text, &mut pending_space);
                    text.push_str(&format!("{{v{index}}}"));
                    text.push_str(&tail);
                }
                ParaSeg::Word(w) => {
                    if w.hyphen_join && text.ends_with('-') {
                        text.pop();
                    } else if w.space_before && !text.is_empty() {
                        pending_space = true;
                    }
                    let word_tag = seg_tags[si];
                    for (gl_link, g_text) in w.glyphs {
                        let eff_link = if whole_para_link { None } else { gl_link };
                        match eff_link {
                            Some(li) => {
                                if open_link != Some(li) {
                                    close_link(&mut text, &mut open_link);
                                    close_inline_tags(&mut text, &mut open_style);
                                    flush_space(&mut text, &mut pending_space);
                                    text.push_str(&format!("<a{li}>"));
                                    open_link = Some(li);
                                } else {
                                    flush_space(&mut text, &mut pending_space);
                                }
                            }
                            None => {
                                if open_link.is_some() {
                                    close_link(&mut text, &mut open_link);
                                }
                                if open_style != word_tag {
                                    close_inline_tags(&mut text, &mut open_style);
                                    flush_space(&mut text, &mut pending_space);
                                    open_inline_tags(&mut text, word_tag, &mut open_style);
                                } else {
                                    flush_space(&mut text, &mut pending_space);
                                }
                            }
                        }
                        text.push_str(&g_text);
                    }
                }
            }
        }
        close_link(&mut text, &mut open_link);
        close_inline_tags(&mut text, &mut open_style);
        let final_text = text;
        // 使用本段自身非空行的左右边界，不再被同区域其他段落或前导空格污染
        let para_left = out_lines.iter().map(|l| l.x0).fold(f32::MAX, f32::min);
        let para_right = out_lines.iter().map(|l| l.x1).fold(f32::MIN, f32::max);
        let first_indent = (out_lines[0].x0 - para_left).max(0.0);
        let mut hanging_indent = 0.0f32;
        if out_lines.len() >= 2 && first_indent < p_size * 0.3 {
            let rest_left = out_lines[1..].iter().map(|l| l.x0).fold(f32::MAX, f32::min);
            let diff = rest_left - out_lines[0].x0;
            if diff > p_size * 0.35 && diff < p_size * 6.0 {
                hanging_indent = diff;
            }
        }
        let all_centered = group.iter().all(|(_, m)| m.centered);
        let content_w = (content_x.1 - content_x.0).max(1.0);
        let multi_line_centered = out_lines.len() >= 2 && {
            let mids: Vec<f32> = out_lines.iter().map(|l| (l.x0 + l.x1) * 0.5).collect();
            let mid0 = median(mids.clone());
            let min_x0 = out_lines.iter().map(|l| l.x0).fold(f32::MAX, f32::min);
            let max_x0 = out_lines.iter().map(|l| l.x0).fold(f32::MIN, f32::max);
            let all_narrow_with_margins = out_lines.iter().all(|l| {
                (l.x1 - l.x0) < content_w * 0.82
                    && l.x0 > content_x.0 + p_size * 2.0
                    && l.x1 < content_x.1 - p_size * 2.0
            });
            all_narrow_with_margins
                && max_x0 - min_x0 > p_size * 1.0
                && mids.iter().all(|m| (m - mid0).abs() <= p_size * 0.8)
        };
        let (align, center_x) = if all_centered || multi_line_centered {
            let mids: Vec<f32> = out_lines.iter().map(|l| (l.x0 + l.x1) * 0.5).collect();
            (Align::Center, median(mids))
        } else {
            (Align::Left, (para_left + para_right) * 0.5)
        };
        out.push(Paragraph {
            page,
            kind: region.kind,
            text: normalize(final_text.trim()),
            formulas,
            links,
            inline_colors,
            glyphs,
            lines: out_lines,
            bbox: [para_left, bbox[1], para_right, bbox[3]],
            size: p_size,
            color,
            bold: is_bold,
            italic: is_italic,
            sans: total > 0 && sans * 2 > total,
            indent: if align == Align::Left && first_indent < p_size * 8.0 {
                first_indent
            } else {
                0.0
            },
            hanging_indent: if align == Align::Left {
                hanging_indent
            } else {
                0.0
            },
            align,
            center_x,
            max_right: para_right,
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

    #[test]
    fn detects_list_item_prefixes() {
        assert!(starts_list_item("• Present a clarification"));
        assert!(starts_list_item("1. First item"));
        assert!(starts_list_item("12. Twelfth item"));
        assert!(starts_list_item("a. Sub item"));
        assert!(starts_list_item("A. Capital sub item"));
        assert!(starts_list_item("IV. Contest Rules"));
        assert!(starts_list_item("VII. Results"));
        assert!(!starts_list_item("determines how the names"));
        assert!(!starts_list_item("COMAP will not"));
    }
}
