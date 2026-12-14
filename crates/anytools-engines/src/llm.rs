//! 大模型服务（OpenAI Chat Completions 兼容协议）的统一接入层。
//!
//! 所有用到大模型的功能（OCR 复核、视觉大模型识别、PDF 翻译、术语提取）共用这里的
//! 服务商配置与客户端：
//!
//! - [`presets`]：服务商预设（厂商 / 聚合平台 / 本地），带默认地址、获取 Key 的链接。
//! - [`ProviderConfig`]：用户添加的服务商实例（可同一预设添加多个），密钥在凭据管理器，
//!   条目名为 [`secret_id`]。
//! - [`LlmSettings`]：服务商列表 + 各功能使用的“服务商 / 模型”。
//! - [`LlmClient`]：对话客户端，支持图片、JSON 模式、QPS 限速。
//! - [`list_models`] / [`ModelCatalog`]：模型探测。优先用服务商 `/models` 返回的能力字段，
//!   缺失时用 [models.dev](https://models.dev) 的公开数据，再不行按名字推断。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anytools_core::EngineError;
use image::RgbImage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::online::{Encoding, agent, b64, check_status, encode, parse_json, read_text, truncate};

/// 服务商分组（添加服务商时按组展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderGroup {
    /// 模型厂商的官方接口。
    Vendor,
    /// 聚合平台 / 中转。
    Aggregator,
    /// 本机运行的服务。
    Local,
}

/// 服务商预设。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub group: ProviderGroup,
    pub base_url: &'static str,
    /// 默认模型（获取模型列表前使用）。
    pub model: &'static str,
    /// 常用模型，获取列表失败时作为候选。
    pub models: &'static [&'static str],
    pub key_url: &'static str,
    /// 是否需要 API Key（本地服务不需要）。
    pub needs_key: bool,
    /// 附加到请求体的参数，如关闭思考。
    pub extra: &'static str,
    pub note: &'static str,
    /// 是否经过实测。
    pub verified: bool,
}

/// 兼容旧名。
pub type VlmPreset = LlmPreset;

