//! 引擎池：按当前引擎设置懒加载并复用本地引擎实例；设置变化时重建。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anytools_core::Guard;
use anytools_core::OcrEngine;
use anytools_core::review::ReviewSetup;
use anytools_engines::llm::{self, LlmClient, LlmConfig, LlmSettings};
use anytools_engines::online::{self, OnlineConfig, Preset};
use anytools_engines::vlm::{VlmEngine, VlmReviewer};
use anytools_engines::{
    ChainEngine, FormulaEngine, FormulaModel, LocalConfig, LocalEngine, formula,
};

use crate::secrets;
use crate::settings::{EngineSettings, OnlineSettings, VlmSettings};

/// 按“AI 服务”设置构造某个功能（见 [`llm::feature`]）使用的客户端。
pub fn llm_client(s: &LlmSettings, feature: &str) -> Result<LlmClient, String> {
    let label = match feature {
        llm::feature::REVIEW => "OCR 复核",
        llm::feature::OCR => "视觉大模型识别",
        llm::feature::TRANSLATE => "文档翻译",
        llm::feature::TERMS => "术语提取",
        llm::feature::FORMULA => "公式识别",
        _ => feature,
    };
    let (p, model) = s
        .target(feature)
        .ok_or_else(|| format!("请先在“AI 服务”中为{label}选择模型"))?;
    if !p.enabled {
        return Err(format!("服务商 {} 已停用", p.display_name()));
    }
    let key =
        anytools_engines::credentials::lookup(&llm::secret_id(&p.id), "api_key").map(|(v, _)| v);
    let needs_key = llm::preset(&p.preset).is_some_and(|x| x.needs_key);
    if needs_key && key.is_none() {
        return Err(format!(
            "请先在“AI 服务”中填写 {} 的 API Key",
            p.display_name()
        ));
    }
    LlmClient::new(LlmConfig::from_provider(p, key, &model)).map_err(|e| e.to_string())
}

/// 视觉大模型客户端（OCR 复核或视觉识别）。
pub fn vlm_client(v: &VlmSettings, feature: &str) -> Result<LlmClient, String> {
    llm_client(&v.llm, feature)
}

/// 文档任务的复核设置；未开启时为 `None`。
pub fn review_setup(v: &VlmSettings) -> Result<Option<ReviewSetup>, String> {
    if !v.review.enabled {
        return Ok(None);
    }
    Ok(Some(ReviewSetup {
        reviewer: Arc::new(VlmReviewer::new(
            vlm_client(v, llm::feature::REVIEW)?,
            Guard::default(),
        )),
        concurrency: v.review.concurrency.clamp(1, 16),
        grace: std::time::Duration::from_secs_f32(v.review.grace.clamp(0.0, 600.0)),
        low_conf: (v.review.low_conf > 0.0).then_some(v.review.low_conf),
    }))
}

/// 在线引擎配置：设置中的非密钥字段 + 凭据管理器中的密钥。
pub fn online_config(preset: &Preset, online: &OnlineSettings) -> OnlineConfig {
    let mut fields = online
        .engines
        .get(&preset.info.id)
        .cloned()
        .unwrap_or_default();
    for f in preset.fields.iter().filter(|f| f.secret) {
        if let Some(v) = secrets::get(&preset.info.id, f.key) {
            fields.insert(f.key.to_owned(), v);
        }
    }
    OnlineConfig {
        fields,
        timeout_secs: online.timeout,
    }
}

/// 构造单个在线引擎。
pub fn build_online(id: &str, online: &OnlineSettings) -> Result<Arc<dyn OcrEngine>, String> {
    let preset = online::presets()
        .into_iter()
        .find(|p| p.info.id == id)
        .ok_or_else(|| format!("未知的在线引擎：{id}"))?;
    online::build(id, online_config(&preset, online)).map_err(|e| e.to_string())
}

struct Pool {
    key: Option<EngineSettings>,
    engines: Vec<Arc<LocalEngine>>,
}

/// 已加载的公式模型：(模型或大模型目标, 设备, 实例)。
type FormulaSlot = Option<(String, String, Arc<FormulaModel>)>;

pub struct EngineState {
    models_dir: PathBuf,
    pool: Mutex<Pool>,
    formula: Mutex<FormulaSlot>,
}

impl EngineState {
    pub fn new(models_dir: PathBuf) -> Self {
        Self {
            models_dir,
            pool: Mutex::new(Pool {
                key: None,
                engines: Vec::new(),
            }),
            formula: Mutex::new(None),
        }
    }

    /// 开启了公式识别时取得公式模型（首次加载可能需要下载数百 MB）；各任务共用一份。
    /// 公式模型为 [`formula::LLM_MODEL`] 时交给“AI 服务”里为公式识别（未设置时为视觉大模型识别）选的模型。
    pub fn formula_model(
        &self,
        settings: &EngineSettings,
        vlm: &VlmSettings,
    ) -> Result<Option<Arc<FormulaModel>>, String> {
        if !settings.formula {
            return Ok(None);
        }
        let use_llm = settings.formula_model == formula::LLM_MODEL;
        // 缓存键：本地模型名，或大模型的服务商 / 模型（换了模型要重建客户端）
        let key = if use_llm {
            let (p, m) = vlm
                .llm
                .target(llm::feature::FORMULA)
                .ok_or_else(|| "请先在“AI 服务”中为公式识别选择模型".to_string())?;
            format!("llm:{}/{m}/{}", p.id, p.effective_base_url())
        } else {
            settings.formula_model.clone()
        };
        let mut slot = self
            .formula
            .lock()
            .map_err(|_| "公式模型状态已损坏".to_string())?;
        if let Some((m, d, model)) = slot.as_ref()
            && *m == key
            && *d == settings.device
        {
            return Ok(Some(Arc::clone(model)));
        }
        *slot = None;
        let local = LocalConfig {
            device: settings.device(),
            models_dir: Some(self.models_dir.clone()),
            ..Default::default()
        };
        let model = if use_llm {
            FormulaModel::with_llm(vlm_client(vlm, llm::feature::FORMULA)?, &local)
        } else {
            FormulaModel::new(&settings.formula_model, &local)
        };
        let model = Arc::new(model.map_err(|e| e.to_string())?);
        *slot = Some((key, settings.device.clone(), Arc::clone(&model)));
        Ok(Some(model))
    }

