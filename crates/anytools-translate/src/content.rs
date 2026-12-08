//! 页面内容流解释器与改写器。
//!
//! - [`extract`]：逐个文字操作解释内容流（含 Form XObject），得到每个字形的字码、Unicode、
//!   用户空间外接框、文本渲染矩阵、字号与填充颜色。
//! - [`rewrite`]：删除指定字形。被删字形换成 TJ 中等宽的位移数字，同一操作里保留下来的字形
//!   （如行内公式）位置完全不变；`'`、`"` 会拆成等价的 `T*` / `Tw` / `Tc` + `TJ`。
//!
//! 坐标约定：矩阵 `[a b c d e f]` 表示 `x' = a·x + c·y + e`，`y' = b·x + d·y + f`（PDF 行向量约定）。

use std::collections::{HashMap, HashSet};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::font::{FontInfo, deref, num};

pub type Matrix = [f32; 6];

pub const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `m1 × m2`（先 m1 后 m2）。
pub fn mul(m1: &Matrix, m2: &Matrix) -> Matrix {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

pub fn apply(m: &Matrix, x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// 填充颜色（重新绘制公式字形、给译文取色时使用）。
#[derive(Debug, Clone)]
pub enum Color {
    Gray(f32),
    Rgb(f32, f32, f32),
    Cmyk(f32, f32, f32, f32),
    /// 其他颜色空间（Pattern、Separation 等）：原样保存设置颜色的操作。
    Other(Vec<Operation>),
}

impl Default for Color {
    fn default() -> Self {
        Color::Gray(0.0)
    }
}

impl Color {
    /// 设为填充色的内容流片段。
    pub fn fill_ops(&self) -> String {
        match self {
            Color::Gray(g) => format!("{g:.3} g\n"),
            Color::Rgb(r, g, b) => format!("{r:.3} {g:.3} {b:.3} rg\n"),
            Color::Cmyk(c, m, y, k) => format!("{c:.3} {m:.3} {y:.3} {k:.3} k\n"),
            Color::Other(ops) => Content {
                operations: ops.clone(),
            }
            .encode()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_else(|_| "0 g\n".into()),
        }
    }

    /// 近似亮度（0 黑 1 白），用于判断译文是否应使用浅色。
    pub fn luminance(&self) -> f32 {
        match self {
            Color::Gray(g) => *g,
            Color::Rgb(r, g, b) => 0.299 * r + 0.587 * g + 0.114 * b,
            Color::Cmyk(c, m, y, k) => (1.0 - k) * (1.0 - (0.299 * c + 0.587 * m + 0.114 * y)),
            Color::Other(_) => 0.0,
        }
    }
}

/// 一个字形。
#[derive(Debug, Clone)]
pub struct Glyph {
    /// 所在文字操作在页面内容流中的序号；在 Form XObject 里时为调用它的 `Do` 的序号。
    pub op: usize,
    /// 在该操作中的字形序号（TJ 中跨多个字符串连续计数）。
    pub sub: usize,
    /// 页面资源中的字体名（如 `F1`）。
    pub font_res: Vec<u8>,
    /// 在 [`PageGlyphs::fonts`] 中的序号。
    pub font: usize,
    pub code: u32,
    pub code_len: u8,
    /// Unicode；无法映射时为 U+FFFD。
    pub text: String,
    /// 用户空间外接框 `[x0, y0, x1, y1]`。
    pub bbox: [f32; 4],
    /// 文本渲染矩阵（字形空间 1 单位 → 用户空间；已含字号、水平缩放与上标偏移）。
    pub trm: Matrix,
    /// 有效字号（用户空间）。
    pub size: f32,
    /// 前进量（用户空间，沿基线方向的长度）。
    pub advance: f32,
    pub color: Color,
    /// 在 Form XObject 中（不改写）。
    pub in_form: bool,
    /// 不可见（Tr 3 / 7，如 OCR 文字层）。
    pub invisible: bool,
    /// 基线是否接近水平（旋转、竖排的文字不参与翻译）。
    pub upright: bool,
    /// 文本状态里的 `Tc`、`Tw`、字号，用于重新绘制。
    pub char_spacing: f32,
    pub word_spacing: f32,
    pub font_size: f32,
    pub h_scale: f32,
    pub render_mode: i64,
}

impl Glyph {
    pub fn center(&self) -> (f32, f32) {
        (
            (self.bbox[0] + self.bbox[2]) / 2.0,
            (self.bbox[1] + self.bbox[3]) / 2.0,
        )
    }
    pub fn is_space(&self) -> bool {
        self.text.chars().all(char::is_whitespace)
    }
    /// 基线原点（用户空间）。
    pub fn origin(&self) -> (f32, f32) {
        (self.trm[4], self.trm[5])
    }
}

/// 页面中的一条水平细线或细长矩形（如下划线、删除线、分隔线）。
#[derive(Debug, Clone)]
pub struct Rule {
    /// 所在路径绘制操作（`f`/`f*`/`F`/`S`/`s`/`B`/`B*`/`b`/`b*`）的序号。
    pub paint_op: usize,
    /// 构成该子路径的构造操作序号（不含 `paint_op`）。
    pub ops: Vec<usize>,
    /// 该绘制操作包含的子路径总数。
    pub total_subpaths: usize,
    /// 绘制操作前是否有 `W`/`W*` 裁剪。
    pub clipped: bool,
    /// 用户空间外接框 `[x0, y0, x1, y1]`（描边时已计入线宽）。
    pub bbox: [f32; 4],
}

/// PDF 超链接目标（外部网址或文档内页跳转）。
#[derive(Debug, Clone, PartialEq)]
pub enum LinkTarget {
    Uri(String),
    /// 页内跳转：目标原页对象 ID 与 `/XYZ` 目标坐标 `(left, top)`。
    GoTo {
        page_id: ObjectId,
        left: Option<f32>,
        top: Option<f32>,
    },
}

/// 页面上的一个链接注释（`/Subtype /Link`）。
#[derive(Debug, Clone)]
pub struct PageLink {
    /// 用户空间外接框 `[x0, y0, x1, y1]`。
    pub rect: [f32; 4],
    pub target: LinkTarget,
}

/// 一页的解释结果。
pub struct PageGlyphs {
    pub ops: Vec<Operation>,
    pub glyphs: Vec<Glyph>,
    pub fonts: Vec<FontInfo>,
    /// 页面级字体资源名 → 字体对象（重新绘制公式字形时引用）。
    pub font_refs: HashMap<Vec<u8>, Object>,
    /// 页面级水平细线 / 细长矩形（用于清理被删原文的孤立下划线）。
    pub rules: Vec<Rule>,
    /// 页面上的超链接注释（`/Subtype /Link`）。
    pub links: Vec<PageLink>,
}

#[derive(Clone)]
struct GState {
    ctm: Matrix,
    line_width: f32,
    fill: Color,
    fill_space: Vec<u8>,
    // 文本状态（随 q/Q 保存）
    tc: f32,
    tw: f32,
    th: f32,
    tl: f32,
    tfs: f32,
    font: Option<usize>,
    font_res: Vec<u8>,
    rise: f32,
    tr: i64,
}

impl Default for GState {
    fn default() -> Self {
        Self {
            ctm: IDENTITY,
            line_width: 1.0,
            fill: Color::default(),
            fill_space: b"DeviceGray".to_vec(),
            tc: 0.0,
            tw: 0.0,
            th: 1.0,
            tl: 0.0,
            tfs: 0.0,
            font: None,
            font_res: vec![],
            rise: 0.0,
            tr: 0,
        }
    }
}

struct Subpath {
    ops: Vec<usize>,
    points: Vec<(f32, f32)>,
    has_curve: bool,
    is_rect: bool,
}

fn is_axis_aligned_rect(points: &[(f32, f32)], x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
    if !(4..=5).contains(&points.len()) {
        return false;
    }
    let eps = 0.2;
    points.iter().all(|&(x, y)| {
        ((x - x0).abs() <= eps || (x - x1).abs() <= eps)
            && ((y - y0).abs() <= eps || (y - y1).abs() <= eps)
    })
}

struct Interp<'a> {
    doc: &'a Document,
    fonts: Vec<FontInfo>,
    font_ids: HashMap<ObjectId, usize>,
    glyphs: Vec<Glyph>,
    rules: Vec<Rule>,
    /// 防止 Form XObject 递归引用。
    form_stack: HashSet<ObjectId>,
}

fn nums(ops: &[Object]) -> Vec<f32> {
    ops.iter().filter_map(num).collect()
}

fn resource_dict<'a>(doc: &'a Document, res: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    res.get(key)
        .ok()
        .map(|o| deref(doc, o))
        .and_then(|o| o.as_dict().ok())
}

