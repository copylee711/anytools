//! 原文 PDF 字体的解析：字码长度、字宽、Unicode 映射、上下伸部，以及“数学字体”识别。
//!
//! 只解析定位字形和判断字符所需的信息，不解析字形轮廓。

use std::collections::HashMap;

use lopdf::{Dictionary, Document, Object};

/// 读取数字（整数或实数）。
pub fn num(o: &Object) -> Option<f32> {
    match o {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

/// 解引用后的对象。
pub fn deref<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
    doc.dereference(o).map(|(_, o)| o).unwrap_or(o)
}

fn get<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    d.get(key).ok().map(|o| deref(doc, o))
}

/// 字码空间：每段 (下界, 上界, 字节数)。
#[derive(Debug, Clone)]
struct Codespace(Vec<(u32, u32, u8)>);

impl Codespace {
    fn one_byte() -> Self {
        Self(vec![(0, 0xFF, 1)])
    }
    fn two_byte() -> Self {
        Self(vec![(0, 0xFFFF, 2)])
    }

    /// 从字节串开头取一个字码，返回 (字码, 字节数)。
    fn next(&self, bytes: &[u8]) -> (u32, u8) {
        for len in 1..=4u8 {
            if bytes.len() < len as usize {
                break;
            }
            let code = bytes[..len as usize]
                .iter()
                .fold(0u32, |a, b| (a << 8) | *b as u32);
            if self
                .0
                .iter()
                .any(|&(lo, hi, l)| l == len && code >= lo && code <= hi)
            {
                return (code, len);
            }
        }
        // 不在任何字码空间：按最短的字节数前进，避免死循环
        let len = self.0.iter().map(|r| r.2).min().unwrap_or(1).max(1);
        let len = len.min(bytes.len().max(1) as u8);
        let code = bytes[..len as usize]
            .iter()
            .fold(0u32, |a, b| (a << 8) | *b as u32);
        (code, len)
    }
}

/// 解析内嵌 CMap 的 `begincodespacerange`。
fn parse_codespace(data: &[u8]) -> Option<Codespace> {
    let s = String::from_utf8_lossy(data);
    let mut out = vec![];
    let mut rest = &s[..];
    while let Some(i) = rest.find("begincodespacerange") {
        rest = &rest[i + "begincodespacerange".len()..];
        let end = rest.find("endcodespacerange")?;
        let body = &rest[..end];
        let hex: Vec<&str> = body
            .split(['<', '>'])
            .map(str::trim)
            .filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_hexdigit()))
            .collect();
        for pair in hex.chunks(2) {
            if let [a, b] = pair {
                let len = (a.len() / 2) as u8;
                if let (Ok(lo), Ok(hi)) = (u32::from_str_radix(a, 16), u32::from_str_radix(b, 16)) {
                    out.push((lo, hi, len.max(1)));
                }
            }
        }
        rest = &rest[end..];
    }
    (!out.is_empty()).then_some(Codespace(out))
}

