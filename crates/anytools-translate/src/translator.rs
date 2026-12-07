//! 调用大模型翻译段落。
//!
//! - 批量：多个段落拼成一个 JSON 对象一次请求（按字数分批），并发请求，QPS 由客户端限速。
//! - 占位符校验：译文中的 `{vN}` 必须与原文一一对应；不符时单段重试，仍不符时补齐或保留原文。
//! - 术语：用户术语表（CSV）+ 可选的自动术语提取，只把本批出现的术语放进提示词。
//! - 缓存：按（模型、语言、提示词、术语、原文）哈希缓存到本地，重复翻译不再请求。

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anytools_engines::llm::LlmClient;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::TranslateError;

/// 语言代码 → 提示词中的语言名。
pub fn lang_name(code: &str) -> &str {
    match code {
        "auto" => "the source language (auto-detect)",
        "en" => "English",
        "zh" | "zh-CN" | "zh-Hans" => "Simplified Chinese (简体中文)",
        "zh-TW" | "zh-Hant" => "Traditional Chinese (繁體中文)",
        "ja" => "Japanese",
        "ko" => "Korean",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "ru" => "Russian",
        "pt" => "Portuguese",
        "it" => "Italian",
        "ar" => "Arabic",
        other => other,
    }
}

/// 一条术语。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub source: String,
    pub target: String,
}

/// 读取术语表 CSV：列 `source,target[,tgt_lng]`，首行可为表头；`tgt_lng` 与目标语言不符的行忽略。
pub fn load_glossary(path: &Path, target_lang: &str) -> Result<Vec<Term>, TranslateError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| TranslateError::Config(format!("无法读取术语表 {}：{e}", path.display())))?;
    let text = text.trim_start_matches('\u{feff}');
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        let cols = split_csv(line);
        if cols.len() < 2 {
            continue;
        }
        if i == 0 && cols[0].eq_ignore_ascii_case("source") {
            continue;
        }
        if let Some(l) = cols.get(2).filter(|l| !l.trim().is_empty())
            && !lang_matches(l.trim(), target_lang)
        {
            continue;
        }
        let (s, t) = (cols[0].trim(), cols[1].trim());
        if !s.is_empty() && !t.is_empty() {
            out.push(Term {
                source: s.into(),
                target: t.into(),
            });
        }
    }
    Ok(out)
}

fn lang_matches(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.to_ascii_lowercase().replace('_', "-");
    let (a, b) = (norm(a), norm(b));
    a == b
        || a.split('-').next() == b.split('-').next()
            && (a == "zh" || b == "zh" || !a.starts_with("zh"))
}

