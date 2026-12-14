// AI 服务（大模型服务商）：预设、获取模型列表、测试。密钥用 online.ts 的 secretSet，引擎名见 llmSecretId。
import { invoke } from "@tauri-apps/api/core";

export type ProviderGroup = "vendor" | "aggregator" | "local";

export interface LlmPreset {
  id: string;
  name: string;
  group: ProviderGroup;
  baseUrl: string;
  model: string;
  models: string[];
  keyUrl: string;
  needsKey: boolean;
  extra: string;
  note: string;
  verified: boolean;
}

export interface ModelEntry {
  id: string;
  enabled: boolean;
  name: string;
  vision: boolean | null;
  reasoning: boolean | null;
  context: number | null;
}

export interface ProviderConfig {
  id: string;
  preset: string;
  name: string;
  enabled: boolean;
  baseUrl: string;
  models: ModelEntry[];
  extra: string;
  timeout: number;
  concurrency: number;
  qps: number;
}

export interface ModelRef {
  provider: string;
  model: string;
}

export interface LlmSettings {
  providers: ProviderConfig[];
  assign: Record<string, ModelRef>;
}

export interface LlmTestResult {
  ok: boolean;
  elapsedMs: number;
  reply: string;
  visionOk: boolean | null;
  error: string | null;
}

/** 使用大模型的功能；vision 表示需要图片输入。 */
export const FEATURES = [
  { key: "translate", vision: false },
  { key: "terms", vision: false },
  { key: "review", vision: true },
  { key: "ocr", vision: true },
  { key: "formula", vision: true },
] as const;

export type FeatureKey = (typeof FEATURES)[number]["key"];

/** 凭据管理器中的条目名（沿用旧版 vlm_ 前缀，已保存的密钥无需重填）。 */
export const llmSecretId = (providerId: string) => `vlm_${providerId}`;

export const llmPresets = () => invoke<LlmPreset[]>("llm_presets");

export const llmModels = (provider: ProviderConfig) => invoke<ModelEntry[]>("llm_models", { provider });

export const llmTest = (provider: ProviderConfig, model: string, vision: boolean) =>
  invoke<LlmTestResult>("llm_test", { provider, model, vision });

export function newProvider(p: LlmPreset, existing: ProviderConfig[]): ProviderConfig {
  let id = p.id;
  for (let i = 2; existing.some((x) => x.id === id); i++) id = `${p.id}_${i}`;
  return {
    id,
    preset: p.id,
    name: id === p.id ? "" : `${p.name} ${id.split("_").pop()}`,
    enabled: true,
    baseUrl: "",
    models: p.models.map((m) => ({
      id: m,
      enabled: m === p.model,
      name: "",
      vision: null,
      reasoning: null,
      context: null,
    })),
    extra: "",
    timeout: 120,
    concurrency: 8,
    qps: 0,
  };
}

/** 上下文长度的简写：1048576 → 1M，131072 → 128K。 */
export function formatContext(n: number | null): string {
  if (!n) return "";
  if (n >= 1_000_000) return `${Math.round(n / 1_048_576) || 1}M`;
  return `${Math.round(n / 1024)}K`;
}