/// 字形名 → 文字的后备表：`uniXXXX` / `uXXXX[XX]`、希腊字母（含 `Theta1` 这类带数字后缀的变体）、
/// 常见数学符号名。只在 lopdf 的标准表查不到时使用。
pub fn glyph_name_to_unicode(name: &str) -> Option<String> {
    if let Some(h) = name.strip_prefix("uni").filter(|h| h.len() >= 4) {
        let units: Vec<u16> = (0..h.len() / 4)
            .filter_map(|i| u16::from_str_radix(&h[i * 4..i * 4 + 4], 16).ok())
            .collect();
        if !units.is_empty() {
            return Some(String::from_utf16_lossy(&units));
        }
    }
    if let Some(h) = name
        .strip_prefix('u')
        .filter(|h| (4..=6).contains(&h.len()))
        && let Some(c) = u32::from_str_radix(h, 16).ok().and_then(char::from_u32)
    {
        return Some(c.to_string());
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches(|c: char| c.is_ascii_digit());
    const GREEK: &[(&str, char)] = &[
        ("alpha", 'α'),
        ("beta", 'β'),
        ("gamma", 'γ'),
        ("delta", 'δ'),
        ("epsilon", 'ε'),
        ("zeta", 'ζ'),
        ("eta", 'η'),
        ("theta", 'θ'),
        ("iota", 'ι'),
        ("kappa", 'κ'),
        ("lambda", 'λ'),
        ("mu", 'μ'),
        ("nu", 'ν'),
        ("xi", 'ξ'),
        ("omicron", 'ο'),
        ("pi", 'π'),
        ("rho", 'ρ'),
        ("sigma", 'σ'),
        ("tau", 'τ'),
        ("upsilon", 'υ'),
        ("phi", 'φ'),
        ("chi", 'χ'),
        ("psi", 'ψ'),
        ("omega", 'ω'),
        ("Alpha", 'Α'),
        ("Beta", 'Β'),
        ("Gamma", 'Γ'),
        ("Delta", 'Δ'),
        ("Epsilon", 'Ε'),
        ("Zeta", 'Ζ'),
        ("Eta", 'Η'),
        ("Theta", 'Θ'),
        ("Iota", 'Ι'),
        ("Kappa", 'Κ'),
        ("Lambda", 'Λ'),
        ("Mu", 'Μ'),
        ("Nu", 'Ν'),
        ("Xi", 'Ξ'),
        ("Omicron", 'Ο'),
        ("Pi", 'Π'),
        ("Rho", 'Ρ'),
        ("Sigma", 'Σ'),
        ("Tau", 'Τ'),
        ("Upsilon", 'Υ'),
        ("Phi", 'Φ'),
        ("Chi", 'Χ'),
        ("Psi", 'Ψ'),
        ("Omega", 'Ω'),
        ("infinity", '∞'),
        ("partialdiff", '∂'),
        ("summation", '∑'),
        ("product", '∏'),
        ("integral", '∫'),
        ("radical", '√'),
        ("lessequal", '≤'),
        ("greaterequal", '≥'),
        ("notequal", '≠'),
        ("approxequal", '≈'),
        ("plusminus", '±'),
        ("multiply", '×'),
        ("divide", '÷'),
        ("minus", '−'),
        ("element", '∈'),
        ("arrowright", '→'),
        ("arrowleft", '←'),
        ("nabla", '∇'),
        ("prime", '′'),
        ("bullet", '•'),
    ];
    GREEK
        .iter()
        .find(|(n, _)| *n == base)
        .map(|(_, c)| c.to_string())
}

fn hex_val(t: &str) -> Option<u32> {
    u32::from_str_radix(t, 16).ok()
}

/// 十六进制 UTF-16BE → 文字。
fn utf16_hex(t: &str) -> String {
    if t.len() < 4 {
        return u32::from_str_radix(t, 16)
            .ok()
            .and_then(char::from_u32)
            .map(String::from)
            .unwrap_or_default();
    }
    let units: Vec<u16> = (0..t.len() / 4)
        .filter_map(|i| u16::from_str_radix(&t[i * 4..i * 4 + 4], 16).ok())
        .collect();
    String::from_utf16_lossy(&units)
}

/// 解析 ToUnicode CMap（bfchar / bfrange）。
pub fn parse_to_unicode(data: &[u8]) -> HashMap<u32, String> {
    let s = String::from_utf8_lossy(data);
    // 记号：<hex>（存为 "<" + 十六进制）、[、]、其他单词
    let mut toks: Vec<String> = vec![];
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => {
                let mut h = String::from("<");
                for c in chars.by_ref() {
                    if c == '>' {
                        break;
                    }
                    if c.is_ascii_hexdigit() {
                        h.push(c);
                    }
                }
                toks.push(h);
            }
            '[' | ']' => toks.push(c.to_string()),
            c if c.is_whitespace() => {}
            _ => {
                let mut w = String::from(c);
                while let Some(&n) = chars.peek() {
                    if n.is_whitespace() || n == '<' || n == '[' || n == ']' {
                        break;
                    }
                    w.push(n);
                    chars.next();
                }
                toks.push(w);
            }
        }
    }
    let hex = |t: &str| t.strip_prefix('<').map(str::to_owned);
    let mut map = HashMap::new();
    let mut i = 0;
    while i < toks.len() {
        match toks[i].as_str() {
            "beginbfchar" => {
                i += 1;
                while i + 1 < toks.len() && toks[i] != "endbfchar" {
                    if let (Some(a), Some(b)) = (hex(&toks[i]), hex(&toks[i + 1]))
                        && let Some(code) = hex_val(&a)
                    {
                        map.insert(code, utf16_hex(&b));
                    }
                    i += 2;
                }
            }
            "beginbfrange" => {
                i += 1;
                while i + 2 < toks.len() && toks[i] != "endbfrange" {
                    let (Some(lo), Some(hi)) = (
                        hex(&toks[i]).and_then(|t| hex_val(&t)),
                        hex(&toks[i + 1]).and_then(|t| hex_val(&t)),
                    ) else {
                        i += 1;
                        continue;
                    };
                    if toks[i + 2] == "[" {
                        let mut j = i + 3;
                        let mut code = lo;
                        while j < toks.len() && toks[j] != "]" {
                            if let Some(d) = hex(&toks[j]) {
                                map.insert(code, utf16_hex(&d));
                                code += 1;
                            }
                            j += 1;
                        }
                        i = j + 1;
                    } else if let Some(d) = hex(&toks[i + 2]) {
                        let mut units: Vec<u16> = utf16_hex(&d).encode_utf16().collect();
                        for code in lo..=hi.min(lo + 0xFFFF) {
                            map.insert(code, String::from_utf16_lossy(&units));
                            if let Some(last) = units.last_mut() {
                                *last = last.wrapping_add(1);
                            }
                        }
                        i += 3;
                    } else {
                        i += 3;
                    }
                }
            }
            _ => i += 1,
        }
    }
    map
}

