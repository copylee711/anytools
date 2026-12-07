//! 译文排版：把带占位符的译文排进原段落的位置。
//!
//! - 断行：中日韩文字逐字可断，拉丁词整体不断；行首禁则（，。、等不出现在行首）、行尾禁则
//!   （（「“ 等不留在行尾）。
//! - 公式：占位符 `{vN}` 作为不可拆分的盒子，宽度取原公式宽度，整体搬到新位置。
//! - 自适应：从原字号开始，排不下时依次压缩行距、缩小字号（最小原字号的 55%），
//!   仍排不下时允许超出（由 `floor` 控制的空间里尽量排）。
//! - 两端对齐：除段末行外，中日韩文本行把剩余宽度均分到字间。

use crate::fonts::FontSet;
use crate::paragraph::{Align, Paragraph};

/// 一段译文文字的行内样式（相对段落基准样式的增量修饰与超链接归属）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunStyle {
    /// 所属段落内超链接序号（无链接为 `None`）。
    pub link: Option<usize>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// 行内彩色表下标（对应 `Paragraph::inline_colors`）。
    pub color: Option<usize>,
}

/// 排好的一个元素。
#[derive(Debug, Clone)]
pub enum Item {
    /// 一段文字：起点 x、字号、文字、行内样式。
    Text {
        x: f32,
        size: f32,
        text: String,
        style: RunStyle,
    },
    /// 公式 N：新位置左边 x（基线由所在行决定）。
    Formula { x: f32, index: usize },
}

#[derive(Debug, Clone)]
pub struct PlacedLine {
    pub baseline: f32,
    pub items: Vec<Item>,
    /// 字间额外间距（两端对齐用，用户空间单位），施加于每个字之后。
    pub char_spacing: f32,
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub lines: Vec<PlacedLine>,
    pub size: f32,
    /// 是否超出了允许的区域。
    pub overflow: bool,
}

#[derive(Debug, Clone)]
enum Tok {
    /// 不可拆分的文字（一个中日韩字，或一个拉丁词，含附着的标点）。
    Word {
        text: String,
        style: RunStyle,
    },
    Space(RunStyle),
    Formula(usize),
}

const NO_START: &str = "，。、；：？！）」』”’》〉】〕…—·%,.;:?!)]}'\"";
const NO_END: &str = "（「『“‘《〈【〔([{";

fn is_cjk_char(c: char) -> bool {
    ('\u{2E80}'..='\u{9FFF}').contains(&c)
        || ('\u{AC00}'..='\u{D7AF}').contains(&c)
        || ('\u{F900}'..='\u{FAFF}').contains(&c)
        || ('\u{FF00}'..='\u{FFEF}').contains(&c)
        || ('\u{3000}'..='\u{303F}').contains(&c)
}

/// 若模型偶发漏掉了纯网址/路径类行内链接的 `<aN>` 标签，按原网址子串兜底补回。
fn restore_literal_url_links(text: &str, links: &[crate::paragraph::LinkSpan]) -> String {
    let mut out = text.to_owned();
    for (i, ls) in links.iter().enumerate() {
        let open = format!("<a{i}>");
        if out.contains(&open) {
            continue;
        }
        let u = ls.orig_text.trim();
        let is_url = u.starts_with("http://")
            || u.starts_with("https://")
            || u.starts_with("www.")
            || (u.starts_with('/') && u.len() >= 6 && !u.contains(' '));
        if is_url && let Some(pos) = out.find(u) {
            let mut next = String::with_capacity(out.len() + 12);
            next.push_str(&out[..pos]);
            next.push_str(&open);
            next.push_str(u);
            next.push_str(&format!("</a{i}>"));
            next.push_str(&out[pos + u.len()..]);
            out = next;
        }
    }
    out
}

