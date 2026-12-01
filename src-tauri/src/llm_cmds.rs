//! “AI 服务”命令：服务商预设、获取模型列表（含能力探测）、测试模型。
//! 密钥读写沿用 `secret_status` / `secret_set`，引擎名为 [`llm::secret_id`]。

use anytools_engines::llm::{
    self, LlmClient, LlmConfig, LlmPreset, ModelCatalog, ModelEntry, ProviderConfig, TestResult,
};
use tauri::{AppHandle, Manager};

#[tauri::command]
pub fn llm_presets() -> Vec<LlmPreset> {
    llm::presets()
}

fn client(p: &ProviderConfig, model: &str) -> Result<LlmClient, String> {
    let key =
        anytools_engines::credentials::lookup(&llm::secret_id(&p.id), "api_key").map(|(v, _)| v);
    let needs_key = llm::preset(&p.preset).is_some_and(|x| x.needs_key);
    if needs_key && key.is_none() {
        return Err("请先填写 API Key".into());
    }
    // 列模型时模型名不重要，给个占位以通过校验
    let model = if model.is_empty() { "-" } else { model };
    LlmClient::new(LlmConfig::from_provider(p, key, model)).map_err(|e| e.to_string())
}

/// 从服务商获取模型列表，并补全视觉 / 推理 / 上下文等能力信息。
/// 已启用的模型保持启用；列表里没有、但用户手动添加过的模型保留在末尾。
#[tauri::command]
pub async fn llm_models(
    app: AppHandle,
    provider: ProviderConfig,
) -> Result<Vec<ModelEntry>, String> {
    let cache = app
        .path()
        .app_cache_dir()
        .map_err(|e| e.to_string())?
        .join("models-dev.json");
    tauri::async_runtime::spawn_blocking(move || {
        let mut list = client(&provider, "")?
            .list_models()
            .map_err(|e| e.to_string())?;
        let catalog = ModelCatalog::load(&cache);
        for m in &mut list {
            catalog.enrich(m);
            if let Some(old) = provider.models.iter().find(|o| o.id == m.id) {
                m.enabled = old.enabled;
            }
        }
        for old in &provider.models {
            if !list.iter().any(|m| m.id == old.id) {
                list.push(old.clone());
            }
        }
        // 一个都没启用时，默认启用预设的默认模型
        if !list.iter().any(|m| m.enabled)
            && let Some(p) = llm::preset(&provider.preset)
            && let Some(m) = list.iter_mut().find(|m| m.id == p.model)
        {
            m.enabled = true;
        }
        Ok(list)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 测试一个模型：发一个很小的请求并计时；`vision` 为真时再测图片输入。
#[tauri::command]
pub async fn llm_test(
    provider: ProviderConfig,
    model: String,
    vision: bool,
) -> Result<TestResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let c = client(&provider, &model)?;
        Ok(llm::test_model(&c, vision))
    })
    .await
    .map_err(|e| e.to_string())?
}