impl<'a> Interp<'a> {
    fn font_index(&mut self, res: &Dictionary, name: &[u8]) -> Option<usize> {
        let fonts = resource_dict(self.doc, res, b"Font")?;
        let obj = fonts.get(name).ok()?;
        let (id, dict) = match obj {
            Object::Reference(id) => (Some(*id), self.doc.get_dictionary(*id).ok()?),
            Object::Dictionary(d) => (None, d),
            _ => return None,
        };
        if let Some(id) = id
            && let Some(&i) = self.font_ids.get(&id)
        {
            return Some(i);
        }
        let info = FontInfo::parse(self.doc, dict);
        self.fonts.push(info);
        let i = self.fonts.len() - 1;
        if let Some(id) = id {
            self.font_ids.insert(id, i);
        }
        Some(i)
    }

    /// 解释一段内容流。`top_op` 为 Some 时表示在 Form XObject 中（字形归到该 `Do`）。
    fn run(&mut self, ops: &[Operation], res: &Dictionary, base: Matrix, top_op: Option<usize>) {
        let mut gs = GState {
            ctm: base,
            ..GState::default()
        };
        let mut stack: Vec<GState> = vec![];
        let mut tm = IDENTITY;
        let mut tlm = IDENTITY;
        let mut subpaths: Vec<Subpath> = vec![];
        let mut has_clip = false;
        let track_paths = top_op.is_none();
        for (idx, op) in ops.iter().enumerate() {
            let o = &op.operands;
            let n = nums(o);
            match op.operator.as_str() {
                "q" => stack.push(gs.clone()),
                "Q" => {
                    if let Some(s) = stack.pop() {
                        gs = s;
                    }
                }
                "cm" if n.len() == 6 => {
                    gs.ctm = mul(&[n[0], n[1], n[2], n[3], n[4], n[5]], &gs.ctm);
                }
                "w" if !n.is_empty() => gs.line_width = n[0].abs(),
                "m" if track_paths && n.len() >= 2 => {
                    subpaths.push(Subpath {
                        ops: vec![idx],
                        points: vec![apply(&gs.ctm, n[0], n[1])],
                        has_curve: false,
                        is_rect: false,
                    });
                }
                "l" if track_paths && n.len() >= 2 => {
                    if let Some(sp) = subpaths.last_mut() {
                        sp.ops.push(idx);
                        sp.points.push(apply(&gs.ctm, n[0], n[1]));
                    }
                }
                "c" | "v" | "y" if track_paths => {
                    if let Some(sp) = subpaths.last_mut() {
                        sp.ops.push(idx);
                        sp.has_curve = true;
                    }
                }
                "h" if track_paths => {
                    if let Some(sp) = subpaths.last_mut() {
                        sp.ops.push(idx);
                    }
                }
                "re" if track_paths && n.len() >= 4 => {
                    let (x, y, w, h) = (n[0], n[1], n[2], n[3]);
                    subpaths.push(Subpath {
                        ops: vec![idx],
                        points: vec![
                            apply(&gs.ctm, x, y),
                            apply(&gs.ctm, x + w, y),
                            apply(&gs.ctm, x + w, y + h),
                            apply(&gs.ctm, x, y + h),
                        ],
                        has_curve: false,
                        is_rect: true,
                    });
                }
                "W" | "W*" if track_paths => has_clip = true,
                "n" if track_paths => {
                    subpaths.clear();
                    has_clip = false;
                }
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" if track_paths => {
                    let is_stroke =
                        matches!(op.operator.as_str(), "S" | "s" | "B" | "B*" | "b" | "b*");
                    let is_fill = matches!(
                        op.operator.as_str(),
                        "f" | "F" | "f*" | "B" | "B*" | "b" | "b*"
                    );
                    let total_subpaths = subpaths.len();
                    let sx = (gs.ctm[0] * gs.ctm[0] + gs.ctm[1] * gs.ctm[1]).sqrt();
                    let sy = (gs.ctm[2] * gs.ctm[2] + gs.ctm[3] * gs.ctm[3]).sqrt();
                    let sw = gs.line_width.max(0.2) * ((sx + sy) * 0.5);
                    for sp in subpaths.drain(..) {
                        if sp.has_curve || sp.points.len() < 2 {
                            continue;
                        }
                        let mut x0 = f32::MAX;
                        let mut y0 = f32::MAX;
                        let mut x1 = f32::MIN;
                        let mut y1 = f32::MIN;
                        for &(px, py) in &sp.points {
                            x0 = x0.min(px);
                            y0 = y0.min(py);
                            x1 = x1.max(px);
                            y1 = y1.max(py);
                        }
                        let ok = if is_fill {
                            sp.is_rect || is_axis_aligned_rect(&sp.points, x0, y0, x1, y1)
                        } else {
                            // 仅描边：单条水平线段或细矩形
                            (sp.points.len() <= 3 && (y1 - y0) <= 0.5)
                                || (sp.is_rect && (y1 - y0) <= 2.5)
                        };
                        if !ok {
                            continue;
                        }
                        if is_stroke {
                            y0 -= sw * 0.5;
                            y1 += sw * 0.5;
                        }
                        let h = y1 - y0;
                        let w = x1 - x0;
                        if h > 0.0 && h <= 4.0 && w >= h && w >= 1.0 {
                            self.rules.push(Rule {
                                paint_op: idx,
                                ops: sp.ops,
                                total_subpaths,
                                clipped: has_clip,
                                bbox: [x0, y0, x1, y1],
                            });
                        }
                    }
                    has_clip = false;
                }
                "BT" => {
                    tm = IDENTITY;
                    tlm = IDENTITY;
                }
                "Tc" if !n.is_empty() => gs.tc = n[0],
                "Tw" if !n.is_empty() => gs.tw = n[0],
                "Tz" if !n.is_empty() => gs.th = n[0] / 100.0,
                "TL" if !n.is_empty() => gs.tl = n[0],
                "Ts" if !n.is_empty() => gs.rise = n[0],
                "Tr" if !n.is_empty() => gs.tr = n[0] as i64,
                "Tf" if o.len() == 2 => {
                    if let Ok(name) = o[0].as_name() {
                        gs.font = self.font_index(res, name);
                        gs.font_res = name.to_vec();
                    }
                    gs.tfs = num(&o[1]).unwrap_or(0.0);
                }
                "Td" if n.len() == 2 => {
                    tlm = mul(&[1.0, 0.0, 0.0, 1.0, n[0], n[1]], &tlm);
                    tm = tlm;
                }
                "TD" if n.len() == 2 => {
                    gs.tl = -n[1];
                    tlm = mul(&[1.0, 0.0, 0.0, 1.0, n[0], n[1]], &tlm);
                    tm = tlm;
                }
                "Tm" if n.len() == 6 => {
                    tlm = [n[0], n[1], n[2], n[3], n[4], n[5]];
                    tm = tlm;
                }
                "T*" => {
                    tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -gs.tl], &tlm);
                    tm = tlm;
                }
                "Tj" | "'" | "\"" | "TJ" => {
                    if op.operator == "'" || op.operator == "\"" {
                        if op.operator == "\"" && n.len() >= 2 {
                            gs.tw = n[0];
                            gs.tc = n[1];
                        }
                        tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -gs.tl], &tlm);
                        tm = tlm;
                    }
                    let parts: Vec<&Object> = match op.operator.as_str() {
                        "TJ" => o
                            .first()
                            .and_then(|a| a.as_array().ok())
                            .map(|a| a.iter().collect())
                            .unwrap_or_default(),
                        _ => o.last().into_iter().collect(),
                    };
                    self.show(
                        &parts,
                        &gs,
                        &mut tm,
                        top_op.unwrap_or(idx),
                        top_op.is_some(),
                    );
                }
                // 填充颜色
                "g" if !n.is_empty() => {
                    gs.fill = Color::Gray(n[0]);
                    gs.fill_space = b"DeviceGray".to_vec();
                }
                "rg" if n.len() == 3 => {
                    gs.fill = Color::Rgb(n[0], n[1], n[2]);
                    gs.fill_space = b"DeviceRGB".to_vec();
                }
                "k" if n.len() == 4 => {
                    gs.fill = Color::Cmyk(n[0], n[1], n[2], n[3]);
                    gs.fill_space = b"DeviceCMYK".to_vec();
                }
                "cs" => {
                    if let Some(Ok(name)) = o.first().map(Object::as_name) {
                        gs.fill_space = name.to_vec();
                        gs.fill = match name {
                            b"DeviceRGB" => Color::Rgb(0.0, 0.0, 0.0),
                            b"DeviceCMYK" => Color::Cmyk(0.0, 0.0, 0.0, 1.0),
                            b"DeviceGray" => Color::Gray(0.0),
                            _ => Color::Other(vec![op.clone()]),
                        };
                    }
                }
                "sc" | "scn" => {
                    gs.fill = match (gs.fill_space.as_slice(), n.len()) {
                        (b"DeviceGray", 1) => Color::Gray(n[0]),
                        (b"DeviceRGB", 3) => Color::Rgb(n[0], n[1], n[2]),
                        (b"DeviceCMYK", 4) => Color::Cmyk(n[0], n[1], n[2], n[3]),
                        // ICCBased 等按分量数近似为设备颜色
                        (_, 1) => Color::Gray(n[0]),
                        (_, 3) => Color::Rgb(n[0], n[1], n[2]),
                        (_, 4) => Color::Cmyk(n[0], n[1], n[2], n[3]),
                        _ => Color::Other(vec![
                            Operation::new("cs", vec![Object::Name(gs.fill_space.clone())]),
                            op.clone(),
                        ]),
                    };
                }
                "Do" => {
                    if let Some(Ok(name)) = o.first().map(Object::as_name) {
                        self.form(res, name, &gs, top_op.unwrap_or(idx));
                    }
                }
                _ => {}
            }
        }
    }

    fn form(&mut self, res: &Dictionary, name: &[u8], gs: &GState, op_idx: usize) {
        let Some(xobjs) = resource_dict(self.doc, res, b"XObject") else {
            return;
        };
        let Ok(Object::Reference(id)) = xobjs.get(name) else {
            return;
        };
        let id = *id;
        let Ok(Object::Stream(s)) = self.doc.get_object(id) else {
            return;
        };
        if s.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Form")
            || !self.form_stack.insert(id)
        {
            return;
        }
        let matrix = s
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|o| o.as_array().ok())
            .map(|a| nums(a))
            .filter(|v| v.len() == 6)
            .map(|v| [v[0], v[1], v[2], v[3], v[4], v[5]])
            .unwrap_or(IDENTITY);
        let data = s
            .decompressed_content()
            .unwrap_or_else(|_| s.content.clone());
        if let Ok(content) = Content::decode(&data) {
            let own_res = s
                .dict
                .get(b"Resources")
                .ok()
                .map(|o| deref(self.doc, o))
                .and_then(|o| o.as_dict().ok())
                .cloned();
            let r = own_res.unwrap_or_else(|| res.clone());
            self.run(&content.operations, &r, mul(&matrix, &gs.ctm), Some(op_idx));
        }
        self.form_stack.remove(&id);
    }

    fn show(
        &mut self,
        parts: &[&Object],
        gs: &GState,
        tm: &mut Matrix,
        op_idx: usize,
        in_form: bool,
    ) {
        let Some(fi) = gs.font else {
            return;
        };
        let mut sub = 0;
        for part in parts {
            match part {
                Object::String(bytes, _) => {
                    let codes = self.fonts[fi].codes(bytes);
                    for (code, len) in codes {
                        let font = &self.fonts[fi];
                        let w0 = font.width(code) * font.scale;
                        let single_space = len == 1 && code == 32;
                        let tx =
                            (w0 * gs.tfs + gs.tc + if single_space { gs.tw } else { 0.0 }) * gs.th;
                        // 文本渲染矩阵
                        let trm = mul(
                            &mul(&[gs.tfs * gs.th, 0.0, 0.0, gs.tfs, 0.0, gs.rise], tm),
                            &gs.ctm,
                        );
                        let w_em = w0; // 以 em 计的字宽（文本空间，字号为 1）
                        let (asc, desc) = (font.ascent / 1000.0, font.descent / 1000.0);
                        let corners = [
                            apply(&trm, 0.0, desc),
                            apply(&trm, w_em, desc),
                            apply(&trm, 0.0, asc),
                            apply(&trm, w_em, asc),
                        ];
                        let xs = corners.map(|c| c.0);
                        let ys = corners.map(|c| c.1);
                        let bbox = [
                            xs.iter().copied().fold(f32::MAX, f32::min),
                            ys.iter().copied().fold(f32::MAX, f32::min),
                            xs.iter().copied().fold(f32::MIN, f32::max),
                            ys.iter().copied().fold(f32::MIN, f32::max),
                        ];
                        // 水平基线（允许伪斜体水平倾斜 c / d ≤ 0.6，仍排除竖排/旋转文字）
                        let upright = trm[0] > 0.0
                            && trm[3] > 0.0
                            && trm[1].abs() < 0.05 * trm[0].abs()
                            && trm[2].abs() <= 0.6 * trm[3].abs();
                        let size = if upright {
                            trm[3]
                        } else {
                            (trm[2] * trm[2] + trm[3] * trm[3]).sqrt()
                        };
                        let adv_vec = {
                            let m = mul(&[tx, 0.0, 0.0, 0.0, 0.0, 0.0], tm);
                            let m = mul(&m, &gs.ctm);
                            (m[0] * m[0] + m[1] * m[1]).sqrt()
                        };
                        let text = font.unicode(code, len).unwrap_or_else(|| "\u{fffd}".into());
                        self.glyphs.push(Glyph {
                            op: op_idx,
                            sub,
                            font_res: gs.font_res.clone(),
                            font: fi,
                            code,
                            code_len: len,
                            text,
                            bbox,
                            trm,
                            size,
                            advance: adv_vec,
                            color: gs.fill.clone(),
                            in_form,
                            invisible: gs.tr == 3 || gs.tr == 7,
                            upright: upright && !font.vertical,
                            char_spacing: gs.tc,
                            word_spacing: gs.tw,
                            font_size: gs.tfs,
                            h_scale: gs.th,
                            render_mode: gs.tr,
                        });
                        sub += 1;
                        *tm = mul(&[1.0, 0.0, 0.0, 1.0, tx, 0.0], tm);
                    }
                }
                other => {
                    if let Some(adj) = num(other) {
                        let tx = -adj / 1000.0 * gs.tfs * gs.th;
                        *tm = mul(&[1.0, 0.0, 0.0, 1.0, tx, 0.0], tm);
                    }
                }
            }
        }
    }
}