/// 全部服务商预设。`custom` 由用户填写地址。
pub fn presets() -> Vec<LlmPreset> {
    use ProviderGroup::*;
    let p = |id,
             name,
             group,
             base_url,
             model,
             models: &'static [&'static str],
             key_url,
             extra,
             note| LlmPreset {
        id,
        name,
        group,
        base_url,
        model,
        models,
        key_url,
        needs_key: group != Local,
        extra,
        note,
        verified: false,
    };
    let mut v = vec![
        LlmPreset {
            verified: true,
            ..p(
                "deepseek",
                "DeepSeek",
                Vendor,
                "https://api.deepseek.com",
                "deepseek-flash",
                &["deepseek-flash", "deepseek-v4-pro"],
                "https://platform.deepseek.com/api_keys",
                r#"{"thinking":{"type":"disabled"}}"#,
                "deepseek-flash 支持图片，已默认关闭思考：单页复核约 1~3 秒，翻译速度快、价格低。",
            )
        },
        p(
            "openai",
            "OpenAI",
            Vendor,
            "https://api.openai.com/v1",
            "gpt-4.1-mini",
            &["gpt-4.1-mini", "gpt-4.1", "gpt-4o-mini"],
            "https://platform.openai.com/api-keys",
            "",
            "",
        ),
        p(
            "anthropic",
            "Anthropic Claude",
            Vendor,
            "https://api.anthropic.com/v1",
            "claude-haiku-5-5",
            &["claude-haiku-5-5", "claude-sonnet-5-5"],
            "https://console.anthropic.com/settings/keys",
            "",
            "使用 Anthropic 的 OpenAI 兼容端点。",
        ),
        p(
            "gemini",
            "Google Gemini",
            Vendor,
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "gemini-2.5-flash",
            &["gemini-2.5-flash", "gemini-2.5-flash-lite"],
            "https://aistudio.google.com/apikey",
            "",
            "使用 Gemini 的 OpenAI 兼容端点。",
        ),
        p(
            "qwen",
            "阿里云百炼（通义千问）",
            Vendor,
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            "qwen-plus",
            &[
                "qwen-plus",
                "qwen-turbo",
                "qwen-vl-plus",
                "qwen-vl-ocr",
                "qwen-mt-turbo",
            ],
            "https://bailian.console.aliyun.com/?tab=model#/api-key",
            "",
            "qwen-vl-ocr 专为文字识别优化；qwen-mt 为翻译专用模型。",
        ),
        p(
            "zhipu",
            "智谱 GLM",
            Vendor,
            "https://open.bigmodel.cn/api/paas/v4",
            "glm-4-flash",
            &["glm-4-flash", "glm-4v-flash", "glm-4-plus"],
            "https://open.bigmodel.cn/usercenter/apikeys",
            "",
            "glm-4-flash、glm-4v-flash 免费。",
        ),
        p(
            "moonshot",
            "月之暗面 Kimi",
            Vendor,
            "https://api.moonshot.cn/v1",
            "kimi-latest",
            &["kimi-latest", "moonshot-v1-32k"],
            "https://platform.moonshot.cn/console/api-keys",
            "",
            "",
        ),
        p(
            "volcengine",
            "火山方舟（豆包）",
            Vendor,
            "https://ark.cn-beijing.volces.com/api/v3",
            "",
            &[],
            "https://console.volcengine.com/ark/region:ark+cn-beijing/apiKey",
            r#"{"thinking":{"type":"disabled"}}"#,
            "模型处填写控制台中的模型名或推理接入点 ID。",
        ),
        p(
            "minimax",
            "MiniMax",
            Vendor,
            "https://api.minimaxi.com/v1",
            "MiniMax-M1",
            &["MiniMax-M1"],
            "https://platform.minimaxi.com/user-center/basic-information/interface-key",
            "",
            "",
        ),
        p(
            "mistral",
            "Mistral",
            Vendor,
            "https://api.mistral.ai/v1",
            "mistral-small-latest",
            &["mistral-small-latest", "mistral-large-latest"],
            "https://console.mistral.ai/api-keys",
            "",
            "",
        ),
        p(
            "xai",
            "xAI Grok",
            Vendor,
            "https://api.x.ai/v1",
            "grok-3-mini",
            &["grok-3-mini"],
            "https://console.x.ai/",
            "",
            "",
        ),
        p(
            "siliconflow",
            "硅基流动",
            Aggregator,
            "https://api.siliconflow.cn/v1",
            "Qwen/Qwen2.5-7B-Instruct",
            &["Qwen/Qwen2.5-7B-Instruct", "Qwen/Qwen2.5-VL-72B-Instruct"],
            "https://cloud.siliconflow.cn/account/ak",
            "",
            "托管多种开源模型，部分小模型免费。",
        ),
        p(
            "openrouter",
            "OpenRouter",
            Aggregator,
            "https://openrouter.ai/api/v1",
            "",
            &[],
            "https://openrouter.ai/settings/keys",
            "",
            "一个 Key 访问各家模型。",
        ),
        p(
            "groq",
            "Groq",
            Aggregator,
            "https://api.groq.com/openai/v1",
            "llama-3.3-70b-versatile",
            &["llama-3.3-70b-versatile"],
            "https://console.groq.com/keys",
            "",
            "",
        ),
        p(
            "ollama",
            "Ollama",
            Local,
            "http://localhost:11434/v1",
            "",
            &[],
            "https://ollama.com/library",
            "",
            "本机运行，数据不出本机；需要先 `ollama pull` 模型。",
        ),
        p(
            "lmstudio",
            "LM Studio",
            Local,
            "http://localhost:1234/v1",
            "",
            &[],
            "https://lmstudio.ai/",
            "",
            "本机运行；在 LM Studio 中启动本地服务器后可用。",
        ),
    ];
    v.push(LlmPreset {
        needs_key: false,
        ..p(
            "custom",
            "自定义（OpenAI 兼容）",
            Aggregator,
            "",
            "",
            &[],
            "https://platform.openai.com/docs/api-reference/chat",
            "",
            "任何兼容 OpenAI Chat Completions 的服务（中转、私有部署等）。",
        )
    });
    v
}

/// 按 id 找预设。
pub fn preset(id: &str) -> Option<LlmPreset> {
    presets().into_iter().find(|p| p.id == id)
}

// ---------------------------------------------------------------------------
// 设置
// ---------------------------------------------------------------------------

/// 凭据管理器中某个服务商实例的条目名（字段 `api_key`）。沿用旧版的 `vlm_<id>`，旧密钥无需迁移。
pub fn secret_id(provider_id: &str) -> String {
    format!("vlm_{provider_id}")
}