/// 一个字体。
#[derive(Debug, Clone)]
pub struct FontInfo {
    /// BaseFont（去掉子集前缀 `ABCDEF+`）。
    pub name: String,
    pub composite: bool,
    /// 竖排（Identity-V 等），这类文字不参与翻译。
    pub vertical: bool,
    codespace: Codespace,
    /// 字码 → 字宽（字形空间，1/1000 em）。
    widths: HashMap<u32, f32>,
    default_width: f32,
    /// 字形空间到文本空间的缩放（普通字体 0.001；Type3 为 FontMatrix[0]）。
    pub scale: f32,
    /// 上伸 / 下伸（1/1000 em）。
    pub ascent: f32,
    pub descent: f32,
    /// 单字节字体的 Unicode 表。
    simple_map: Vec<Option<String>>,
    /// ToUnicode：字码 → 文字（简单字体与复合字体都用，优先于 /Encoding）。
    to_unicode: HashMap<u32, String>,
    /// 名字看起来是数学 / 符号字体。
    pub math: bool,
    pub italic: bool,
    pub bold: bool,
    /// 名字看起来是无衬线字体（Tahoma、Arial、Helvetica 等）。
    pub sans: bool,
}

/// 是否为常见无衬线字体。
pub fn is_sans_font(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    const KEYS: &[&str] = &[
        "sans",
        "tahoma",
        "arial",
        "helvetica",
        "calibri",
        "segoe",
        "verdana",
        "roboto",
        "lato",
        "inter",
        "trebuchet",
        "candara",
        "corbel",
        "aptos",
        "myriad",
        "frutiger",
        "futura",
        "avenir",
        "gothic",
        "heiti",
        "yahei",
        "pingfang",
        "kaku",
        "meiryo",
        "malgun",
        "nimbus",
        "cmss",
    ];
    KEYS.iter().any(|k| n.contains(k))
}