/// 页面资源（含继承）。
pub fn page_resources(doc: &Document, page_id: ObjectId) -> Dictionary {
    let mut out = Dictionary::new();
    if let Ok((own, inherited)) = doc.get_page_resources(page_id) {
        // 继承的在前，页面自己的覆盖
        for id in inherited.iter().rev() {
            if let Ok(d) = doc.get_dictionary(*id) {
                merge(&mut out, d);
            }
        }
        if let Some(d) = own {
            merge(&mut out, d);
        }
    }
    out
}

fn merge(out: &mut Dictionary, d: &Dictionary) {
    for (k, v) in d.iter() {
        out.set(k.clone(), v.clone());
    }
}

fn parse_dest(doc: &Document, obj: &Object) -> Option<LinkTarget> {
    let obj = deref(doc, obj);
    let arr = match obj {
        Object::Array(a) => a,
        Object::Dictionary(d) => deref(doc, d.get(b"D").ok()?).as_array().ok()?,
        _ => return None,
    };
    let page_id = arr.first()?.as_reference().ok()?;
    let kind = arr.get(1).and_then(|o| o.as_name().ok());
    let (left, top) = match kind {
        Some(b"XYZ") => (arr.get(2).and_then(num), arr.get(3).and_then(num)),
        Some(b"FitH" | b"FitBH") => (None, arr.get(2).and_then(num)),
        Some(b"FitR") => (arr.get(2).and_then(num), arr.get(5).and_then(num)),
        _ => (None, None),
    };
    Some(LinkTarget::GoTo { page_id, left, top })
}