    /// 取得 `n` 个引擎实例（不足时加载；首次使用可能需要下载模型，耗时较长）。
    pub fn engines(
        &self,
        settings: &EngineSettings,
        n: usize,
    ) -> Result<Vec<Arc<dyn OcrEngine>>, String> {
        let mut pool = self.pool.lock().map_err(|_| "引擎状态已损坏".to_string())?;
        let key = settings.local_key();
        if pool.key.as_ref() != Some(&key) {
            pool.engines.clear();
            pool.key = Some(key);
        }
        while pool.engines.len() < n.max(1) {
            let engine = LocalEngine::new(LocalConfig {
                model: settings.model(),
                device: settings.device(),
                models_dir: Some(self.models_dir.clone()),
                textline_orientation: settings.textline_orientation,
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
            pool.engines.push(Arc::new(engine));
        }
        Ok(pool
            .engines
            .iter()
            .take(n.max(1))
            .map(|e| Arc::clone(e) as Arc<dyn OcrEngine>)
            .collect())
    }

    /// 按设置的引擎链构造任务用的引擎；开启公式识别时每个引擎外面再包一层 [`FormulaEngine`]。
    /// `n` 为空时自动决定并行数：链中有本地引擎时按本地设置，否则按在线并发数。
    /// 没有密钥等无法构造的在线引擎直接跳过；全部不可用时报错。
    pub fn task_engines(
        &self,
        es: &EngineSettings,
        online: &OnlineSettings,
        vlm_settings: &VlmSettings,
        n: Option<usize>,
    ) -> Result<Vec<Arc<dyn OcrEngine>>, String> {
        let chain: Vec<&str> = if online.chain.is_empty() {
            vec!["local"]
        } else {
            online.chain.iter().map(String::as_str).collect()
        };
        // “vlm”（视觉大模型识别）也需要本地引擎提供行框
        let has_local = chain.contains(&"local") || chain.contains(&"vlm");
        let n = n
            .unwrap_or(if has_local {
                es.worker_count()
            } else {
                online.concurrency.clamp(1, 16)
            })
            .max(1);
        let locals = if has_local {
            self.engines(es, n)?
        } else {
            Vec::new()
        };
        let mut shared: Vec<Option<Arc<dyn OcrEngine>>> = Vec::new();
        let mut errors = Vec::new();
        // 链中的“vlm”：每个并行实例一个 VlmEngine，行框来自同序号的本地引擎
        let mut vlm_client_ok: Option<Result<(), String>> = None;
        for id in &chain {
            if *id == "local" {
                shared.push(None);
                continue;
            }
            if *id == "vlm" {
                let r = vlm_client(vlm_settings, llm::feature::OCR).map(|_| ());
                if let Err(e) = &r {
                    errors.push(format!("视觉大模型：{e}"));
                } else {
                    shared.push(None);
                }
                vlm_client_ok = Some(r);
                continue;
            }
            match build_online(id, online) {
                Ok(e) => shared.push(Some(e)),
                Err(e) => {
                    tracing::warn!(engine = id, error = %e, "在线引擎不可用，已跳过");
                    errors.push(format!("{id}：{e}"));
                }
            }
        }
        if shared.is_empty() {
            return Err(format!("没有可用的引擎（{}）", errors.join("；")));
        }
        let formula = self.formula_model(es, vlm_settings)?;
        let ids: Vec<&str> = chain
            .iter()
            .copied()
            .filter(|id| *id != "vlm" || matches!(vlm_client_ok, Some(Ok(()))))
            .filter(|id| {
                *id == "local"
                    || *id == "vlm"
                    || !errors.iter().any(|e| e.starts_with(&format!("{id}：")))
            })
            .collect();
        (0..n)
            .map(|i| {
                let list = shared
                    .iter()
                    .zip(&ids)
                    .map(|(s, id)| -> Result<Arc<dyn OcrEngine>, String> {
                        Ok(match s {
                            Some(e) => Arc::clone(e),
                            None if *id == "vlm" => {
                                let client = vlm_client(vlm_settings, llm::feature::OCR)?;
                                let name = format!("视觉大模型 {}", client.model());
                                Arc::new(VlmEngine::new(
                                    "vlm",
                                    &name,
                                    client,
                                    Some(Arc::clone(&locals[i])),
                                ))
                            }
                            None => Arc::clone(&locals[i]),
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                let engine = if list.len() == 1 {
                    Arc::clone(&list[0])
                } else {
                    Arc::new(ChainEngine::new(list)) as Arc<dyn OcrEngine>
                };
                Ok(match &formula {
                    Some(m) => {
                        Arc::new(FormulaEngine::new(engine, Arc::clone(m))) as Arc<dyn OcrEngine>
                    }
                    None => engine,
                })
            })
            .collect()
    }

    pub fn models_dir(&self) -> &PathBuf {
        &self.models_dir
    }
}
