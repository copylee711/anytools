//! 译文排版：把带占位符的译文排进原段落的位置。
//!
//! - 断行：中日韩文字逐字可断，拉丁词整体不断；行首禁则（，。、等不出现在行首）、行尾禁则
//!   （（「“ 等不留在行尾）。
//! - 公式：占位符 `{vN}` 作为不可拆分的盒子，宽度取原公式宽度，整体搬到新位置。
//! - 自适应：从原字号开始，排不下时依次压缩行距、缩小字号（最小原字号的 55%），
//!   仍排不下时允许超出（由 `floor` 控制的空间里尽量排）。
//! - 两端对齐：除段末行外，中日韩文本行把剩余宽度均分到字间。

use crate::fonts::FontSet;
use crate::paragraph::Paragraph;

/// 排好的一个元素。
#[derive(Debug, Clone)]
pub enum Item {
    /// 一段文字：起点 x、字号、文字。
    Text { x: f32, size: f32, text: String },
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
    Word(String),
    Space,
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

/// 切分记号；`n_formulas` 用于识别合法的占位符。
fn tokenize(text: &str, n_formulas: usize) -> Vec<Tok> {
    let mut toks: Vec<Tok> = vec![];
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut word = String::new();
    let flush = |word: &mut String, toks: &mut Vec<Tok>| {
        if !word.is_empty() {
            toks.push(Tok::Word(std::mem::take(word)));
        }
    };
    while i < chars.len() {
        let c = chars[i];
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
                flush(&mut word, &mut toks);
                toks.push(Tok::Formula(k));
                i = j + 1;
                continue;
            }
        }
        if c.is_whitespace() {
            flush(&mut word, &mut toks);
            if !matches!(toks.last(), Some(Tok::Space) | None) {
                toks.push(Tok::Space);
            }
        } else if is_cjk_char(c) {
            flush(&mut word, &mut toks);
            // 行首禁则：标点附着到前一个字
            if NO_START.contains(c)
                && let Some(Tok::Word(w)) = toks.last_mut()
            {
                w.push(c);
            } else {
                toks.push(Tok::Word(c.to_string()));
            }
        } else if NO_START.contains(c)
            && word.is_empty()
            && matches!(toks.last(), Some(Tok::Word(_)) | Some(Tok::Formula(_)))
        {
            // 拉丁标点紧跟在中文字或公式后：附着到前一个记号
            match toks.last_mut() {
                Some(Tok::Word(w)) => w.push(c),
                _ => word.push(c),
            }
        } else {
            word.push(c);
        }
        i += 1;
    }
    flush(&mut word, &mut toks);
    // 行尾禁则：开括号与后一个记号合并
    let mut out: Vec<Tok> = vec![];
    let mut carry = String::new();
    for t in toks {
        match t {
            Tok::Word(w) if w.chars().all(|c| NO_END.contains(c)) => carry.push_str(&w),
            Tok::Word(w) => {
                out.push(Tok::Word(format!("{}{w}", std::mem::take(&mut carry))));
            }
            other => {
                if !carry.is_empty() {
                    out.push(Tok::Word(std::mem::take(&mut carry)));
                }
                out.push(other);
            }
        }
    }
    if !carry.is_empty() {
        out.push(Tok::Word(carry));
    }
    // 公式与中日韩文字之间不需要空格（公式盒子自带少量边距）
    let cjk_edge = |t: &Tok, first: bool| match t {
        Tok::Word(w) => {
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
        if matches!(out[i], Tok::Space) {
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
}

impl Ctx<'_> {
    fn width(&self, t: &Tok, size: f32) -> f32 {
        match t {
            Tok::Word(w) => self.fonts.width(w) * size,
            Tok::Space => self.fonts.measure(' ').2 * size,
            Tok::Formula(k) => self.formula_w.get(*k).copied().unwrap_or(0.0) + size * 0.15,
        }
    }
}

/// 按宽度断行，返回每行的记号。首行可有缩进。
fn break_lines(toks: &[Tok], ctx: &Ctx, size: f32, width: f32, indent: f32) -> Vec<Vec<Tok>> {
    let mut lines: Vec<Vec<Tok>> = vec![];
    let mut cur: Vec<Tok> = vec![];
    let mut w = indent;
    for t in toks {
        let tw = ctx.width(t, size);
        if matches!(t, Tok::Space) {
            if !cur.is_empty() {
                cur.push(t.clone());
                w += tw;
            }
            continue;
        }
        if w + tw > width && !cur.is_empty() {
            while matches!(cur.last(), Some(Tok::Space)) {
                cur.pop();
            }
            lines.push(std::mem::take(&mut cur));
            w = 0.0;
        }
        // 超长的拉丁词：硬拆
        if let Tok::Word(word) = t
            && tw > width
            && cur.is_empty()
        {
            let mut piece = String::new();
            for c in word.chars() {
                let cw = ctx.fonts.measure(c).2 * size;
                if w + cw > width && !piece.is_empty() {
                    lines.push(vec![Tok::Word(std::mem::take(&mut piece))]);
                    w = 0.0;
                }
                piece.push(c);
                w += cw;
            }
            cur.push(Tok::Word(piece));
            continue;
        }
        cur.push(t.clone());
        w += tw;
    }
    while matches!(cur.last(), Some(Tok::Space)) {
        cur.pop();
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// 排版参数。
pub struct Params {
    /// 段落首行缩进两个字（中文习惯）。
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
    let toks = tokenize(text, formula_w.len());
    let ctx = Ctx { fonts, formula_w };
    let width = (p.bbox[2] - p.bbox[0]).max(p.size * 4.0);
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
    let mut best: Option<Layout> = None;
    let mut scale = 1.0f32;
    while scale >= params.min_scale - 1e-3 {
        let size = p.size * scale;
        // 行距：先用原行距比例（不超过 1.5 倍字号），再收紧到 1.2 倍
        let ratios = [(orig_pitch / p.size).clamp(1.15, 1.5), 1.2];
        for ratio in ratios {
            let pitch = size * ratio;
            let indent = if params.cjk_indent && p.indent > 0.5 && !single_line {
                size * 2.0
            } else {
                0.0
            };
            let lines = break_lines(&toks, &ctx, size, width, indent);
            let n = lines.len().max(1) as f32;
            let bottom = top_baseline - pitch * (n - 1.0) - size * desc;
            // 单行标题：宽度不够时只靠缩小字号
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
                indent,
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
    indent: f32,
) -> Vec<PlacedLine> {
    let last = lines.len().saturating_sub(1);
    lines
        .iter()
        .enumerate()
        .map(|(li, toks)| {
            let start = if li == 0 { indent } else { 0.0 };
            let natural: f32 = toks.iter().map(|t| ctx.width(t, size)).sum();
            // 两端对齐：中日韩文字为主的非末行，把剩余宽度分到字间
            let n_chars: usize = toks
                .iter()
                .map(|t| match t {
                    Tok::Word(w) => w.chars().count(),
                    _ => 1,
                })
                .sum();
            let cjk_line = toks
                .iter()
                .any(|t| matches!(t, Tok::Word(w) if w.chars().any(is_cjk_char)));
            let slack = width - start - natural;
            let cs = if li < last && cjk_line && n_chars > 1 && slack > 0.0 && slack < width * 0.15
            {
                slack / (n_chars - 1) as f32
            } else {
                0.0
            };
            let mut x = x0 + start;
            let mut items: Vec<Item> = vec![];
            for t in toks {
                match t {
                    Tok::Word(w) => {
                        // 相邻文字合并为一个文本项
                        match items.last_mut() {
                            Some(Item::Text { text, .. }) => text.push_str(w),
                            _ => items.push(Item::Text {
                                x,
                                size,
                                text: w.clone(),
                            }),
                        }
                        x += ctx.width(t, size) + cs * w.chars().count() as f32;
                    }
                    Tok::Space => {
                        if let Some(Item::Text { text, .. }) = items.last_mut() {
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
        let t = tokenize("设 {v0} 为随机森林（random forest）。", 1);
        let s: Vec<String> = t
            .iter()
            .map(|t| match t {
                Tok::Word(w) => w.clone(),
                Tok::Space => "_".into(),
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
        assert!(matches!(&tokenize("{v3}", 1)[0], Tok::Word(w) if w == "{v3}"));
    }
}