fn walk_name_tree(doc: &Document, node: &Dictionary, out: &mut HashMap<Vec<u8>, LinkTarget>) {
    if let Ok(names) = node.get(b"Names").map(|o| deref(doc, o))
        && let Ok(arr) = names.as_array()
    {
        for pair in arr.chunks(2) {
            if let [k, v] = pair
                && let Ok(key) = k.as_str()
                && let Some(t) = parse_dest(doc, v)
            {
                out.insert(key.to_vec(), t);
            }
        }
    }
    if let Ok(kids) = node.get(b"Kids").map(|o| deref(doc, o))
        && let Ok(arr) = kids.as_array()
    {
        for kid in arr {
            if let Ok(d) = deref(doc, kid).as_dict() {
                walk_name_tree(doc, d, out);
            }
        }
    }
}

/// 读取文档级命名跳转目标（Catalog `/Dests` 字典与 `/Names/Dests` 名称树）。
pub fn named_dests(doc: &Document) -> HashMap<Vec<u8>, LinkTarget> {
    let mut out = HashMap::new();
    let Ok(cat) = doc.catalog() else {
        return out;
    };
    if let Ok(dests) = cat.get(b"Dests").map(|o| deref(doc, o))
        && let Ok(d) = dests.as_dict()
    {
        for (k, v) in d.iter() {
            if let Some(t) = parse_dest(doc, v) {
                out.insert(k.clone(), t);
            }
        }
    }
    if let Ok(names) = cat.get(b"Names").map(|o| deref(doc, o))
        && let Ok(nd) = names.as_dict()
        && let Ok(dests) = nd.get(b"Dests").map(|o| deref(doc, o))
        && let Ok(tree) = dests.as_dict()
    {
        walk_name_tree(doc, tree, &mut out);
    }
    out
}