/// 服务商下的一个模型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelEntry {
    pub id: String,
    /// 是否出现在各功能的模型选择中。
    pub enabled: bool,
    /// 显示名（来自服务商或 models.dev）。
    pub name: String,
    /// 支持图片输入；`None` 为未知。
    pub vision: Option<bool>,
    /// 推理（思考）模型。
    pub reasoning: Option<bool>,
    /// 上下文长度（token）。
    pub context: Option<u64>,
}

/// 用户添加的服务商实例。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderConfig {
    /// 实例 id，同一预设添加多个时为 `deepseek_2` 等。
    pub id: String,
    /// 预设 id。
    pub preset: String,
    /// 显示名；为空用预设名。
    pub name: String,
    pub enabled: bool,
    /// 为空用预设地址。
    pub base_url: String,
    pub models: Vec<ModelEntry>,
    /// 合并进请求体的 JSON 对象；为空用预设的附加参数。
    pub extra: String,
    pub timeout: u64,
    /// 同时进行的请求数上限。
    pub concurrency: usize,
    /// 每秒请求数上限，0 为不限。
    pub qps: f32,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            preset: "custom".into(),
            name: String::new(),
            enabled: true,
            base_url: String::new(),
            models: vec![],
            extra: String::new(),
            timeout: 120,
            concurrency: 8,
            qps: 0.0,
        }
    }
}

impl ProviderConfig {
    /// 由预设创建实例，带上预设的常用模型（默认模型启用）。
    pub fn from_preset(p: &LlmPreset, id: &str) -> Self {
        Self {
            id: id.into(),
            preset: p.id.into(),
            models: p
                .models
                .iter()
                .map(|m| ModelEntry {
                    id: (*m).into(),
                    enabled: *m == p.model,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    pub fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.trim().to_owned();
        }
        preset(&self.preset)
            .map(|p| p.name.to_owned())
            .unwrap_or_else(|| self.id.clone())
    }

    pub fn effective_base_url(&self) -> String {
        let url = self.base_url.trim();
        if !url.is_empty() {
            return url.trim_end_matches('/').to_owned();
        }
        preset(&self.preset)
            .map(|p| p.base_url.trim_end_matches('/').to_owned())
            .unwrap_or_default()
    }

    pub fn effective_extra(&self) -> Value {
        let s = if self.extra.trim().is_empty() {
            preset(&self.preset).map(|p| p.extra).unwrap_or("")
        } else {
            self.extra.trim()
        };
        serde_json::from_str(s).unwrap_or(Value::Null)
    }
}

/// 功能引用的“服务商 / 模型”。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

/// 使用大模型的功能。
pub mod feature {
    /// OCR 结果复核（需要视觉）。
    pub const REVIEW: &str = "review";
    /// 视觉大模型识别（需要视觉）。
    pub const OCR: &str = "ocr";
    /// PDF 翻译。
    pub const TRANSLATE: &str = "translate";
    /// 翻译前的术语提取；未设置时与翻译相同。
    pub const TERMS: &str = "terms";
    /// 数学公式识别（需要视觉）；未设置时与视觉大模型识别相同。
    pub const FORMULA: &str = "formula";
}

/// 全部大模型设置（设置文件的 `llm` 字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct LlmSettings {
    pub providers: Vec<ProviderConfig>,
    /// 功能 → 服务商 / 模型。
    pub assign: BTreeMap<String, ModelRef>,
}

impl LlmSettings {
    /// 新安装的默认值：一个 DeepSeek 实例，所有功能都用它的默认模型。
    pub fn initial(provider_preset: &str, model: &str, base_url: &str) -> Self {
        let p = preset(provider_preset)
            .or_else(|| preset("deepseek"))
            .expect("deepseek 预设存在");
        let mut cfg = ProviderConfig::from_preset(&p, p.id);
        cfg.base_url = base_url.trim().to_owned();
        let model = if model.trim().is_empty() {
            p.model.to_owned()
        } else {
            model.trim().to_owned()
        };
        if !model.is_empty() {
            match cfg.models.iter_mut().find(|m| m.id == model) {
                Some(m) => m.enabled = true,
                None => cfg.models.push(ModelEntry {
                    id: model.clone(),
                    enabled: true,
                    ..Default::default()
                }),
            }
        }
        let r = ModelRef {
            provider: cfg.id.clone(),
            model,
        };
        let assign = [feature::REVIEW, feature::OCR, feature::TRANSLATE]
            .into_iter()
            .map(|f| (f.to_owned(), r.clone()))
            .collect();
        Self {
            providers: vec![cfg],
            assign,
        }
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// 某功能使用的服务商与模型；术语提取未设置时回落到翻译。
    pub fn target(&self, feature: &str) -> Option<(&ProviderConfig, String)> {
        let r = self.assign.get(feature).filter(|r| !r.provider.is_empty());
        let r = match r {
            Some(r) => r,
            None if feature == feature::TERMS => self.assign.get(feature::TRANSLATE)?,
            None if feature == feature::FORMULA => self
                .assign
                .get(feature::OCR)
                .filter(|r| !r.provider.is_empty())?,
            None => return None,
        };
        let p = self.provider(&r.provider)?;
        let model = if r.model.trim().is_empty() {
            preset(&p.preset)
                .map(|x| x.model.to_owned())
                .unwrap_or_default()
        } else {
            r.model.trim().to_owned()
        };
        Some((p, model))
    }
}

// ---------------------------------------------------------------------------
// 客户端
// ---------------------------------------------------------------------------

/// 客户端配置。
#[derive(Debug, Clone)]
pub struct LlmConfig {
    /// 如 `https://api.deepseek.com`，会拼上 `/chat/completions`。
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    /// 合并进请求体的附加参数（JSON 对象）。
    pub extra: Value,
    pub timeout_secs: u64,
    /// 图片长边上限（像素）。
    pub max_side: u32,
    /// 每秒请求数上限，0 为不限。
    pub qps: f32,
    /// 预设 id，用于少数服务的特殊请求头。
    pub preset: String,
}

/// 兼容旧名。
pub type VlmConfig = LlmConfig;

impl LlmConfig {
    /// 由预设构造；`model`、`base_url` 为空时用预设默认值。
    pub fn from_preset(
        p: &LlmPreset,
        api_key: Option<String>,
        model: &str,
        base_url: &str,
    ) -> Self {
        let pick = |a: &str, b: &str| {
            if a.trim().is_empty() {
                b.to_owned()
            } else {
                a.trim().to_owned()
            }
        };
        Self {
            base_url: pick(base_url, p.base_url),
            model: pick(model, p.model),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            extra: serde_json::from_str(p.extra).unwrap_or(Value::Null),
            timeout_secs: 60,
            max_side: 1600,
            qps: 0.0,
            preset: p.id.into(),
        }
    }