fn split_csv(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// 文本中的占位符（按出现顺序）。
pub fn placeholders(s: &str) -> Vec<String> {
    let mut out = vec![];
    let b = s.as_bytes();
    let mut i = 0;
    while i + 3 < b.len() {
        if b[i] == b'{' && b[i + 1] == b'v' {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 && j < b.len() && b[j] == b'}' {
                out.push(s[i..=j].to_owned());
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// 修复译文中的占位符：去掉多余的、补上缺失的（追加在末尾），返回是否需要修复。
pub fn repair_placeholders(src: &str, dst: &mut String) -> bool {
    let mut want: Vec<String> = placeholders(src);
    want.sort();
    let mut got: Vec<String> = placeholders(dst);
    got.sort();
    if want == got {
        return false;
    }
    // 规范化模型常见的变体：{ v0 }、{V0}、｛v0｝以及全角行内标签
    let fixed = dst
        .replace('｛', "{")
        .replace('｝', "}")
        .replace("{V", "{v")
        .replace("{ v", "{v")
        .replace("＜a", "<a")
        .replace("＜/a", "</a")
        .replace("＜b", "<b")
        .replace("＜/b", "</b")
        .replace("＜i", "<i")
        .replace("＜/i", "</i")
        .replace("＜u", "<u")
        .replace("＜/u", "</u")
        .replace("＜c", "<c")
        .replace("＜/c", "</c")
        .replace('＞', ">");
    *dst = fixed;
    let mut seen: HashMap<String, usize> = HashMap::new();
    for p in &want {
        *seen.entry(p.clone()).or_default() += 1;
    }
    // 删除原文中没有的占位符
    for p in placeholders(dst) {
        match seen.get_mut(&p) {
            Some(n) if *n > 0 => *n -= 1,
            _ => *dst = dst.replacen(&p, "", 1),
        }
    }
    for (p, n) in seen {
        for _ in 0..n {
            dst.push(' ');
            dst.push_str(&p);
        }
    }
    true
}

/// 本地翻译缓存（JSONL，追加写）。
struct Cache {
    path: Option<PathBuf>,
    map: Mutex<HashMap<String, String>>,
}

impl Cache {
    fn open(dir: Option<&Path>, namespace: &str) -> Self {
        let path = dir.map(|d| d.join(format!("{namespace}.jsonl")));
        let mut map = HashMap::new();
        if let Some(p) = &path
            && let Ok(s) = std::fs::read_to_string(p)
        {
            for line in s.lines() {
                if let Ok(v) = serde_json::from_str::<Value>(line)
                    && let (Some(k), Some(t)) = (v["k"].as_str(), v["v"].as_str())
                {
                    map.insert(k.to_owned(), t.to_owned());
                }
            }
        }
        Self {
            path,
            map: Mutex::new(map),
        }
    }

    fn get(&self, k: &str) -> Option<String> {
        self.map.lock().ok()?.get(k).cloned()
    }

    fn put(&self, entries: &[(String, String)]) {
        if entries.is_empty() {
            return;
        }
        if let Ok(mut m) = self.map.lock() {
            for (k, v) in entries {
                m.insert(k.clone(), v.clone());
            }
        }
        if let Some(p) = &self.path {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
            {
                let mut buf = String::new();
                for (k, v) in entries {
                    buf.push_str(&json!({ "k": k, "v": v }).to_string());
                    buf.push('\n');
                }
                let _ = f.write_all(buf.as_bytes());
            }
        }
    }
}

fn hash(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    hex::encode(&h.finalize()[..12])
}

/// 翻译统计。
#[derive(Debug, Default, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub requests: usize,
    pub cached: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub failed: usize,
}

/// 翻译器。
pub struct Translator {
    client: Arc<LlmClient>,
    terms_client: Arc<LlmClient>,
    pub source: String,
    pub target: String,
    pub extra_prompt: String,
    pub glossary: Vec<Term>,
    pub concurrency: usize,
    /// 文档标题等上下文。
    pub context: String,
    cache: Cache,
    usage: Mutex<Usage>,
    /// 是否读取缓存（关闭时仍写入）。
    pub read_cache: bool,
}

const BATCH_CHARS: usize = 2400;
const BATCH_ITEMS: usize = 16;

impl Translator {
    pub fn new(
        client: Arc<LlmClient>,
        terms_client: Arc<LlmClient>,
        source: &str,
        target: &str,
        extra_prompt: &str,
        cache_dir: Option<&Path>,
    ) -> Self {
        let ns = hash(&[
            client.model(),
            &client.config().base_url,
            source,
            target,
            extra_prompt,
            "v1",
        ]);
        Self {
            client,
            terms_client,
            source: source.into(),
            target: target.into(),
            extra_prompt: extra_prompt.into(),
            glossary: vec![],
            concurrency: 8,
            context: String::new(),
            cache: Cache::open(cache_dir, &ns),
            usage: Mutex::new(Usage::default()),
            read_cache: true,
        }
    }

    pub fn usage(&self) -> Usage {
        self.usage.lock().map(|u| u.clone()).unwrap_or_default()
    }

    fn system_prompt(&self, terms: &[&Term]) -> String {
        let mut s = format!(
            "You are a professional translator of academic and technical documents. \
             Translate every value of the user's JSON object from {} into {}.\n\
             Rules:\n\
             1. Placeholders such as {{v0}}, {{v12}} stand for math formulas or symbols. Copy each of them exactly once, \
                unchanged, at the grammatically correct position. Never translate, rename, merge, drop or add placeholders.\n\
             2. Inline markup tags mark styled spans: <a0>...</a0> (hyperlink), <b>...</b> (bold), <i>...</i> (italic), \
                <u>...</u> (underline), and <c0>...</c0> (colored text). Translate the natural text inside each tag \
                (keep literal URLs unchanged) and preserve every matching tag pair around the corresponding translated span. \
                Never drop, rename, or leave unclosed tags; never use Markdown (** or *) instead of HTML tags.\n\
             3. Keep citations (e.g. [12], (Breiman, 1998)), URLs, code, numbers and units unchanged.\n\
             4. Keep widely used abbreviations and proper names in their original form when customary.\n\
             5. Translate faithfully and fluently in the formal register of the field; do not summarize, explain or add notes.\n\
             6. Each value is an independent text block (paragraph, heading or caption); headings stay short.\n\
             7. Reply with a JSON object that has exactly the same keys, whose values are the translations.",
            crate::translator::lang_name(&self.source),
            crate::translator::lang_name(&self.target),
        );
        if crate::fonts::is_cjk_lang(&self.target) {
            s.push_str("\n8. Use full-width Chinese punctuation in the translation; do not insert spaces between Chinese characters.");
        }
        if !self.context.is_empty() {
            s.push_str(&format!("\nDocument: {}", self.context));
        }
        if !terms.is_empty() {
            s.push_str("\nUse these term translations consistently:\n");
            for t in terms {
                s.push_str(&format!("- {} → {}\n", t.source, t.target));
            }
        }
        if !self.extra_prompt.trim().is_empty() {
            s.push_str(&format!(
                "\nAdditional requirements from the user:\n{}",
                self.extra_prompt.trim()
            ));
        }
        s
    }

    fn terms_for(&self, texts: &[&str]) -> Vec<&Term> {
        let joined = texts.join("\n").to_lowercase();
        self.glossary
            .iter()
            .filter(|t| joined.contains(&t.source.to_lowercase()))
            .take(60)
            .collect()
    }

    fn cache_key(&self, text: &str) -> String {
        let g: Vec<String> = self
            .terms_for(&[text])
            .iter()
            .map(|t| format!("{}={}", t.source, t.target))
            .collect();
        hash(&[text, &g.join("|")])
    }

    /// 一批请求；返回与输入等长的结果（失败为 None）。
    fn request(&self, texts: &[&str]) -> Result<Vec<Option<String>>, TranslateError> {
        let terms = self.terms_for(texts);
        let system = self.system_prompt(&terms);
        let obj: serde_json::Map<String, Value> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| (i.to_string(), Value::String((*t).to_owned())))
            .collect();
        let user = Value::Object(obj).to_string();
        let (v, reply) = self
            .client
            .text_json(&system, &user)
            .map_err(|e| TranslateError::Llm(e.to_string()))?;
        if let Ok(mut u) = self.usage.lock() {
            u.requests += 1;
            u.prompt_tokens += reply.prompt_tokens;
            u.completion_tokens += reply.completion_tokens;
        }
        // 兼容 {"0": "..."} 与 {"translations": {...}}
        let map = if v.get("0").is_some() || texts.is_empty() {
            v
        } else {
            v.as_object()
                .and_then(|o| o.values().find(|x| x.is_object()).cloned())
                .unwrap_or(v)
        };
        Ok((0..texts.len())
            .map(|i| {
                map.get(i.to_string())
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect())
    }

    /// 翻译全部文本。`on_progress(完成数, 总数)`；`cancel` 置位时尽快返回。
    pub fn translate_all(
        &self,
        texts: &[String],
        cancel: &AtomicBool,
        on_progress: &(dyn Fn(usize, usize) + Sync),
    ) -> Vec<Option<String>> {
        let total = texts.len();
        let results: Mutex<Vec<Option<String>>> = Mutex::new(vec![None; total]);
        let done = AtomicUsize::new(0);
        // 先查缓存
        let mut todo: Vec<usize> = vec![];
        {
            let mut r = results.lock().expect("lock");
            for (i, t) in texts.iter().enumerate() {
                match self
                    .read_cache
                    .then(|| self.cache.get(&self.cache_key(t)))
                    .flatten()
                {
                    Some(v) => {
                        r[i] = Some(v);
                        done.fetch_add(1, Ordering::Relaxed);
                    }
                    None => todo.push(i),
                }
            }
        }
        if let Ok(mut u) = self.usage.lock() {
            u.cached = total - todo.len();
        }
        on_progress(done.load(Ordering::Relaxed), total);
        // 分批
        let mut batches: Vec<Vec<usize>> = vec![];
        let mut cur: Vec<usize> = vec![];
        let mut chars = 0;
        for i in todo {
            let n = texts[i].chars().count();
            if !cur.is_empty() && (chars + n > BATCH_CHARS || cur.len() >= BATCH_ITEMS) {
                batches.push(std::mem::take(&mut cur));
                chars = 0;
            }
            cur.push(i);
            chars += n;
        }
        if !cur.is_empty() {
            batches.push(cur);
        }
        let queue = Mutex::new(batches.into_iter());
        let workers = self.concurrency.clamp(1, 32);
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let Some(batch) = queue.lock().ok().and_then(|mut q| q.next()) else {
                            return;
                        };
                        let out = self.translate_batch(
                            &batch.iter().map(|&i| texts[i].as_str()).collect::<Vec<_>>(),
                        );
                        let mut fresh = vec![];
                        {
                            let mut r = results.lock().expect("lock");
                            for (k, &i) in batch.iter().enumerate() {
                                if let Some(t) = &out[k] {
                                    fresh.push((self.cache_key(&texts[i]), t.clone()));
                                }
                                r[i] = out[k].clone();
                            }
                        }
                        self.cache.put(&fresh);
                        let d = done.fetch_add(batch.len(), Ordering::Relaxed) + batch.len();
                        on_progress(d, total);
                    }
                });
            }
        });
        results.into_inner().unwrap_or_default()
    }

    /// 翻译一批，带占位符校验与单段重试。
    fn translate_batch(&self, texts: &[&str]) -> Vec<Option<String>> {
        let first = self.request(texts).unwrap_or_else(|e| {
            tracing::warn!("批量翻译失败，改为逐段：{e}");
            vec![None; texts.len()]
        });
        texts
            .iter()
            .zip(first)
            .map(|(src, r)| {
                let ok = r.as_ref().is_some_and(|t| {
                    let mut a = placeholders(src);
                    let mut b = placeholders(t);
                    a.sort();
                    b.sort();
                    a == b && !t.trim().is_empty()
                });
                if ok {
                    return r;
                }
                // 单段重试一次
                let mut out = if texts.len() > 1 || r.is_none() {
                    self.request(&[src])
                        .ok()
                        .and_then(|mut v| v.pop().flatten())
                        .or(r)
                } else {
                    r
                };
                if let Some(t) = &mut out {
                    repair_placeholders(src, t);
                    if t.trim().is_empty() {
                        out = None;
                    }
                }
                if out.is_none()
                    && let Ok(mut u) = self.usage.lock()
                {
                    u.failed += 1;
                }
                out
            })
            .collect()
    }

    /// 自动术语提取：从文档开头取样（标题、摘要、前若干段），让模型给出领域术语与统一译名。
    /// 用户术语表中已有的术语以用户为准。
    pub fn extract_terms(&mut self, sample: &str) -> Result<usize, TranslateError> {
        let sample: String = sample.chars().take(12000).collect();
        let system = format!(
            "You extract terminology for translating a technical document from {} into {}. \
             From the text, pick at most 40 domain-specific terms or named methods whose translation should be consistent \
             (skip common words, placeholders like {{v0}}, author names and citations). \
             Reply with JSON: {{\"terms\":[{{\"source\":\"term as in text\",\"target\":\"standard translation\"}}]}}.",
            lang_name(&self.source),
            lang_name(&self.target),
        );
        let (v, reply) = self
            .terms_client
            .text_json(&system, &sample)
            .map_err(|e| TranslateError::Llm(e.to_string()))?;
        if let Ok(mut u) = self.usage.lock() {
            u.requests += 1;
            u.prompt_tokens += reply.prompt_tokens;
            u.completion_tokens += reply.completion_tokens;
        }
        let user: BTreeMap<String, ()> = self
            .glossary
            .iter()
            .map(|t| (t.source.to_lowercase(), ()))
            .collect();
        let mut n = 0;
        for t in v["terms"].as_array().into_iter().flatten() {
            let (Some(s), Some(d)) = (t["source"].as_str(), t["target"].as_str()) else {
                continue;
            };
            let (s, d) = (s.trim(), d.trim());
            if s.len() < 2
                || d.is_empty()
                || user.contains_key(&s.to_lowercase())
                || s.contains("{v")
            {
                continue;
            }
            self.glossary.push(Term {
                source: s.into(),
                target: d.into(),
            });
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_repair() {
        let src = "Let {v0} and {v1} be {v2}.";
        let mut t = "设 {V0} 与 {v1} 为 {v7}。".to_owned();
        assert!(repair_placeholders(src, &mut t));
        let mut a = placeholders(&t);
        a.sort();
        assert_eq!(a, ["{v0}", "{v1}", "{v2}"]);
        let mut ok = "设 {v0}、{v1} 为 {v2}。".to_owned();
        assert!(!repair_placeholders(src, &mut ok));
    }

    #[test]
    fn glossary_csv() {
        let dir = std::env::temp_dir().join("anytools-glossary-test.csv");
        std::fs::write(
            &dir,
            "\u{feff}source,target,tgt_lng\nrandom forest,随机森林,zh-CN\n\"bagging, boosting\",装袋与提升,\nmargin,边际,ja\n",
        )
        .unwrap();
        let g = load_glossary(&dir, "zh-CN").unwrap();
        assert_eq!(g.len(), 2);
        assert_eq!(g[1].source, "bagging, boosting");
    }
}