fn resolve_dest(
    doc: &Document,
    obj: &Object,
    dests: &HashMap<Vec<u8>, LinkTarget>,
) -> Option<LinkTarget> {
    let obj = deref(doc, obj);
    match obj {
        Object::Name(n) => dests.get(n).cloned(),
        Object::String(s, _) => dests.get(s).cloned(),
        _ => parse_dest(doc, obj),
    }
}

/// 提取一页的 `/Link` 注释。
pub fn extract_links(
    doc: &Document,
    page_id: ObjectId,
    dests: &HashMap<Vec<u8>, LinkTarget>,
) -> Vec<PageLink> {
    let mut out = vec![];
    let Ok(page) = doc.get_dictionary(page_id) else {
        return out;
    };
    let Ok(annots) = page.get(b"Annots").map(|o| deref(doc, o)) else {
        return out;
    };
    let Ok(arr) = annots.as_array() else {
        return out;
    };
    for item in arr {
        let Ok(d) = deref(doc, item).as_dict() else {
            continue;
        };
        if d.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Link") {
            continue;
        }
        let Ok(r_arr) = d
            .get(b"Rect")
            .map(|o| deref(doc, o))
            .and_then(Object::as_array)
        else {
            continue;
        };
        let r = nums(r_arr);
        if r.len() != 4 {
            continue;
        }
        let rect = [
            r[0].min(r[2]),
            r[1].min(r[3]),
            r[0].max(r[2]),
            r[1].max(r[3]),
        ];
        let target = if let Ok(a) = d.get(b"A").map(|o| deref(doc, o)).and_then(Object::as_dict) {
            match a.get(b"S").and_then(Object::as_name).ok() {
                Some(b"URI") => a
                    .get(b"URI")
                    .map(|o| deref(doc, o))
                    .and_then(Object::as_str)
                    .ok()
                    .map(|s| LinkTarget::Uri(String::from_utf8_lossy(s).into_owned())),
                Some(b"GoTo") => a.get(b"D").ok().and_then(|o| resolve_dest(doc, o, dests)),
                _ => None,
            }
        } else {
            d.get(b"Dest")
                .ok()
                .and_then(|o| resolve_dest(doc, o, dests))
        };
        if let Some(target) = target {
            out.push(PageLink { rect, target });
        }
    }
    out
}

