//! 译文字体：从系统或用户指定的字体文件取字形度量，子集化后以 CID 字体嵌入 PDF。
//!
//! - TrueType 轮廓：`CIDFontType2` + `FontFile2`，`CIDToGIDMap /Identity`。
//! - CFF 轮廓（如思源 / Noto CJK 的 OTF）：`CIDFontType0` + `FontFile3 /OpenType`。
//!
//! 子集化后字形编号重排（subsetter），内容流里直接用新编号作为 2 字节字码（Identity-H），
//! 并写 ToUnicode 以便复制和搜索译文。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use subsetter::GlyphRemapper;

use crate::TranslateError;

/// 一个已加载的字体文件。
pub struct FontFile {
    pub name: String,
    data: Vec<u8>,
    index: u32,
    pub units_per_em: f32,
    /// 上伸 / 下伸（em）。
    pub ascent: f32,
    pub descent: f32,
    cff: bool,
    cache: Mutex<HashMap<char, Option<(u16, f32)>>>,
}

impl FontFile {
    pub fn load(path: &Path, index: u32) -> Result<Self, TranslateError> {
        let data = std::fs::read(path)
            .map_err(|e| TranslateError::Font(format!("无法读取字体 {}：{e}", path.display())))?;
        let face = ttf_parser::Face::parse(&data, index)
            .map_err(|e| TranslateError::Font(format!("字体无法解析 {}：{e}", path.display())))?;
        let upem = face.units_per_em() as f32;
        let name = face
            .names()
            .into_iter()
            .find(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME)
            .and_then(|n| n.to_string())
            .unwrap_or_else(|| "AnyToolsFont".into())
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect::<String>();
        let ascent = face.ascender() as f32 / upem;
        let descent = face.descender() as f32 / upem;
        let cff = face.tables().cff.is_some();
        Ok(Self {
            name: if name.is_empty() {
                "AnyToolsFont".into()
            } else {
                name
            },
            data,
            index,
            units_per_em: upem,
            ascent,
            descent,
            cff,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// 字形编号与前进宽度（em）；字体里没有该字时为 `None`。
    pub fn glyph(&self, c: char) -> Option<(u16, f32)> {
        if let Ok(cache) = self.cache.lock()
            && let Some(v) = cache.get(&c)
        {
            return *v;
        }
        let v = ttf_parser::Face::parse(&self.data, self.index)
            .ok()
            .and_then(|f| {
                let gid = f.glyph_index(c)?;
                let adv = f.glyph_hor_advance(gid).unwrap_or(0) as f32 / self.units_per_em;
                Some((gid.0, adv))
            });
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(c, v);
        }
        v
    }
}

/// 译文字体组：主字体 + 后备字体（主字体缺字时使用）。
///
/// 当选项为 `auto` 且目标语言为中日韩时，同时加载衬线（宋体 + Times）与无衬线（黑体/雅黑 + Arial），
/// 排版时按原段落字体风格自动匹配。
pub struct FontSet {
    pub fonts: Vec<FontFile>,
    /// 衬线西文字体序号。
    pub latin: Option<usize>,
    /// 无衬线主字体序号（仅 `auto` 模式加载）。
    pub sans_cjk: Option<usize>,
    /// 无衬线西文字体序号（仅 `auto` 模式加载）。
    pub sans_latin: Option<usize>,
}

/// 用西文字体排的字符：ASCII 可见字符与拉丁字母扩展（不含全角标点、弯引号）。
fn latin_char(c: char) -> bool {
    (c.is_ascii_graphic() || c == ' ') || ('\u{00C0}'..='\u{024F}').contains(&c)
}

/// 排版用的一段同字体文字。
#[derive(Debug, Clone)]
pub struct Shaped {
    pub font: usize,
    pub gids: Vec<u16>,
    pub chars: Vec<char>,
    /// 各字前进宽度（em）。
    pub advances: Vec<f32>,
}

impl FontSet {
    /// 字宽（em）与所用字体；所有字体都缺字时用主字体的 .notdef，宽度取 0.5 em。
    pub fn measure(&self, c: char) -> (usize, u16, f32) {
        self.measure_style(c, false)
    }

    /// 按风格（无衬线 / 衬线）度量字宽与所用字体。
    pub fn measure_style(&self, c: char, sans: bool) -> (usize, u16, f32) {
        if latin_char(c) {
            let lat = if sans {
                self.sans_latin.or(self.latin)
            } else {
                self.latin
            };
            if let Some(l) = lat
                && let Some((g, a)) = self.fonts[l].glyph(c)
            {
                return (l, g, a);
            }
        }
        if sans
            && let Some(sc) = self.sans_cjk
            && let Some((g, a)) = self.fonts[sc].glyph(c)
        {
            return (sc, g, a);
        }
        for (i, f) in self.fonts.iter().enumerate() {
            if let Some((g, a)) = f.glyph(c) {
                return (i, g, a);
            }
        }
        let w = if c.is_whitespace() { 0.25 } else { 0.5 };
        (0, 0, w)
    }

    pub fn width(&self, s: &str) -> f32 {
        self.width_style(s, false)
    }

    pub fn width_style(&self, s: &str, sans: bool) -> f32 {
        s.chars().map(|c| self.measure_style(c, sans).2).sum()
    }

    /// 按字体切分。
    pub fn shape(&self, s: &str) -> Vec<Shaped> {
        self.shape_style(s, false)
    }

    /// 按风格与字体切分。
    pub fn shape_style(&self, s: &str, sans: bool) -> Vec<Shaped> {
        let mut out: Vec<Shaped> = vec![];
        for c in s.chars() {
            let (f, g, a) = self.measure_style(c, sans);
            match out.last_mut() {
                Some(r) if r.font == f => {
                    r.gids.push(g);
                    r.chars.push(c);
                    r.advances.push(a);
                }
                _ => out.push(Shaped {
                    font: f,
                    gids: vec![g],
                    chars: vec![c],
                    advances: vec![a],
                }),
            }
        }
        out
    }

    pub fn ascent(&self) -> f32 {
        self.fonts.first().map(|f| f.ascent).unwrap_or(0.88)
    }
    pub fn descent(&self) -> f32 {
        self.fonts.first().map(|f| f.descent).unwrap_or(-0.12)
    }
}

/// 目标语言是否为中日韩。
pub fn is_cjk_lang(lang: &str) -> bool {
    let l = lang.to_ascii_lowercase();
    l.starts_with("zh") || l.starts_with("ja") || l.starts_with("ko")
}

fn system_font_dirs() -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(w) = std::env::var_os("WINDIR") {
        v.push(PathBuf::from(w).join("Fonts"));
    }
    if let Some(l) = std::env::var_os("LOCALAPPDATA") {
        v.push(PathBuf::from(l).join("Microsoft/Windows/Fonts"));
    }
    v.push("/System/Library/Fonts".into());
    v.push("/Library/Fonts".into());
    v.push("/usr/share/fonts".into());
    v
}

fn find_font(names: &[&str]) -> Option<PathBuf> {
    for dir in system_font_dirs() {
        for n in names {
            let p = dir.join(n);
            if p.is_file() {
                return Some(p);
            }
            // Linux 字体在子目录里
            if dir.starts_with("/usr") {
                for sub in [
                    "opentype/noto",
                    "truetype/noto",
                    "noto-cjk",
                    "opentype",
                    "truetype",
                ] {
                    let p = dir.join(sub).join(n);
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

/// 按选项选择字体：`auto` / `serif` / `sans`，或字体文件路径（.ttc 取第一个字体）。
pub fn choose(spec: &str, target_lang: &str) -> Result<FontSet, TranslateError> {
    let spec = spec.trim();
    let cjk = is_cjk_lang(target_lang);
    let mut fonts = vec![];
    if !spec.is_empty() && !matches!(spec, "auto" | "serif" | "sans") {
        fonts.push(FontFile::load(Path::new(spec), 0)?);
    }
    let sans = spec == "sans";
    let lists: Vec<&[&str]> = match (cjk, sans) {
        (true, false) => vec![
            &[
                "simsun.ttc",
                "Songti.ttc",
                "NotoSerifCJK-Regular.ttc",
                "NotoSerifCJKsc-Regular.otf",
            ],
            &["msyh.ttc", "PingFang.ttc", "NotoSansCJK-Regular.ttc"],
        ],
        (true, true) => vec![
            &[
                "msyh.ttc",
                "PingFang.ttc",
                "NotoSansCJK-Regular.ttc",
                "NotoSansCJKsc-Regular.otf",
            ],
            &["simsun.ttc", "NotoSerifCJK-Regular.ttc"],
        ],
        (false, false) => vec![
            &[
                "times.ttf",
                "Times New Roman.ttf",
                "DejaVuSerif.ttf",
                "NotoSerif-Regular.ttf",
            ],
            &["msyh.ttc", "simsun.ttc", "NotoSansCJK-Regular.ttc"],
        ],
        (false, true) => vec![
            &[
                "arial.ttf",
                "Arial.ttf",
                "DejaVuSans.ttf",
                "NotoSans-Regular.ttf",
            ],
            &["msyh.ttc", "NotoSansCJK-Regular.ttc"],
        ],
    };
    for names in lists {
        if let Some(p) = find_font(names)
            && let Ok(f) = FontFile::load(&p, 0)
        {
            fonts.push(f);
        }
    }
    if fonts.is_empty() {
        return Err(TranslateError::Font(
            "找不到可用的译文字体，请在选项中指定字体文件".into(),
        ));
    }
    // 中日韩译文：西文字符用衬线 / 无衬线西文字体；auto 模式下同时准备无衬线字体组
    let mut latin = None;
    let mut sans_cjk = None;
    let mut sans_latin = None;
    let auto_mode = spec.is_empty() || spec == "auto";
    if cjk {
        if auto_mode && fonts.len() >= 2 {
            // lists[1] 为无衬线后备字体（msyh / PingFang / NotoSansCJK）
            sans_cjk = Some(1);
        }
        let serif_names: &[&str] = &[
            "times.ttf",
            "Times New Roman.ttf",
            "DejaVuSerif.ttf",
            "NotoSerif-Regular.ttf",
        ];
        let sans_names: &[&str] = &[
            "arial.ttf",
            "Arial.ttf",
            "DejaVuSans.ttf",
            "NotoSans-Regular.ttf",
        ];
        let names = if sans { sans_names } else { serif_names };
        if let Some(p) = find_font(names)
            && let Ok(f) = FontFile::load(&p, 0)
        {
            fonts.push(f);
            latin = Some(fonts.len() - 1);
        }
        if auto_mode
            && let Some(p) = find_font(sans_names)
            && let Ok(f) = FontFile::load(&p, 0)
        {
            fonts.push(f);
            sans_latin = Some(fonts.len() - 1);
        }
    } else if auto_mode
        && let Some(p) = find_font(&[
            "arial.ttf",
            "Arial.ttf",
            "DejaVuSans.ttf",
            "NotoSans-Regular.ttf",
        ])
        && let Ok(f) = FontFile::load(&p, 0)
    {
        fonts.push(f);
        sans_latin = Some(fonts.len() - 1);
        sans_cjk = Some(fonts.len() - 1);
    }
    Ok(FontSet {
        fonts,
        latin,
        sans_cjk,
        sans_latin,
    })
}

/// 子集化并嵌入后的一个字体。
pub struct Embedded {
    pub id: ObjectId,
    /// 原字形编号 → 新字形编号。
    pub remap: GlyphRemapper,
}

/// 收集到的用字：字体序号 → (原字形编号 → 字符)。
#[derive(Default)]
pub struct Usage {
    pub glyphs: Vec<BTreeMap<u16, char>>,
}

impl Usage {
    pub fn add(&mut self, font: usize, gid: u16, c: char) {
        if self.glyphs.len() <= font {
            self.glyphs.resize_with(font + 1, BTreeMap::new);
        }
        self.glyphs[font].entry(gid).or_insert(c);
    }
}

fn to_unicode(entries: &[(u16, char)]) -> Vec<u8> {
    let mut s = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    for chunk in entries.chunks(100) {
        s.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (g, c) in chunk {
            let mut buf = [0u16; 2];
            let hex: String = c
                .encode_utf16(&mut buf)
                .iter()
                .map(|u| format!("{u:04X}"))
                .collect();
            s.push_str(&format!("<{g:04X}> <{hex}>\n"));
        }
        s.push_str("endbfchar\n");
    }
    s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    s.into_bytes()
}

/// 子集化并把字体写进文档。
pub fn embed(
    doc: &mut Document,
    f: &FontFile,
    used: &BTreeMap<u16, char>,
    tag: &str,
) -> Result<Embedded, TranslateError> {
    let mut remap = GlyphRemapper::new();
    for g in used.keys() {
        remap.remap(*g);
    }
    let sub = subsetter::subset(&f.data, f.index, &remap)
        .map_err(|e| TranslateError::Font(format!("字体子集化失败：{e:?}")))?;
    let face = ttf_parser::Face::parse(&f.data, f.index)
        .map_err(|e| TranslateError::Font(format!("字体无法解析：{e}")))?;
    let scale = 1000.0 / f.units_per_em;
    // 宽度表：新编号 → 宽度
    let mut widths: Vec<(u16, i64)> = used
        .keys()
        .filter_map(|g| {
            let new = remap.get(*g)?;
            let adv = face.glyph_hor_advance(ttf_parser::GlyphId(*g)).unwrap_or(0) as f32;
            Some((new, (adv * scale).round() as i64))
        })
        .collect();
    widths.sort();
    let mut w_arr: Vec<Object> = vec![];
    for (g, w) in &widths {
        w_arr.push(Object::Integer(*g as i64));
        w_arr.push(Object::Array(vec![Object::Integer(*w)]));
    }
    let bbox = face.global_bounding_box();
    let base = format!("{tag}+{}", f.name);
    let mut file = if f.cff {
        Stream::new(dictionary! { "Subtype" => "OpenType" }, sub)
    } else {
        let n = sub.len() as i64;
        Stream::new(dictionary! { "Length1" => n }, sub)
    };
    let _ = file.compress();
    let file_id = doc.add_object(file);
    let mut fd = dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => Object::Name(base.clone().into_bytes()),
        "Flags" => 4,
        "FontBBox" => vec![
            ((bbox.x_min as f32) * scale).round().into(),
            ((bbox.y_min as f32) * scale).round().into(),
            ((bbox.x_max as f32) * scale).round().into(),
            ((bbox.y_max as f32) * scale).round().into(),
        ],
        "ItalicAngle" => 0,
        "Ascent" => (f.ascent * 1000.0).round() as i64,
        "Descent" => (f.descent * 1000.0).round() as i64,
        "CapHeight" => (f.ascent * 1000.0).round() as i64,
        "StemV" => 80,
    };
    fd.set(if f.cff { "FontFile3" } else { "FontFile2" }, file_id);
    let fd_id = doc.add_object(fd);
    let mut cid = dictionary! {
        "Type" => "Font",
        "Subtype" => if f.cff { "CIDFontType0" } else { "CIDFontType2" },
        "BaseFont" => Object::Name(base.clone().into_bytes()),
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => fd_id,
        "DW" => 1000,
        "W" => w_arr,
    };
    if !f.cff {
        cid.set("CIDToGIDMap", "Identity");
    }
    let cid_id = doc.add_object(cid);
    let entries: Vec<(u16, char)> = used
        .iter()
        .filter_map(|(g, c)| remap.get(*g).map(|n| (n, *c)))
        .collect();
    let mut tu = Stream::new(Dictionary::new(), to_unicode(&entries));
    let _ = tu.compress();
    let tu_id = doc.add_object(tu);
    let id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => Object::Name(base.into_bytes()),
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![cid_id.into()],
        "ToUnicode" => tu_id,
    });
    Ok(Embedded { id, remap })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_unicode_has_entries() {
        let s = String::from_utf8(to_unicode(&[(1, '中'), (2, '😀')])).unwrap();
        assert!(s.contains("<0001> <4E2D>"));
        assert!(s.contains("<0002> <D83DDE00>"));
    }

    /// 需要系统中文字体（Windows）。
    #[test]
    #[ignore]
    fn system_font_measures_and_embeds() {
        let set = choose("auto", "zh-CN").unwrap();
        let (_, g, w) = set.measure('中');
        assert!(g > 0 && (w - 1.0).abs() < 0.05, "{g} {w}");
        let mut doc = Document::with_version("1.7");
        let mut used = BTreeMap::new();
        used.insert(g, '中');
        let e = embed(&mut doc, &set.fonts[0], &used, "AAAAAA").unwrap();
        assert_eq!(e.remap.get(g), Some(1));
    }
}