    /// 由服务商实例构造。
    pub fn from_provider(p: &ProviderConfig, api_key: Option<String>, model: &str) -> Self {
        Self {
            base_url: p.effective_base_url(),
            model: model.trim().to_owned(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            extra: p.effective_extra(),
            timeout_secs: p.timeout.max(5),
            max_side: 1600,
            qps: p.qps.max(0.0),
            preset: p.preset.clone(),
        }
    }
}

/// 对话消息内容。
pub enum Content<'a> {
    Text(&'a str),
    /// 图片 + 文本。
    Image(&'a RgbImage, &'a str),
}

/// 一次对话的结果。
#[derive(Debug, Clone)]
pub struct Reply {
    pub text: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// OpenAI 兼容的对话客户端。可在线程间共享（`Arc`），QPS 限速对所有共享者生效。
pub struct LlmClient {
    config: LlmConfig,
    agent: ureq::Agent,
    next_slot: Arc<Mutex<Instant>>,
}

/// 兼容旧名。
pub type VlmClient = LlmClient;

impl LlmClient {
    pub fn new(config: LlmConfig) -> Result<Self, EngineError> {
        if config.base_url.trim().is_empty() {
            return Err(EngineError::NotConfigured("缺少服务地址".into()));
        }
        if config.model.trim().is_empty() {
            return Err(EngineError::NotConfigured("缺少模型名".into()));
        }
        let timeout = Duration::from_secs(config.timeout_secs.max(5));
        Ok(Self {
            agent: agent(timeout),
            config,
            next_slot: Arc::new(Mutex::new(Instant::now())),
        })
    }

    pub fn model(&self) -> &str {
        &self.config.model
    }

    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    /// QPS 限速：每个请求占一个时间槽。
    fn throttle(&self) {
        if self.config.qps <= 0.0 {
            return;
        }
        let gap = Duration::from_secs_f32(1.0 / self.config.qps);
        let wait = {
            let Ok(mut next) = self.next_slot.lock() else {
                return;
            };
            let now = Instant::now();
            let slot = (*next).max(now);
            *next = slot + gap;
            slot.saturating_duration_since(now)
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.config.base_url.trim_end_matches('/'))
    }