/// 尝试在 `chars[i..]` 解析一个行内样式/链接标签，返回消耗后的下一个下标并更新 `style`。
fn try_parse_tag(
    chars: &[char],
    i: usize,
    n_links: usize,
    n_colors: usize,
    whole_para_link: Option<usize>,
    style: &mut RunStyle,
) -> Option<usize> {
    if !matches!(chars.get(i), Some('<' | '＜')) {
        return None;
    }
    let mut j = i + 1;
    let closing = chars.get(j) == Some(&'/');
    if closing {
        j += 1;
    }
    let tag = chars.get(j)?.to_ascii_lowercase();
    if !matches!(tag, 'a' | 'b' | 'i' | 'u' | 'c') {
        return None;
    }
    j += 1;
    let mut digits = String::new();
    while j < chars.len() && chars[j].is_ascii_digit() {
        digits.push(chars[j]);
        j += 1;
    }
    if !matches!(chars.get(j), Some('>' | '＞')) {
        return None;
    }
    match tag {
        'a' => {
            if closing {
                style.link = whole_para_link;
            } else {
                if digits.is_empty() {
                    return None;
                }
                style.link = digits
                    .parse::<usize>()
                    .ok()
                    .filter(|&k| k < n_links)
                    .or(whole_para_link);
            }
        }
        'b' => {
            if !digits.is_empty() {
                return None;
            }
            style.bold = !closing;
        }
        'i' => {
            if !digits.is_empty() {
                return None;
            }
            style.italic = !closing;
        }
        'u' => {
            if !digits.is_empty() {
                return None;
            }
            style.underline = !closing;
        }
        'c' => {
            if closing {
                style.color = None;
            } else {
                if digits.is_empty() {
                    return None;
                }
                style.color = digits.parse::<usize>().ok().filter(|&k| k < n_colors);
            }
        }
        _ => return None,
    }
    Some(j + 1)
}

/// 切分记号；识别合法的 `{vN}` 占位符以及行内样式/链接标签（`<aN>`、`<b>`、`<i>`、`<u>`、`<cN>`）。
fn tokenize(
    text: &str,
    n_formulas: usize,
    n_links: usize,
    n_colors: usize,
    whole_para_link: Option<usize>,
) -> Vec<Tok> {
    let mut toks: Vec<Tok> = vec![];
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut word = String::new();
    let mut cur_style = RunStyle {
        link: whole_para_link,
        ..RunStyle::default()
    };
    let flush = |word: &mut String, toks: &mut Vec<Tok>, style: RunStyle| {
        if !word.is_empty() {
            toks.push(Tok::Word {
                text: std::mem::take(word),
                style,
            });
        }
    };
    while i < chars.len() {
        let c = chars[i];
        // 行内样式/链接标签：<aN> / <b> / <i> / <u> / <cN> 及其闭合标签
        if matches!(c, '<' | '＜') {
            let mut next_style = cur_style;
            if let Some(next_i) = try_parse_tag(
                &chars,
                i,
                n_links,
                n_colors,
                whole_para_link,
                &mut next_style,
            ) {
                flush(&mut word, &mut toks, cur_style);
                cur_style = next_style;
                i = next_i;
                continue;
            }
        }
        // 占位符 {vN}
        if c == '{' && chars.get(i + 1) == Some(&'v') {
            let mut j = i + 2;
            let mut n = String::new();
            while j < chars.len() && chars[j].is_ascii_digit() {
                n.push(chars[j]);
                j += 1;
            }
            if !n.is_empty()
                && chars.get(j) == Some(&'}')
                && let Ok(k) = n.parse::<usize>()
                && k < n_formulas
            {
                flush(&mut word, &mut toks, cur_style);
                toks.push(Tok::Formula(k));
                i = j + 1;
                continue;
            }
        }
        if c.is_whitespace() {
            flush(&mut word, &mut toks, cur_style);
            if !matches!(toks.last(), Some(Tok::Space(_)) | None) {
                toks.push(Tok::Space(cur_style));
            }
        } else if is_cjk_char(c) {
            flush(&mut word, &mut toks, cur_style);
            // 行首禁则：标点仅在同样式状态下附着到前一个字
            if NO_START.contains(c)
                && let Some(Tok::Word { text: w, style }) = toks.last_mut()
                && *style == cur_style
            {
                w.push(c);
            } else {
                toks.push(Tok::Word {
                    text: c.to_string(),
                    style: cur_style,
                });
            }
        } else if NO_START.contains(c)
            && word.is_empty()
            && matches!(toks.last(), Some(Tok::Word { .. }) | Some(Tok::Formula(_)))
        {
            // 拉丁标点紧跟在中文字或公式后：仅同样式状态附着，避免标签外标点误继承加粗/颜色
            match toks.last_mut() {
                Some(Tok::Word { text: w, style }) if *style == cur_style => w.push(c),
                _ => word.push(c),
            }
        } else {
            word.push(c);
        }
        i += 1;
    }
    flush(&mut word, &mut toks, cur_style);
    // 行尾禁则：开括号与同样式状态的后一个记号合并
    let mut out: Vec<Tok> = vec![];
    let mut carry: Option<(String, RunStyle)> = None;
    for t in toks {
        match t {
            Tok::Word { text: w, style } if w.chars().all(|c| NO_END.contains(c)) => {
                match &mut carry {
                    Some((cw, cs)) if *cs == style => cw.push_str(&w),
                    Some((cw, cs)) => {
                        out.push(Tok::Word {
                            text: std::mem::take(cw),
                            style: *cs,
                        });
                        carry = Some((w, style));
                    }
                    None => carry = Some((w, style)),
                }
            }
            Tok::Word { text: w, style } => {
                if let Some((cw, cs)) = carry.take() {
                    if cs == style {
                        out.push(Tok::Word {
                            text: format!("{cw}{w}"),
                            style,
                        });
                    } else {
                        out.push(Tok::Word {
                            text: cw,
                            style: cs,
                        });
                        out.push(Tok::Word { text: w, style });
                    }
                } else {
                    out.push(Tok::Word { text: w, style });
                }
            }
            other => {
                if let Some((cw, cs)) = carry.take() {
                    out.push(Tok::Word {
                        text: cw,
                        style: cs,
                    });
                }
                out.push(other);
            }
        }
    }
    if let Some((cw, cs)) = carry {
        out.push(Tok::Word {
            text: cw,
            style: cs,
        });
    }
    // 公式与中日韩文字之间不需要空格（公式盒子自带少量边距）
    let cjk_edge = |t: &Tok, first: bool| match t {
        Tok::Word { text: w, .. } => {
            let c = if first {
                w.chars().next()
            } else {
                w.chars().last()
            };
            c.is_some_and(is_cjk_char)
        }
        _ => false,
    };
    let mut keep = vec![true; out.len()];
    for i in 1..out.len().saturating_sub(1) {
        if matches!(out[i], Tok::Space(_)) {
            let (a, b) = (&out[i - 1], &out[i + 1]);
            let drop = (matches!(a, Tok::Formula(_)) && cjk_edge(b, true))
                || (matches!(b, Tok::Formula(_)) && cjk_edge(a, false));
            keep[i] = !drop;
        }
    }
    out.into_iter()
        .zip(keep)
        .filter_map(|(t, k)| k.then_some(t))
        .collect()
}