/// 是否为数学或符号字体（按名字判断，覆盖 TeX、MathType、Office 与 STIX 系列）。
pub fn is_math_font(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    const KEYS: &[&str] = &[
        "cmmi",
        "cmsy",
        "cmex",
        "cmbsy",
        "cmmib",
        "msam",
        "msbm",
        "eufm",
        "eusm",
        "eurm",
        "rsfs",
        "wasy",
        "stmary",
        "lasy",
        "esint",
        "mathematical",
        "math",
        "symbol",
        "mtsy",
        "mtex",
        "mt-extra",
        "mtmi",
        "mt extra",
        "mtextra",
        "euclid",
        "stixmath",
        "stixgeneral",
        "stixsize",
        "stixvariants",
        "lmmath",
        "latinmodernmath",
        "cambria math",
        "cambriamath",
        "asana",
        "xits",
        "txsy",
        "txex",
        "pxsy",
        "pxex",
        "ntxmi",
        "ntxsy",
        "ntxex",
        "newtxmath",
        "msmi",
        "mssy",
        "rtxmi",
        "zxmi",
        "zmsy",
        "zeuex",
    ];
    KEYS.iter().any(|k| n.contains(k))
}

impl FontInfo {
    /// 解析字体字典。
    pub fn parse(doc: &Document, font: &Dictionary) -> FontInfo {
        let subtype = get(doc, font, b"Subtype")
            .and_then(|o| o.as_name().ok())
            .unwrap_or(b"Type1")
            .to_vec();
        let raw_name = get(doc, font, b"BaseFont")
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .unwrap_or_default();
        let name = match raw_name.split_once('+') {
            Some((p, rest)) if p.len() == 6 && p.chars().all(|c| c.is_ascii_uppercase()) => {
                rest.to_owned()
            }
            _ => raw_name,
        };
        let composite = subtype == b"Type0";
        let mut info = FontInfo {
            math: is_math_font(&name),
            italic: {
                let n = name.to_ascii_lowercase();
                n.contains("italic") || n.contains("oblique") || n.starts_with("cmti")
            },
            bold: {
                let n = name.to_ascii_lowercase();
                n.contains("bold")
                    || n.contains("black")
                    || n.contains("heavy")
                    || n.starts_with("cmbx")
            },
            sans: is_sans_font(&name),
            name,
            composite,
            vertical: false,
            codespace: Codespace::one_byte(),
            widths: HashMap::new(),
            default_width: 0.0,
            scale: 0.001,
            ascent: 750.0,
            descent: -250.0,
            simple_map: vec![],
            to_unicode: get(doc, font, b"ToUnicode")
                .and_then(|o| o.as_stream().ok())
                .map(|s| {
                    parse_to_unicode(
                        &s.decompressed_content()
                            .unwrap_or_else(|_| s.content.clone()),
                    )
                })
                .unwrap_or_default(),
        };
        let descriptor = if composite {
            let desc = get(doc, font, b"DescendantFonts")
                .and_then(|o| o.as_array().ok())
                .and_then(|a| a.first())
                .map(|o| deref(doc, o))
                .and_then(|o| o.as_dict().ok());
            if let Some(d) = desc {
                info.parse_cid_widths(doc, d);
            }
            info.parse_cid_encoding(doc, font);
            desc.and_then(|d| get(doc, d, b"FontDescriptor"))
        } else {
            info.parse_simple(doc, font, &subtype);
            get(doc, font, b"FontDescriptor")
        };
        if let Some(fd) = descriptor.and_then(|o| o.as_dict().ok()) {
            let a = get(doc, fd, b"Ascent").and_then(num).unwrap_or(0.0);
            let d = get(doc, fd, b"Descent").and_then(num).unwrap_or(0.0);
            // 部分字体的 Ascent/Descent 为 0 或明显异常，此时保留默认值
            if a > 100.0 && a < 2000.0 {
                info.ascent = a;
            }
            if d < -10.0 && d > -1000.0 {
                info.descent = d;
            }
            if info.default_width == 0.0
                && let Some(w) = get(doc, fd, b"MissingWidth").and_then(num)
            {
                info.default_width = w;
            }
            let flags = get(doc, fd, b"Flags").and_then(num).unwrap_or(0.0) as u32;
            if flags & (1 << 6) != 0 {
                info.italic = true;
            }
            if flags & (1 << 18) != 0 {
                info.bold = true;
            }
            // Symbolic 且非 Nonsymbolic 的非 TeX 文本字体（如 Symbol、Wingdings）也视为符号
            if flags & 4 != 0 && flags & 32 == 0 && !info.composite {
                let n = info.name.to_ascii_lowercase();
                if n.contains("symbol") || n.contains("ding") {
                    info.math = true;
                }
            }
        }
        info
    }