    /// 发送对话。`json` 为真时要求返回 JSON 对象（服务不支持时自动去掉该参数重试）。
    pub fn chat(
        &self,
        system: Option<&str>,
        content: Content<'_>,
        json: bool,
        temperature: Option<f32>,
    ) -> Result<Reply, EngineError> {
        let user = match content {
            Content::Text(t) => json!(t),
            Content::Image(img, text) => {
                let (data, _) = encode(img, Encoding::Jpeg(85), self.config.max_side)?;
                json!([
                    { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{}", b64(&data)) } },
                    { "type": "text", "text": text },
                ])
            }
        };
        let mut messages = vec![];
        if let Some(s) = system {
            messages.push(json!({ "role": "system", "content": s }));
        }
        messages.push(json!({ "role": "user", "content": user }));
        let mut body = json!({ "model": self.config.model, "messages": messages });
        if let Some(t) = temperature {
            body["temperature"] = json!(t);
        }
        if json {
            body["response_format"] = json!({ "type": "json_object" });
        }
        if let (Some(obj), Some(extra)) = (body.as_object_mut(), self.config.extra.as_object()) {
            for (k, v) in extra {
                obj.insert(k.clone(), v.clone());
            }
        }
        let url = self.url("/chat/completions");
        let send = |body: &Value| {
            self.throttle();
            let mut req = self.agent.post(&url);
            if let Some(k) = &self.config.api_key {
                req = req.header("Authorization", format!("Bearer {k}"));
            }
            read_text(req.send_json(body))
        };
        let (mut status, mut text) = send(&body)?;
        // 部分服务不支持 response_format / temperature，去掉后重试一次
        if status == 400 && (text.contains("response_format") || text.contains("temperature")) {
            if let Some(obj) = body.as_object_mut() {
                obj.remove("response_format");
                obj.remove("temperature");
            }
            (status, text) = send(&body)?;
        }
        // 限流：按 Retry-After 的常见量级退避重试两次
        let mut tries = 0;
        while status == 429 && tries < 2 {
            tries += 1;
            std::thread::sleep(Duration::from_secs(2 * tries));
            (status, text) = send(&body)?;
        }
        check_status(status, &text)?;
        let v = parse_json(&text)?;
        let content = v
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                EngineError::Inference(format!("返回中没有内容：{}", truncate(&text, 200)))
            })?;
        Ok(Reply {
            text: content.to_owned(),
            prompt_tokens: v
                .pointer("/usage/prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            completion_tokens: v
                .pointer("/usage/completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        })
    }

    /// 发送一张图片和提示，要求返回 JSON 对象。
    pub fn ask_json(&self, image: &RgbImage, prompt: &str) -> Result<Value, EngineError> {
        let r = self.chat(None, Content::Image(image, prompt), true, Some(0.0))?;
        extract_json(&r.text)
    }

    /// 纯文本对话，要求返回 JSON 对象。
    pub fn text_json(&self, system: &str, user: &str) -> Result<(Value, Reply), EngineError> {
        let r = self.chat(Some(system), Content::Text(user), true, Some(0.3))?;
        Ok((extract_json(&r.text)?, r))
    }

    /// 列出服务商提供的模型。
    pub fn list_models(&self) -> Result<Vec<ModelEntry>, EngineError> {
        let mut req = self.agent.get(self.url("/models"));
        if let Some(k) = &self.config.api_key {
            req = req.header("Authorization", format!("Bearer {k}"));
            if self.config.preset == "anthropic" {
                req = req
                    .header("x-api-key", k)
                    .header("anthropic-version", "2023-06-01");
            }
        }
        let (status, text) = read_text(req.call())?;
        check_status(status, &text)?;
        let v = parse_json(&text)?;
        Ok(parse_models(&v))
    }
}

/// 解析 `/models` 的返回：OpenAI 的 `data`，Ollama 原生的 `models` 也兼容。
fn parse_models(v: &Value) -> Vec<ModelEntry> {
    let list = v["data"]
        .as_array()
        .or_else(|| v["models"].as_array())
        .cloned()
        .unwrap_or_default();
    let mut out: Vec<ModelEntry> = list
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str().or_else(|| m["name"].as_str())?.to_owned();
            // Gemini 的 OpenAI 端点返回 `models/xxx`
            let id = id.strip_prefix("models/").map(str::to_owned).unwrap_or(id);
            let modalities = m["input_modalities"]
                .as_array()
                .or_else(|| m["architecture"]["input_modalities"].as_array());
            Some(ModelEntry {
                name: m["name"]
                    .as_str()
                    .or_else(|| m["display_name"].as_str())
                    .filter(|n| *n != id)
                    .unwrap_or("")
                    .to_owned(),
                vision: modalities.map(|a| a.iter().any(|x| x == "image")),
                reasoning: m["effort"].is_object().then_some(true),
                context: m["context_window"]
                    .as_u64()
                    .or_else(|| m["context_length"].as_u64()),
                id,
                enabled: false,
            })
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out.dedup_by(|a, b| a.id == b.id);
    out
}

/// 从模型回复中取出 JSON 对象（兼容 ```json 代码块和前后多余文字）。
pub fn extract_json(content: &str) -> Result<Value, EngineError> {
    let s = content.trim();
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        return Ok(v);
    }
    let (Some(a), Some(b)) = (s.find('{'), s.rfind('}')) else {
        return Err(EngineError::Inference(format!(
            "回复不是 JSON：{}",
            truncate(s, 200)
        )));
    };
    serde_json::from_str(&s[a..=b])
        .map_err(|e| EngineError::Inference(format!("回复 JSON 无效：{e}；{}", truncate(s, 200))))
}

// ---------------------------------------------------------------------------
// 测试与模型能力
// ---------------------------------------------------------------------------

/// 模型测试结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    pub ok: bool,
    pub elapsed_ms: u64,
    pub reply: String,
    /// 只在请求了视觉测试时有值：是否读对了测试图片中的文字。
    pub vision_ok: Option<bool>,
    pub error: Option<String>,
}

/// 发一个很小的请求测试模型；`vision` 为真时再用一张写着数字的小图测试图片输入。
pub fn test_model(client: &LlmClient, vision: bool) -> TestResult {
    let start = Instant::now();
    let r = client.chat(
        None,
        Content::Text("Reply with the single word: OK"),
        false,
        Some(0.0),
    );
    let mut out = match r {
        Ok(r) => TestResult {
            ok: true,
            elapsed_ms: start.elapsed().as_millis() as u64,
            reply: truncate(r.text.trim(), 60),
            vision_ok: None,
            error: None,
        },
        Err(e) => {
            return TestResult {
                ok: false,
                elapsed_ms: start.elapsed().as_millis() as u64,
                reply: String::new(),
                vision_ok: None,
                error: Some(e.to_string()),
            };
        }
    };
    if vision {
        let img = digits_image();
        out.vision_ok = Some(
            client
                .chat(
                    None,
                    Content::Image(
                        &img,
                        "What number is written in the image? Reply with digits only.",
                    ),
                    false,
                    Some(0.0),
                )
                .is_ok_and(|r| r.text.contains("407")),
        );
    }
    out
}

/// 画一张写着 “407” 的小图（七段数码管样式，不依赖字体）。
fn digits_image() -> RgbImage {
    // 七段：a b c d e f g
    const SEG: [[bool; 7]; 10] = [
        [true, true, true, true, true, true, false],
        [false, true, true, false, false, false, false],
        [true, true, false, true, true, false, true],
        [true, true, true, true, false, false, true],
        [false, true, true, false, false, true, true],
        [true, false, true, true, false, true, true],
        [true, false, true, true, true, true, true],
        [true, true, true, false, false, false, false],
        [true, true, true, true, true, true, true],
        [true, true, true, true, false, true, true],
    ];
    let mut img = RgbImage::from_pixel(240, 120, image::Rgb([255, 255, 255]));
    let mut rect = |x0: u32, y0: u32, w: u32, h: u32| {
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                img.put_pixel(x, y, image::Rgb([0, 0, 0]));
            }
        }
    };
    for (i, d) in [4usize, 0, 7].into_iter().enumerate() {
        let x = 30 + i as u32 * 70;
        let (w, h, t) = (44, 80, 8);
        let s = SEG[d];
        let y = 20;
        if s[0] {
            rect(x, y, w, t);
        }
        if s[1] {
            rect(x + w - t, y, t, h / 2);
        }
        if s[2] {
            rect(x + w - t, y + h / 2, t, h / 2);
        }
        if s[3] {
            rect(x, y + h - t, w, t);
        }
        if s[4] {
            rect(x, y + h / 2, t, h / 2);
        }
        if s[5] {
            rect(x, y, t, h / 2);
        }
        if s[6] {
            rect(x, y + h / 2 - t / 2, w, t);
        }
    }
    img
}

/// 模型能力元数据。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelMeta {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub context: u64,
}

/// models.dev 模型目录（精简索引，缓存 7 天）。
pub struct ModelCatalog {
    models: HashMap<String, ModelMeta>,
}

const CATALOG_URL: &str = "https://models.dev/api.json";
/// 同名模型出现在多家平台时，优先采用这些官方来源的数据。
const CANONICAL: &[&str] = &[
    "openai",
    "anthropic",
    "google",
    "deepseek",
    "alibaba",
    "alibaba-cn",
    "zhipuai",
    "moonshotai",
    "moonshotai-cn",
    "mistral",
    "xai",
    "minimax",
];

impl ModelCatalog {
    /// 读缓存；缓存不存在或超过 7 天时联网更新（失败时退回旧缓存或空目录）。
    pub fn load(cache: &Path) -> Self {
        let fresh = std::fs::metadata(cache)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age < Duration::from_secs(7 * 24 * 3600));
        let read_cache = || {
            std::fs::read_to_string(cache)
                .ok()
                .and_then(|s| serde_json::from_str::<HashMap<String, ModelMeta>>(&s).ok())
        };
        if fresh && let Some(models) = read_cache() {
            return Self { models };
        }
        match Self::download() {
            Ok(models) => {
                if let Some(dir) = cache.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Ok(s) = serde_json::to_string(&models) {
                    let _ = std::fs::write(cache, s);
                }
                Self { models }
            }
            Err(e) => {
                tracing::warn!("models.dev 目录获取失败：{e}");
                Self {
                    models: read_cache().unwrap_or_default(),
                }
            }
        }
    }