struct Ctx<'a> {
    fonts: &'a FontSet,
    formula_w: &'a [f32],
    sans: bool,
}

impl Ctx<'_> {
    fn width(&self, t: &Tok, size: f32) -> f32 {
        match t {
            Tok::Word { text: w, .. } => self.fonts.width_style(w, self.sans) * size,
            Tok::Space(_) => self.fonts.measure_style(' ', self.sans).2 * size,
            Tok::Formula(k) => self.formula_w.get(*k).copied().unwrap_or(0.0) + size * 0.15,
        }
    }
}

/// 按宽度断行，返回每行的记号。支持首行缩进与悬挂缩进（第 2 行及以后）。
fn break_lines(
    toks: &[Tok],
    ctx: &Ctx,
    size: f32,
    width: f32,
    first_indent: f32,
    hanging_indent: f32,
) -> Vec<Vec<Tok>> {
    let mut lines: Vec<Vec<Tok>> = vec![];
    let mut cur: Vec<Tok> = vec![];
    let mut w = first_indent;
    for t in toks {
        let tw = ctx.width(t, size);
        if matches!(t, Tok::Space(_)) {
            if !cur.is_empty() {
                cur.push(t.clone());
                w += tw;
            }
            continue;
        }
        if w + tw > width && !cur.is_empty() {
            while matches!(cur.last(), Some(Tok::Space(_))) {
                cur.pop();
            }
            lines.push(std::mem::take(&mut cur));
            w = hanging_indent;
        }
        // 超长的拉丁词：硬拆
        if let Tok::Word { text: word, style } = t
            && w + tw > width
            && cur.is_empty()
        {
            let mut piece = String::new();
            for c in word.chars() {
                let cw = ctx.fonts.measure_style(c, ctx.sans).2 * size;
                if w + cw > width && !piece.is_empty() {
                    lines.push(vec![Tok::Word {
                        text: std::mem::take(&mut piece),
                        style: *style,
                    }]);
                    w = hanging_indent;
                }
                piece.push(c);
                w += cw;
            }
            cur.push(Tok::Word {
                text: piece,
                style: *style,
            });
            continue;
        }
        cur.push(t.clone());
        w += tw;
    }
    while matches!(cur.last(), Some(Tok::Space(_))) {
        cur.pop();
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// 排版参数。
pub struct Params {
    /// 段落首行缩进（保留中文习惯；原文已有精确缩进时优先按原文缩进对齐）。
    pub cjk_indent: bool,
    pub min_scale: f32,
}

/// 排一个段落。`formula_w` 为各公式的原宽度。
pub fn layout(
    p: &Paragraph,
    text: &str,
    fonts: &FontSet,
    formula_w: &[f32],
    params: &Params,
) -> Layout {
    let whole_para_link = (p.links.len() == 1 && p.links[0].whole_para).then_some(0);
    let prepared = if whole_para_link.is_none() && !p.links.is_empty() {
        restore_literal_url_links(text, &p.links)
    } else {
        text.to_owned()
    };
    let toks = tokenize(
        &prepared,
        formula_w.len(),
        p.links.len(),
        p.inline_colors.len(),
        whole_para_link,
    );
    let ctx = Ctx {
        fonts,
        formula_w,
        sans: p.sans,
    };
    let orig_width = (p.bbox[2] - p.bbox[0]).max(p.size * 4.0);
    let max_width = if p.align == Align::Center {
        ((p.max_right - p.center_x) * 2.0).max(orig_width)
    } else {
        (p.max_right - p.bbox[0]).max(orig_width)
    };
    let top_baseline = p
        .lines
        .first()
        .map(|l| l.baseline)
        .unwrap_or(p.bbox[3] - p.size);
    let orig_pitch = if p.lines.len() >= 2 {
        ((p.lines[0].baseline - p.lines[p.lines.len() - 1].baseline) / (p.lines.len() - 1) as f32)
            .max(p.size)
    } else {
        p.size * 1.25
    };
    let floor = p.floor.min(p.bbox[1]);
    let desc = -fonts.descent().max(-0.3);
    let single_line = p.lines.len() <= 1;
    let expand_first = single_line
        || p.align == Align::Center
        || matches!(
            p.kind,
            crate::layout::Kind::Title | crate::layout::Kind::DocTitle
        );
    let widths: Vec<f32> = if expand_first || (max_width - orig_width).abs() < 2.0 {
        vec![if expand_first { max_width } else { orig_width }]
    } else {
        vec![orig_width, max_width]
    };
    let mut best: Option<Layout> = None;
    let mut scale = 1.0f32;
    while scale >= params.min_scale - 1e-3 {
        let size = p.size * scale;
        // 行距：先用原行距比例（不超过 1.5 倍字号），再收紧到 1.2 倍
        let ratios = [(orig_pitch / p.size).clamp(1.15, 1.5), 1.2];
        for &width in &widths {
            for ratio in ratios {
                let pitch = size * ratio;
                let first_indent = if p.align == Align::Center {
                    0.0
                } else if p.indent > 0.5 {
                    if params.cjk_indent && !single_line && p.indent < size * 1.5 {
                        size * 2.0
                    } else {
                        p.indent.min(width * 0.4)
                    }
                } else {
                    0.0
                };
                let hanging_indent = if p.align == Align::Center {
                    0.0
                } else {
                    p.hanging_indent.min(width * 0.4)
                };
                let lines = break_lines(&toks, &ctx, size, width, first_indent, hanging_indent);
                let n = lines.len().max(1) as f32;
                let bottom = top_baseline - pitch * (n - 1.0) - size * desc;
                // 单行标题/目录/短条目：在可用宽度内尽量保持单行
                let fits = bottom >= floor - 0.5
                    && !(single_line && lines.len() > 1 && scale > params.min_scale + 1e-3);
                let laid = place(
                    &lines,
                    &ctx,
                    p.bbox[0],
                    top_baseline,
                    pitch,
                    size,
                    width,
                    first_indent,
                    hanging_indent,
                    p.align,
                    p.center_x,
                );
                if fits {
                    return Layout {
                        lines: laid,
                        size,
                        overflow: false,
                    };
                }
                if best.is_none() || scale <= params.min_scale + 1e-3 {
                    best = Some(Layout {
                        lines: laid,
                        size,
                        overflow: true,
                    });
                }
            }
        }
        scale -= 0.05;
    }
    best.unwrap_or(Layout {
        lines: vec![],
        size: p.size,
        overflow: true,
    })
}

#[allow(clippy::too_many_arguments)]
fn place(
    lines: &[Vec<Tok>],
    ctx: &Ctx,
    x0: f32,
    top: f32,
    pitch: f32,
    size: f32,
    width: f32,
    first_indent: f32,
    hanging_indent: f32,
    align: Align,
    center_x: f32,
) -> Vec<PlacedLine> {
    let last = lines.len().saturating_sub(1);
    lines
        .iter()
        .enumerate()
        .map(|(li, toks)| {
            let start = if li == 0 {
                first_indent
            } else {
                hanging_indent
            };
            let natural: f32 = toks.iter().map(|t| ctx.width(t, size)).sum();
            // 两端对齐：左对齐的中日韩文字非末行，把剩余宽度分到字间
            let n_chars: usize = toks
                .iter()
                .map(|t| match t {
                    Tok::Word { text: w, .. } => w.chars().count(),
                    _ => 1,
                })
                .sum();
            let cjk_line = toks
                .iter()
                .any(|t| matches!(t, Tok::Word { text: w, .. } if w.chars().any(is_cjk_char)));
            let slack = width - start - natural;
            let cs = if align == Align::Left
                && li < last
                && cjk_line
                && n_chars > 1
                && slack > 0.0
                && slack < width * 0.15
            {
                slack / (n_chars - 1) as f32
            } else {
                0.0
            };
            let mut x = if align == Align::Center {
                center_x - natural * 0.5
            } else {
                x0 + start
            };
            let mut items: Vec<Item> = vec![];
            for t in toks {
                match t {
                    Tok::Word { text: w, style } => {
                        // 相邻同样式状态的文字合并为一个文本项
                        match items.last_mut() {
                            Some(Item::Text {
                                text,
                                style: prev_style,
                                ..
                            }) if *prev_style == *style => text.push_str(w),
                            _ => items.push(Item::Text {
                                x,
                                size,
                                text: w.clone(),
                                style: *style,
                            }),
                        }
                        x += ctx.width(t, size) + cs * w.chars().count() as f32;
                    }
                    Tok::Space(sp_style) => {
                        if let Some(Item::Text {
                            text,
                            style: prev_style,
                            ..
                        }) = items.last_mut()
                            && *prev_style == *sp_style
                        {
                            text.push(' ');
                        }
                        x += ctx.width(t, size) + cs;
                    }
                    Tok::Formula(k) => {
                        items.push(Item::Formula {
                            x: x + size * 0.075,
                            index: *k,
                        });
                        x += ctx.width(t, size) + cs;
                    }
                }
            }
            PlacedLine {
                baseline: top - pitch * li as f32,
                items,
                char_spacing: cs,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_cjk_latin_formula_and_kinsoku() {
        let t = tokenize("设 {v0} 为随机森林（random forest）。", 1, 0, 0, None);
        let s: Vec<String> = t
            .iter()
            .map(|t| match t {
                Tok::Word { text: w, .. } => w.clone(),
                Tok::Space(_) => "_".into(),
                Tok::Formula(k) => format!("F{k}"),
            })
            .collect();
        assert_eq!(
            s,
            [
                "设",
                "F0",
                "为",
                "随",
                "机",
                "森",
                "林",
                "（random",
                "_",
                "forest）。"
            ]
        );
        // 越界的占位符按普通文字处理
        assert!(matches!(
            &tokenize("{v3}", 1, 0, 0, None)[0],
            Tok::Word { text: w, .. } if w == "{v3}"
        ));
        // 行内链接与粗体/斜体/下划线/彩色标签保留归属且不泄漏标签文本
        let lt = tokenize(
            "<b>注意</b>：请看<a0>这里</a0>与<i><u>重点</u></i><c0>新</c0>。",
            0,
            1,
            1,
            None,
        );
        assert!(lt.iter().any(|t| matches!(
            t,
            Tok::Word { text, style } if text == "注" && style.bold && style.link.is_none()
        )));
        assert!(lt.iter().any(|t| matches!(
            t,
            Tok::Word { text, style } if text == "这" && style.link == Some(0)
        )));
        assert!(lt.iter().any(|t| matches!(
            t,
            Tok::Word { text, style } if text == "重" && style.italic && style.underline
        )));
        assert!(lt.iter().any(|t| matches!(
            t,
            Tok::Word { text, style } if text == "新" && style.color == Some(0)
        )));
        assert!(lt.iter().any(|t| matches!(
            t,
            Tok::Word { text, style } if text == "。" && !style.bold && style.link.is_none() && style.color.is_none()
        )));
    }
}