/// 解释一页（传入预先解析的命名跳转表以避免重复遍历）。
pub fn extract_with_dests(
    doc: &Document,
    page_id: ObjectId,
    dests: &HashMap<Vec<u8>, LinkTarget>,
) -> PageGlyphs {
    let data = doc.get_page_content(page_id);
    let ops = Content::decode(&data)
        .map(|c| c.operations)
        .unwrap_or_default();
    let res = page_resources(doc, page_id);
    let mut it = Interp {
        doc,
        fonts: vec![],
        font_ids: HashMap::new(),
        glyphs: vec![],
        rules: vec![],
        form_stack: HashSet::new(),
    };
    it.run(&ops, &res, IDENTITY, None);
    let font_refs = resource_dict(doc, &res, b"Font")
        .map(|d| d.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let links = extract_links(doc, page_id, dests);
    PageGlyphs {
        ops,
        glyphs: it.glyphs,
        fonts: it.fonts,
        font_refs,
        rules: it.rules,
        links,
    }
}

/// 解释一页。
pub fn extract(doc: &Document, page_id: ObjectId) -> PageGlyphs {
    extract_with_dests(doc, page_id, &named_dests(doc))
}

/// 删除指定字形后的内容流操作。`remove` 为 (操作序号, 字形序号)；只改写页面级文字操作。
pub fn rewrite(pg: &PageGlyphs, remove: &HashSet<(usize, usize)>) -> Vec<Operation> {
    rewrite_with_rules(pg, remove, &HashSet::new())
}

/// 删除指定字形与指定水平细线（如下划线）后的内容流操作。
///
/// - 整条绘制操作下的全部子路径都要删除时，将绘制操作改为 `n`（保留可能存在的 `W`/`W*` 裁剪）；
/// - 仅删除部分子路径且无裁剪时，移除对应子路径的构造操作，保留其余子路径。
pub fn rewrite_with_rules(
    pg: &PageGlyphs,
    remove: &HashSet<(usize, usize)>,
    remove_rules: &HashSet<usize>,
) -> Vec<Operation> {
    let mut noop_paint: HashSet<usize> = HashSet::new();
    let mut skip_ops: HashSet<usize> = HashSet::new();
    if !remove_rules.is_empty() {
        let mut by_paint: HashMap<usize, Vec<&Rule>> = HashMap::new();
        for &ri in remove_rules {
            if let Some(r) = pg.rules.get(ri) {
                by_paint.entry(r.paint_op).or_default().push(r);
            }
        }
        for (paint_op, list) in by_paint {
            let total = list[0].total_subpaths;
            let clipped = list[0].clipped;
            if list.len() >= total {
                noop_paint.insert(paint_op);
            } else if !clipped {
                for r in list {
                    skip_ops.extend(&r.ops);
                }
            }
        }
    }
    // 按操作分组：哪些字形要删
    let mut by_op: HashMap<usize, Vec<&Glyph>> = HashMap::new();
    for g in &pg.glyphs {
        if !g.in_form && remove.contains(&(g.op, g.sub)) {
            by_op.entry(g.op).or_default().push(g);
        }
    }
    let mut out = Vec::with_capacity(pg.ops.len());
    for (idx, op) in pg.ops.iter().enumerate() {
        if skip_ops.contains(&idx) {
            continue;
        }
        if noop_paint.contains(&idx) {
            out.push(Operation::new("n", vec![]));
            continue;
        }
        let Some(gl) = by_op.get(&idx) else {
            out.push(op.clone());
            continue;
        };
        let removed: HashSet<usize> = gl.iter().map(|g| g.sub).collect();
        // 所有字形共享同一文本状态（同一操作内不变）
        let g0 = gl[0];
        let font = &pg.fonts[g0.font];
        let tfs = g0.font_size;
        let (array, prefix): (Vec<Object>, Vec<Operation>) = match op.operator.as_str() {
            "TJ" => (
                op.operands
                    .first()
                    .and_then(|a| a.as_array().ok())
                    .cloned()
                    .unwrap_or_default(),
                vec![],
            ),
            "Tj" => (op.operands.last().cloned().into_iter().collect(), vec![]),
            "'" => (
                op.operands.last().cloned().into_iter().collect(),
                vec![Operation::new("T*", vec![])],
            ),
            "\"" => (
                op.operands.last().cloned().into_iter().collect(),
                vec![
                    Operation::new("Tw", vec![op.operands[0].clone()]),
                    Operation::new("Tc", vec![op.operands[1].clone()]),
                    Operation::new("T*", vec![]),
                ],
            ),
            _ => {
                out.push(op.clone());
                continue;
            }
        };
        if tfs == 0.0 {
            out.push(op.clone());
            continue;
        }
        let mut new_arr: Vec<Object> = vec![];
        let mut pending = 0.0f32; // 累积的位移（TJ 数字，千分之一文本空间单位）
        let mut buf: Vec<u8> = vec![];
        let mut sub = 0usize;
        let flush = |new_arr: &mut Vec<Object>, buf: &mut Vec<u8>, pending: &mut f32| {
            if !buf.is_empty() {
                new_arr.push(Object::String(
                    std::mem::take(buf),
                    lopdf::StringFormat::Hexadecimal,
                ));
            }
            if *pending != 0.0 {
                new_arr.push(Object::Real(*pending));
                *pending = 0.0;
            }
        };
        for part in &array {
            match part {
                Object::String(bytes, _) => {
                    let mut i = 0;
                    for (code, len) in font.codes(bytes) {
                        let raw = &bytes[i..i + len as usize];
                        i += len as usize;
                        if removed.contains(&sub) {
                            let w0 = font.width(code) * font.scale;
                            let ws = if len == 1 && code == 32 {
                                g0.word_spacing
                            } else {
                                0.0
                            };
                            let disp = w0 * tfs + g0.char_spacing + ws;
                            if !buf.is_empty() {
                                new_arr.push(Object::String(
                                    std::mem::take(&mut buf),
                                    lopdf::StringFormat::Hexadecimal,
                                ));
                            }
                            pending += -disp * 1000.0 / tfs;
                        } else {
                            if pending != 0.0 {
                                if !buf.is_empty() {
                                    new_arr.push(Object::String(
                                        std::mem::take(&mut buf),
                                        lopdf::StringFormat::Hexadecimal,
                                    ));
                                }
                                new_arr.push(Object::Real(pending));
                                pending = 0.0;
                            }
                            buf.extend_from_slice(raw);
                        }
                        sub += 1;
                    }
                }
                other => {
                    if let Some(v) = num(other) {
                        flush(&mut new_arr, &mut buf, &mut pending);
                        pending += v;
                    }
                }
            }
        }
        flush(&mut new_arr, &mut buf, &mut pending);
        out.extend(prefix);
        out.push(Operation::new("TJ", vec![Object::Array(new_arr)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Stream, dictionary};

    /// 一页：Helvetica 风格的简单字体（全部字宽 500），两段文字。
    fn sample() -> (Document, ObjectId) {
        let mut doc = Document::with_version("1.5");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Test-Regular",
            "FirstChar" => 32,
            "Widths" => (32..127).map(|_| Object::Integer(500)).collect::<Vec<_>>(),
            "Encoding" => "WinAnsiEncoding",
        });
        let math_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "ABCDEF+CMMI10",
            "FirstChar" => 32,
            "Widths" => (32..127).map(|_| Object::Integer(600)).collect::<Vec<_>>(),
            "Encoding" => "WinAnsiEncoding",
        });
        let content = b"BT /F1 10 Tf 1 0 0 1 100 700 Tm (Hi ) Tj /F2 10 Tf (x) Tj /F1 10 Tf [(ok) -500 (!)] TJ ET\nq 2 0 0 2 0 0 cm BT /F1 5 Tf 10 10 Td (A) Tj ET Q".to_vec();
        let cid = doc.add_object(Stream::new(Dictionary::new(), content));
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => cid,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id, "F2" => math_id } },
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        (doc, page_id)
    }

    #[test]
    fn extracts_positions_and_text() {
        let (doc, page) = sample();
        let pg = extract(&doc, page);
        let text: String = pg.glyphs.iter().map(|g| g.text.as_str()).collect();
        assert_eq!(text, "Hi xok!A");
        // H 在 (100,700)，宽 5；x 在 115
        let h = &pg.glyphs[0];
        assert!((h.trm[4] - 100.0).abs() < 1e-3 && (h.trm[5] - 700.0).abs() < 1e-3);
        assert!((h.bbox[2] - h.bbox[0] - 5.0).abs() < 1e-3);
        let x = &pg.glyphs[3];
        assert!((x.trm[4] - 115.0).abs() < 1e-3, "{:?}", x.trm);
        assert!(pg.fonts[x.font].math);
        // TJ 中 -500 → 右移 5：“!” 在 121 + 5 + 5 + 5 = 136
        let bang = &pg.glyphs[6];
        assert!((bang.trm[4] - 136.0).abs() < 1e-3, "{:?}", bang.trm);
        // cm 2 倍：A 在 (20,20)，字号 10
        let a = &pg.glyphs[7];
        assert!((a.trm[4] - 20.0).abs() < 1e-3 && (a.size - 10.0).abs() < 1e-3);
    }

    #[test]
    fn rewrite_keeps_remaining_glyph_positions() {
        let (mut doc, page) = sample();
        let pg = extract(&doc, page);
        // 删掉 “ok”，保留 “!”
        let remove: HashSet<_> = pg
            .glyphs
            .iter()
            .filter(|g| g.text == "o" || g.text == "k")
            .map(|g| (g.op, g.sub))
            .collect();
        let ops = rewrite(&pg, &remove);
        let bytes = Content { operations: ops }.encode().unwrap();
        doc.change_page_content(page, bytes).unwrap();
        let pg2 = extract(&doc, page);
        let text: String = pg2.glyphs.iter().map(|g| g.text.as_str()).collect();
        assert_eq!(text, "Hi x!A");
        let bang = pg2.glyphs.iter().find(|g| g.text == "!").unwrap();
        assert!((bang.trm[4] - 136.0).abs() < 1e-3, "{:?}", bang.trm);
    }

    #[test]
    fn extracts_and_removes_underline_rules() {
        let mut doc = Document::with_version("1.5");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Test-Regular",
            "FirstChar" => 32,
            "Widths" => (32..127).map(|_| Object::Integer(500)).collect::<Vec<_>>(),
            "Encoding" => "WinAnsiEncoding",
        });
        // 包含：1) 填充细矩形下划线（re f）；2) 描边下划线（m l S）；3) 合并路径中的两条线（删其一留其一）
        let content = concat!(
            "BT /F1 10 Tf 1 0 0 1 100 700 Tm (Link) Tj ET\n",
            "0 0 1 rg 100 698 20 0.8 re f\n",
            "0.6 w 100 680 m 140 680 l S\n",
            "100 660 20 0.8 re 100 600 400 1 re f\n",
        )
        .as_bytes()
        .to_vec();
        let cid = doc.add_object(Stream::new(Dictionary::new(), content));
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => cid,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);

        let pg = extract(&doc, page_id);
        assert_eq!(pg.rules.len(), 4);
        // 删掉前 3 条细线（填充矩形、描边线、合并路径里的第一条），保留第 4 条页宽分隔线
        let remove_rules: HashSet<usize> = [0, 1, 2].into_iter().collect();
        let ops = rewrite_with_rules(&pg, &HashSet::new(), &remove_rules);
        let bytes = Content { operations: ops }.encode().unwrap();
        doc.change_page_content(page_id, bytes).unwrap();
        let pg2 = extract(&doc, page_id);
        assert_eq!(pg2.rules.len(), 1);
        assert!((pg2.rules[0].bbox[2] - pg2.rules[0].bbox[0] - 400.0).abs() < 1e-2);
    }

    #[test]
    fn handles_synthetic_italic_shear_and_synthetic_bold() {
        let mut doc = Document::with_version("1.5");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Test-Regular",
            "FirstChar" => 32,
            "Widths" => (32..127).map(|_| Object::Integer(500)).collect::<Vec<_>>(),
            "Encoding" => "WinAnsiEncoding",
        });
        // 1) 水平倾斜伪斜体（11.04 0 3.68 11.04）应视为 upright 且字号为 11.04
        // 2) 2 Tr 描边伪粗体应记录 render_mode == 2
        // 3) 90° 旋转竖排文字（0 11 -11 0）仍应为 upright == false
        let content = concat!(
            "BT /F1 1 Tf 11.04 0 3.68 11.04 100 700 Tm (not) Tj ET\n",
            "BT /F1 1 Tf 2 Tr 11 0 0 11 100 680 Tm (B) Tj ET\n",
            "BT /F1 1 Tf 0 11 -11 0 50 500 Tm (V) Tj ET\n",
        )
        .as_bytes()
        .to_vec();
        let cid = doc.add_object(Stream::new(Dictionary::new(), content));
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => cid,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);

        let pg = extract(&doc, page_id);
        let n_glyph = pg.glyphs.iter().find(|g| g.text == "n").unwrap();
        assert!(n_glyph.upright);
        assert!((n_glyph.size - 11.04).abs() < 1e-2);
        let b_glyph = pg.glyphs.iter().find(|g| g.text == "B").unwrap();
        assert_eq!(b_glyph.render_mode, 2);
        let v_glyph = pg.glyphs.iter().find(|g| g.text == "V").unwrap();
        assert!(!v_glyph.upright);
    }
}