    fn download() -> Result<HashMap<String, ModelMeta>, EngineError> {
        let (status, text) = read_text(agent(Duration::from_secs(30)).get(CATALOG_URL).call())?;
        check_status(status, &text)?;
        let v = parse_json(&text)?;
        Ok(Self::index(&v))
    }

    fn index(v: &Value) -> HashMap<String, ModelMeta> {
        let mut out: HashMap<String, (ModelMeta, bool)> = HashMap::new();
        let Some(providers) = v.as_object() else {
            return HashMap::new();
        };
        for (pid, p) in providers {
            let canonical = CANONICAL.contains(&pid.as_str());
            let Some(models) = p["models"].as_object() else {
                continue;
            };
            for (mid, m) in models {
                let meta = ModelMeta {
                    name: m["name"].as_str().unwrap_or("").to_owned(),
                    vision: m["modalities"]["input"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x == "image")),
                    reasoning: m["reasoning"].as_bool().unwrap_or(false),
                    context: m["limit"]["context"].as_u64().unwrap_or(0),
                };
                let short = mid.rsplit('/').next().unwrap_or(mid).to_lowercase();
                for key in [mid.to_lowercase(), short] {
                    match out.get(&key) {
                        Some((_, true)) => {}
                        Some(_) if !canonical => {}
                        _ => {
                            out.insert(key, (meta.clone(), canonical));
                        }
                    }
                }
            }
        }
        out.into_iter().map(|(k, (m, _))| (k, m)).collect()
    }