    fn parse_simple(&mut self, doc: &Document, font: &Dictionary, subtype: &[u8]) {
        let first = get(doc, font, b"FirstChar").and_then(num).unwrap_or(0.0) as u32;
        if let Some(w) = get(doc, font, b"Widths").and_then(|o| o.as_array().ok()) {
            for (i, o) in w.iter().enumerate() {
                if let Some(v) = num(deref(doc, o)) {
                    self.widths.insert(first + i as u32, v);
                }
            }
        }
        if subtype == b"Type3" {
            if let Some(m) = get(doc, font, b"FontMatrix").and_then(|o| o.as_array().ok())
                && let Some(a) = m.first().and_then(|o| num(deref(doc, o)))
            {
                self.scale = a;
            }
            // Type3 的字形空间由 FontMatrix 决定，上下伸取 1 em 的常见比例
            self.ascent = 750.0;
            self.descent = -250.0;
        }
        if self.widths.is_empty() {
            // 标准 14 字体可能没有 Widths：用平均字宽估计
            self.default_width = if self.name.to_ascii_lowercase().contains("courier") {
                600.0
            } else {
                500.0
            };
        }
        // ToUnicode 缺字时用 /Encoding（含 Differences 字形名）
        let base = font.get_font_encoding(doc).ok();
        self.simple_map = (0..256u32)
            .map(|c| {
                let b = [c as u8];
                base.as_ref()
                    .and_then(|e| e.bytes_to_string(&b).ok())
                    .filter(|s| !s.is_empty() && s != "\u{fffd}")
            })
            .collect();
        // /Differences 里 lopdf 不认识的字形名（如 MathType 的 /Theta1、/phi1）用自己的表补上
        if let Some(Object::Dictionary(enc)) = get(doc, font, b"Encoding")
            && let Some(diffs) = get(doc, enc, b"Differences").and_then(|o| o.as_array().ok())
        {
            let mut code = 0u32;
            for o in diffs {
                match deref(doc, o) {
                    Object::Integer(i) => code = *i as u32,
                    Object::Name(n) => {
                        if let Some(slot) = self.simple_map.get_mut(code as usize)
                            && slot.is_none()
                        {
                            *slot = glyph_name_to_unicode(&String::from_utf8_lossy(n));
                        }
                        code += 1;
                    }
                    _ => {}
                }
            }
        }
    }

    fn parse_cid_widths(&mut self, doc: &Document, desc: &Dictionary) {
        self.default_width = get(doc, desc, b"DW").and_then(num).unwrap_or(1000.0);
        let Some(w) = get(doc, desc, b"W").and_then(|o| o.as_array().ok()) else {
            return;
        };
        let items: Vec<&Object> = w.iter().map(|o| deref(doc, o)).collect();
        let mut i = 0;
        while i < items.len() {
            let Some(c0) = num(items[i]) else {
                i += 1;
                continue;
            };
            match items.get(i + 1) {
                Some(Object::Array(arr)) => {
                    for (k, o) in arr.iter().enumerate() {
                        if let Some(v) = num(deref(doc, o)) {
                            self.widths.insert(c0 as u32 + k as u32, v);
                        }
                    }
                    i += 2;
                }
                Some(o) => {
                    if let (Some(c1), Some(v)) = (num(o), items.get(i + 2).and_then(|o| num(o))) {
                        for c in c0 as u32..=(c1 as u32).min(c0 as u32 + 65535) {
                            self.widths.insert(c, v);
                        }
                    }
                    i += 3;
                }
                None => break,
            }
        }
    }