    pub fn get(&self, model: &str) -> Option<&ModelMeta> {
        let id = model.to_lowercase();
        self.models
            .get(&id)
            .or_else(|| self.models.get(id.rsplit('/').next().unwrap_or(&id)))
    }

    /// 补全模型条目中缺失的能力字段：先查目录，再按名字推断视觉能力。
    pub fn enrich(&self, m: &mut ModelEntry) {
        if let Some(meta) = self.get(&m.id) {
            if m.name.is_empty() {
                m.name = meta.name.clone();
            }
            m.vision = m.vision.or(Some(meta.vision));
            m.reasoning = m.reasoning.or(Some(meta.reasoning));
            if m.context.is_none() && meta.context > 0 {
                m.context = Some(meta.context);
            }
        }
        if m.vision.is_none() && guess_vision(&m.id) {
            m.vision = Some(true);
        }
    }
}

/// 按模型名推断是否支持图片输入（目录里查不到时使用）。
pub fn guess_vision(model: &str) -> bool {
    let m = model.to_lowercase();
    [
        "vl",
        "vision",
        "4o",
        "gpt-4.1",
        "gpt-5",
        "gemini",
        "claude",
        "glm-4v",
        "llava",
        "pixtral",
        "kimi-vl",
        "minicpm-v",
        "internvl",
        "ocr",
        "deepseek-flash",
    ]
    .iter()
    .any(|k| m.contains(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_consistent() {
        let all = presets();
        let mut ids: Vec<_> = all.iter().map(|p| p.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len(), "预设 id 重复");
        for p in &all {
            assert!(
                p.extra.is_empty() || serde_json::from_str::<Value>(p.extra).is_ok(),
                "{}",
                p.id
            );
            assert!(p.key_url.starts_with("http"), "{}", p.id);
            assert!(
                p.model.is_empty() || p.models.contains(&p.model),
                "{}",
                p.id
            );
        }
        let ds = preset("deepseek").unwrap();
        let cfg = LlmConfig::from_preset(&ds, Some("k".into()), "", "");
        assert_eq!(cfg.model, "deepseek-flash");
        assert_eq!(cfg.extra["thinking"]["type"], "disabled");
    }

    #[test]
    fn missing_model_is_not_configured() {
        let custom = preset("custom").unwrap();
        let cfg = LlmConfig::from_preset(&custom, None, "", "");
        assert!(matches!(
            LlmClient::new(cfg),
            Err(EngineError::NotConfigured(_))
        ));
    }

    #[test]
    fn parses_model_lists() {
        let v: Value = serde_json::from_str(
            r#"{"object":"list","data":[
              {"id":"deepseek-v4-pro","input_modalities":["text"],"context_window":1048576,"effort":{}},
              {"id":"deepseek-flash","name":"DeepSeek-V4.1-Flash","input_modalities":["text","image"]},
              {"id":"models/gemini-2.5-flash"}]}"#,
        )
        .unwrap();
        let m = parse_models(&v);
        assert_eq!(
            m.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
            ["deepseek-flash", "deepseek-v4-pro", "gemini-2.5-flash"]
        );
        assert_eq!(m[0].vision, Some(true));
        assert_eq!(m[0].name, "DeepSeek-V4.1-Flash");
        assert_eq!(m[1].vision, Some(false));
        assert_eq!(m[1].context, Some(1_048_576));
        assert_eq!(m[1].reasoning, Some(true));
        assert_eq!(m[2].vision, None);
    }

    #[test]
    fn catalog_index_prefers_canonical() {
        let v: Value = serde_json::from_str(
            r#"{
              "someproxy": {"models": {"gpt-4.1": {"name":"proxy", "modalities":{"input":["text"]}}}},
              "openai": {"models": {"gpt-4.1": {"name":"GPT-4.1","reasoning":false,
                 "modalities":{"input":["text","image"]},"limit":{"context":1047576}}}},
              "openrouter": {"models": {"qwen/qwen3-vl": {"name":"Qwen3 VL","modalities":{"input":["text","image"]}}}}
            }"#,
        )
        .unwrap();
        let cat = ModelCatalog {
            models: ModelCatalog::index(&v),
        };
        let m = cat.get("gpt-4.1").unwrap();
        assert!(m.vision);
        assert_eq!(m.name, "GPT-4.1");
        assert!(cat.get("Qwen/qwen3-vl").unwrap().vision);
        let mut e = ModelEntry {
            id: "my-vl-model".into(),
            ..Default::default()
        };
        cat.enrich(&mut e);
        assert_eq!(e.vision, Some(true));
    }

    #[test]
    fn settings_target_and_terms_fallback() {
        let s = LlmSettings::initial("deepseek", "", "");
        let (p, m) = s.target(feature::TRANSLATE).unwrap();
        assert_eq!(p.id, "deepseek");
        assert_eq!(m, "deepseek-flash");
        assert!(s.target(feature::TERMS).is_some());
        assert!(
            s.provider("deepseek")
                .unwrap()
                .models
                .iter()
                .any(|m| m.enabled)
        );
    }

    #[test]
    fn digits_image_is_drawn() {
        let img = digits_image();
        assert!(img.pixels().any(|p| p.0 == [0, 0, 0]));
    }

    /// 需要 `DEEPSEEK_API_KEY`：列模型 + 文本与视觉测试。
    #[test]
    #[ignore]
    fn live_deepseek_models_and_test() {
        let Ok(key) = std::env::var("DEEPSEEK_API_KEY") else {
            return;
        };
        let ds = preset("deepseek").unwrap();
        let client = LlmClient::new(LlmConfig::from_preset(&ds, Some(key), "", "")).unwrap();
        let models = client.list_models().unwrap();
        eprintln!("{models:#?}");
        assert!(models.iter().any(|m| m.id == "deepseek-flash"));
        let r = test_model(&client, true);
        eprintln!("{r:#?}");
        assert!(r.ok);
        assert_eq!(r.vision_ok, Some(true));
    }
}