    fn parse_cid_encoding(&mut self, doc: &Document, font: &Dictionary) {
        self.codespace = Codespace::two_byte();
        match get(doc, font, b"Encoding") {
            Some(Object::Name(n)) => {
                self.vertical = n.ends_with(b"-V");
            }
            Some(Object::Stream(s)) => {
                let data = s
                    .decompressed_content()
                    .unwrap_or_else(|_| s.content.clone());
                if let Some(cs) = parse_codespace(&data) {
                    self.codespace = cs;
                }
                self.vertical = s.dict.get(b"WMode").ok().and_then(num) == Some(1.0);
            }
            _ => {}
        }
    }

    /// 把字符串拆成字码序列：(字码, 字节数)。
    pub fn codes(&self, bytes: &[u8]) -> Vec<(u32, u8)> {
        let mut out = vec![];
        let mut i = 0;
        while i < bytes.len() {
            let (code, len) = self.codespace.next(&bytes[i..]);
            out.push((code, len));
            i += len.max(1) as usize;
        }
        out
    }

    /// 字宽（字形空间，1/1000 em）。
    pub fn width(&self, code: u32) -> f32 {
        self.widths
            .get(&code)
            .copied()
            .unwrap_or(self.default_width)
    }

    /// 字码对应的文字；无法映射时为 `None`。
    pub fn unicode(&self, code: u32, len: u8) -> Option<String> {
        let _ = len;
        if let Some(s) = self.to_unicode.get(&code).filter(|s| !s.is_empty()) {
            return Some(s.clone());
        }
        if self.composite {
            None
        } else {
            self.simple_map.get(code as usize).cloned().flatten()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn math_font_names() {
        for n in [
            "CMMI10",
            "CMSY7",
            "CMEX10",
            "MSBM10",
            "Cambria Math",
            "STIXMath-Regular",
            "Symbol",
            "MT-Extra",
        ] {
            assert!(is_math_font(n), "{n}");
        }
        for n in [
            "CMR10",
            "Times-Roman",
            "NimbusRomNo9L-Regu",
            "Calibri",
            "CMBX12",
        ] {
            assert!(!is_math_font(n), "{n}");
        }
    }

    #[test]
    fn glyph_name_fallback() {
        assert_eq!(glyph_name_to_unicode("Theta1").as_deref(), Some("Θ"));
        assert_eq!(glyph_name_to_unicode("phi1").as_deref(), Some("φ"));
        assert_eq!(glyph_name_to_unicode("uni03B1").as_deref(), Some("α"));
        assert_eq!(glyph_name_to_unicode("u1D400").as_deref(), Some("𝐀"));
        assert_eq!(glyph_name_to_unicode("a50"), None);
    }

    #[test]
    fn to_unicode_cmap() {
        let m = parse_to_unicode(
            b"2 beginbfchar\n<0003> <0020>\n<0024> <00660069>\nendbfchar\n\
              2 beginbfrange\n<0041> <0043> <0061>\n<0050> <0051> [<4E2D> <6587>]\nendbfrange",
        );
        assert_eq!(m[&3], " ");
        assert_eq!(m[&0x24], "fi");
        assert_eq!(m[&0x42], "b");
        assert_eq!(m[&0x51], "文");
    }

    #[test]
    fn codespace_parsing_and_split() {
        let cs =
            parse_codespace(b"1 begincodespacerange\n<00> <80>\n<8140> <FEFE>\nendcodespacerange")
                .unwrap();
        assert_eq!(cs.next(&[0x41, 0x81]), (0x41, 1));
        assert_eq!(cs.next(&[0x81, 0x40]), (0x8140, 2));
        let two = Codespace::two_byte();
        assert_eq!(two.next(&[0x00, 0x2A, 0x00]), (0x2A, 2));
        // 剩 1 字节时不死循环
        assert_eq!(two.next(&[0x05]).1, 1);
    }
}
