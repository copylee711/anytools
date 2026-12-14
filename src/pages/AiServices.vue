<script setup lang="ts">
// AI 服务：统一管理大模型服务商（密钥、地址、模型列表与能力探测、测试），
// 并为各功能（PDF 翻译、术语提取、OCR 复核、视觉大模型识别）选择模型。
import { computed, onMounted, reactive, ref, watch } from "vue";
import { isTauri } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  NButton,
  NCheckbox,
  NCollapse,
  NCollapseItem,
  NInput,
  NInputNumber,
  NModal,
  NPopconfirm,
  NSelect,
  NSwitch,
  type SelectGroupOption,
  type SelectOption,
  useMessage,
} from "naive-ui";
import { useI18n } from "vue-i18n";

import {
  FEATURES,
  formatContext,
  type LlmPreset,
  llmModels,
  llmPresets,
  llmSecretId,
  llmTest,
  type LlmTestResult,
  type ModelEntry,
  newProvider,
  type ProviderConfig,
  type ProviderGroup,
} from "../api/llm";
import { secretSet, secretStatus } from "../api/online";
import AppIcon from "../components/AppIcon.vue";
import Group from "../components/ui/Group.vue";
import Row from "../components/ui/Row.vue";
import { useSettings } from "../stores/settings";

const { t } = useI18n();
const message = useMessage();
const settings = useSettings();
const llm = computed(() => settings.s.llm);

const presets = ref<LlmPreset[]>([]);
const presetOf = (p: ProviderConfig) => presets.value.find((x) => x.id === p.preset);
/** 各服务商已保存密钥的末 4 位（null 为未保存） */
const keyTails = reactive<Record<string, string | null>>({});
const selectedId = ref<string | null>(null);
const selected = computed(() => llm.value.providers.find((p) => p.id === selectedId.value) ?? null);
/** 模板里在 v-if="selected" 之内使用，按非空处理 */
const cur = computed(() => selected.value as ProviderConfig);
const selectedPreset = computed(() => (selected.value ? presetOf(selected.value) : undefined));

async function refreshKey(id: string) {
  if (!isTauri()) return;
  const s = await secretStatus(llmSecretId(id));
  keyTails[id] = s.api_key ?? null;
}

onMounted(async () => {
  if (!isTauri()) return;
  presets.value = await llmPresets();
  await Promise.all(llm.value.providers.map((p) => refreshKey(p.id)));
  selectedId.value = llm.value.providers[0]?.id ?? null;
});

const displayName = (p: ProviderConfig) => p.name.trim() || presetOf(p)?.name || p.id;
/** 可用：已启用且有密钥（或不需要密钥） */
const ready = (p: ProviderConfig) => p.enabled && (!presetOf(p)?.needsKey || !!keyTails[p.id]);
const enabledCount = (p: ProviderConfig) => p.models.filter((m) => m.enabled).length;

// ---------------- 添加 / 删除服务商 ----------------
const adding = ref(false);
const groups: ProviderGroup[] = ["vendor", "aggregator", "local"];

function add(p: LlmPreset) {
  const cfg = newProvider(p, llm.value.providers);
  llm.value.providers.push(cfg);
  keyTails[cfg.id] = null;
  selectedId.value = cfg.id;
  adding.value = false;
  if (!p.needsKey) fetchModels();
}

async function remove(p: ProviderConfig) {
  llm.value.providers = llm.value.providers.filter((x) => x.id !== p.id);
  for (const [k, r] of Object.entries(llm.value.assign)) if (r.provider === p.id) delete llm.value.assign[k];
  await secretSet(llmSecretId(p.id), "api_key", "").catch(() => {});
  selectedId.value = llm.value.providers[0]?.id ?? null;
}

// ---------------- 密钥 ----------------
const keyDraft = ref("");
watch(selectedId, () => {
  keyDraft.value = "";
  filter.value = "";
});

async function saveKey() {
  const p = selected.value;
  if (!p || !keyDraft.value.trim()) return;
  try {
    await secretSet(llmSecretId(p.id), "api_key", keyDraft.value.trim());
    keyDraft.value = "";
    await refreshKey(p.id);
    message.success(t("online.saved"));
    // 填好密钥后自动获取模型列表
    fetchModels();
  } catch (e) {
    message.error(String(e));
  }
}

async function clearKey() {
  const p = selected.value;
  if (!p) return;
  await secretSet(llmSecretId(p.id), "api_key", "");
  await refreshKey(p.id);
}

// ---------------- 模型 ----------------
const fetching = ref(false);
const filter = ref("");
const newModel = ref("");

async function fetchModels() {
  const p = selected.value;
  if (!p) return;
  fetching.value = true;
  try {
    const list = await llmModels(JSON.parse(JSON.stringify(p)) as ProviderConfig);
    p.models = list;
    message.success(t("ai.fetched", { n: list.length }));
  } catch (e) {
    message.error(t("ai.fetchFailed", { e: String(e) }));
  } finally {
    fetching.value = false;
  }
}

function addModel() {
  const p = selected.value;
  const id = newModel.value.trim();
  if (!p || !id) return;
  if (!p.models.some((m) => m.id === id))
    p.models.push({ id, enabled: true, name: "", vision: null, reasoning: null, context: null });
  newModel.value = "";
}

const visibleModels = computed<ModelEntry[]>(() => {
  const p = selected.value;
  if (!p) return [];
  const q = filter.value.trim().toLowerCase();
  const list = q
    ? p.models.filter((m) => m.id.toLowerCase().includes(q) || m.name.toLowerCase().includes(q))
    : p.models;
  // 已启用的排在前面
  return [...list].sort((a, b) => Number(b.enabled) - Number(a.enabled));
});

const tests = reactive<Record<string, LlmTestResult | "running">>({});
const testKey = (p: ProviderConfig, m: string) => `${p.id}/${m}`;
const resultOf = (p: ProviderConfig, m: string) => {
  const r = tests[testKey(p, m)];
  return r && r !== "running" ? r : null;
};

async function test(m: ModelEntry) {
  const p = selected.value;
  if (!p) return;
  const k = testKey(p, m.id);
  tests[k] = "running";
  try {
    const r = await llmTest(JSON.parse(JSON.stringify(p)) as ProviderConfig, m.id, m.vision !== false);
    tests[k] = r;
    // 测试结果反过来修正视觉能力标记
    if (r.ok && r.visionOk !== null) m.vision = r.visionOk;
  } catch (e) {
    tests[k] = { ok: false, elapsedMs: 0, reply: "", visionOk: null, error: String(e) };
  }
}

function resultLabel(r: LlmTestResult | null): string {
  if (!r) return "";
  if (!r.ok) return t("ai.testFailed");
  const v = r.visionOk === null ? "" : ` · ${r.visionOk ? t("ai.visionOk") : t("ai.visionNo")}`;
  return `${r.elapsedMs} ms${v}`;
}

// ---------------- 功能使用的模型 ----------------
function featureOptions(vision: boolean): SelectGroupOption[] {
  return llm.value.providers
    .filter((p) => p.enabled)
    .map((p) => ({
      type: "group" as const,
      label: displayName(p) + (ready(p) ? "" : ` · ${t("ai.noKey")}`),
      key: p.id,
      children: p.models
        .filter((m) => m.enabled && (!vision || m.vision !== false))
        .map((m): SelectOption => ({
          label: m.id,
          value: `${p.id}\u0000${m.id}`,
          disabled: !ready(p),
        })),
    }))
    .filter((g) => g.children.length > 0);
}

function featureValue(key: string): string | null {
  const r = llm.value.assign[key];
  return r?.provider ? `${r.provider}\u0000${r.model}` : null;
}

function setFeature(key: string, v: string | null) {
  if (!v) {
    delete llm.value.assign[key];
    return;
  }
  const [provider, model] = v.split("\u0000");
  llm.value.assign[key] = { provider, model };
}

const extraError = computed(() => {
  const s = selected.value?.extra.trim();
  if (!s) return "";
  try {
    const v = JSON.parse(s);
    return v && typeof v === "object" && !Array.isArray(v) ? "" : t("ai.extraObject");
  } catch (e) {
    return String(e);
  }
});
</script>

<template>
  <section class="page">
    <header class="page-head">
      <h1>{{ t("ai.title") }}</h1>
      <p>{{ t("ai.desc") }}</p>
    </header>

    <div class="scroll">
      <Group :title="t('ai.features')" :footer="t('ai.featuresHint')">
        <Row v-for="f in FEATURES" :key="f.key" :label="t(`ai.feature.${f.key}`)" :hint="t(`ai.featureHint.${f.key}`)">
          <NSelect
            :value="featureValue(f.key)"
            :options="featureOptions(f.vision)"
            :placeholder="
              f.key === 'terms' ? t('ai.sameAsTranslate') : f.key === 'formula' ? t('ai.sameAsOcr') : t('ai.pickModel')
            "
            filterable
            clearable
            size="small"
            style="width: 300px"
            @update:value="(v: string | null) => setFeature(f.key, v)"
          />
        </Row>
      </Group>

      <h3 class="section">{{ t("ai.providers") }}</h3>
      <div class="providers card">
        <aside class="list">
          <button
            v-for="p in llm.providers"
            :key="p.id"
            class="item"
            :class="{ active: p.id === selectedId, off: !p.enabled }"
            @click="selectedId = p.id"
          >
            <span class="avatar">{{ displayName(p).slice(0, 1) }}</span>
            <span class="meta">
              <span class="name">{{ displayName(p) }}</span>
              <small>{{ t("ai.modelsOn", { n: enabledCount(p) }) }}</small>
            </span>
            <span class="dot" :class="{ ok: ready(p) }" :title="ready(p) ? t('ai.ready') : t('ai.noKey')" />
          </button>
          <NButton class="add" size="small" dashed block @click="adding = true">
            <template #icon><AppIcon name="plus" :size="15" /></template>
            {{ t("ai.add") }}
          </NButton>
        </aside>

        <div v-if="selected" class="detail">
          <div class="detail-head">
            <NInput
              v-model:value="cur.name"
              size="small"
              class="title-input"
              :placeholder="selectedPreset?.name ?? cur.id"
            />
            <span v-if="selectedPreset?.verified" class="tag ok">{{ t("ai.verified") }}</span>
            <span class="grow" />
            <NSwitch v-model:value="cur.enabled" size="small" />
            <NPopconfirm @positive-click="remove(cur)">
              <template #trigger>
                <NButton size="small" quaternary>{{ t("ai.remove") }}</NButton>
              </template>
              {{ t("ai.removeConfirm", { name: displayName(cur) }) }}
            </NPopconfirm>
          </div>
          <p v-if="selectedPreset?.note" class="note">{{ selectedPreset.note }}</p>

          <div class="fields">
            <label v-if="selectedPreset?.needsKey !== false">
              <span>API Key</span>
              <div class="inline">
                <NInput
                  v-model:value="keyDraft"
                  type="password"
                  show-password-on="click"
                  size="small"
                  :placeholder="
                    keyTails[cur.id] ? t('online.savedTail', { tail: keyTails[cur.id] }) : t('online.enter')
                  "
                  @keyup.enter="saveKey"
                  @blur="saveKey"
                />
                <NButton v-if="keyTails[cur.id]" size="small" quaternary @click="clearKey">
                  {{ t("online.clear") }}
                </NButton>
                <NButton v-if="selectedPreset?.keyUrl" size="small" secondary @click="openUrl(selectedPreset.keyUrl)">
                  {{ selectedPreset.needsKey ? t("online.getKey") : t("vlm.docs") }}
                  <template #icon><AppIcon name="external" :size="14" /></template>
                </NButton>
              </div>
            </label>
            <label>
              <span>{{ t("vlm.baseUrl") }}</span>
              <NInput
                v-model:value="cur.baseUrl"
                size="small"
                :placeholder="selectedPreset?.baseUrl || 'https://…/v1'"
              />
            </label>
          </div>

          <div class="models-head">
            <strong>{{ t("ai.models") }}</strong>
            <NInput v-model:value="filter" size="small" clearable :placeholder="t('ai.search')" class="search" />
            <NButton size="small" type="primary" secondary :loading="fetching" @click="fetchModels">
              {{ t("ai.fetch") }}
            </NButton>
          </div>
          <div class="models">
            <div v-for="m in visibleModels" :key="m.id" class="model" :class="{ on: m.enabled }">
              <NCheckbox v-model:checked="m.enabled" />
              <div class="mname">
                <span class="mid">{{ m.id }}</span>
                <small v-if="m.name">{{ m.name }}</small>
              </div>
              <span v-if="m.vision" class="tag cap">{{ t("ai.vision") }}</span>
              <span v-if="m.reasoning" class="tag cap">{{ t("ai.reasoning") }}</span>
              <span v-if="m.context" class="tag">{{ formatContext(m.context) }}</span>
              <span class="grow" />
              <span
                v-if="resultOf(cur, m.id)"
                class="result"
                :class="{ ok: resultOf(cur, m.id)?.ok }"
                :title="resultOf(cur, m.id)?.error ?? resultOf(cur, m.id)?.reply"
              >
                {{ resultLabel(resultOf(cur, m.id)) }}
              </span>
              <NButton
                size="tiny"
                quaternary
                :loading="tests[testKey(cur, m.id)] === 'running'"
                :disabled="!ready(cur)"
                @click="test(m)"
              >
                {{ t("online.test") }}
              </NButton>
            </div>
            <p v-if="!visibleModels.length" class="empty">{{ t("ai.noModels") }}</p>
          </div>
          <div class="inline add-model">
            <NInput v-model:value="newModel" size="small" :placeholder="t('ai.addModel')" @keyup.enter="addModel" />
            <NButton size="small" :disabled="!newModel.trim()" @click="addModel">{{ t("ai.addModelBtn") }}</NButton>
          </div>

          <NCollapse class="advanced">
            <NCollapseItem :title="t('ai.advanced')" name="adv">
              <div class="fields">
                <label>
                  <span>{{ t("ai.extra") }}</span>
                  <NInput
                    v-model:value="cur.extra"
                    type="textarea"
                    size="small"
                    :autosize="{ minRows: 2, maxRows: 6 }"
                    :placeholder="selectedPreset?.extra || '{&quot;temperature&quot;: 0.3}'"
                    :status="extraError ? 'error' : undefined"
                  />
                  <small v-if="extraError" class="err">{{ extraError }}</small>
                  <small v-else>{{ t("ai.extraHint") }}</small>
                </label>
                <div class="nums">
                  <label>
                    <span>{{ t("ai.concurrency") }}</span>
                    <NInputNumber v-model:value="cur.concurrency" size="small" :min="1" :max="64" />
                  </label>
                  <label>
                    <span>QPS</span>
                    <NInputNumber v-model:value="cur.qps" size="small" :min="0" :max="100" :step="0.5" />
                  </label>
                  <label>
                    <span>{{ t("ai.timeout") }}</span>
                    <NInputNumber v-model:value="cur.timeout" size="small" :min="5" :max="900">
                      <template #suffix>s</template>
                    </NInputNumber>
                  </label>
                </div>
              </div>
            </NCollapseItem>
          </NCollapse>
        </div>

        <div v-if="!selected" class="detail empty-detail">{{ t("ai.empty") }}</div>
      </div>
    </div>

    <NModal v-model:show="adding" preset="card" :title="t('ai.add')" style="width: 680px; max-width: 92vw">
      <div v-for="g in groups" :key="g" class="preset-group">
        <h4>{{ t(`ai.group.${g}`) }}</h4>
        <div class="preset-grid">
          <button v-for="p in presets.filter((x) => x.group === g)" :key="p.id" class="preset" @click="add(p)">
            <span class="avatar">{{ p.name.slice(0, 1) }}</span>
            <span class="meta">
              <span class="name">{{ p.name }}</span>
              <small>{{ p.baseUrl.replace(/^https?:\/\//, "") || t("ai.customUrl") }}</small>
            </span>
          </button>
        </div>
      </div>
    </NModal>
  </section>
</template>

<style scoped>
.scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
  display: flex;
  flex-direction: column;
  gap: 18px;
  padding-bottom: 8px;
}
.section {
  margin: 4px 0 -10px 4px;
  font-size: 11.5px;
  font-weight: 600;
  letter-spacing: 0.03em;
  color: var(--c-text-2);
}
.providers {
  display: flex;
  min-height: 460px;
  overflow: hidden;
}
.list {
  width: 220px;
  flex-shrink: 0;
  border-right: 1px solid var(--c-border);
  padding: 8px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.item,
.preset {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  border: 0;
  border-radius: 9px;
  background: transparent;
  color: inherit;
  font: inherit;
  text-align: left;
  cursor: pointer;
}
.item:hover,
.preset:hover {
  background: color-mix(in srgb, var(--c-text) 5%, transparent);
}
.item.active {
  background: var(--c-primary-soft);
}
.item.off {
  opacity: 0.55;
}
.avatar {
  width: 28px;
  height: 28px;
  flex-shrink: 0;
  display: grid;
  place-items: center;
  border-radius: 8px;
  font-weight: 600;
  font-size: 13px;
  color: var(--c-primary);
  background: color-mix(in srgb, var(--c-primary) 12%, transparent);
}
.meta {
  display: flex;
  flex-direction: column;
  min-width: 0;
  flex: 1;
}
.name {
  font-size: 13px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.meta small {
  font-size: 11px;
  color: var(--c-text-2);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: color-mix(in srgb, var(--c-text) 22%, transparent);
}
.dot.ok {
  background: var(--c-success);
}
.add {
  margin-top: 6px;
}
.detail {
  flex: 1;
  min-width: 0;
  padding: 14px 18px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.empty-detail {
  align-items: center;
  justify-content: center;
  color: var(--c-text-2);
  font-size: 13px;
}
.detail-head,
.inline,
.models-head {
  display: flex;
  align-items: center;
  gap: 8px;
}
.title-input {
  max-width: 260px;
  font-weight: 600;
}
.grow {
  flex: 1;
}
.note {
  margin: -4px 0 0;
  font-size: 12px;
  color: var(--c-text-2);
}
.fields {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.fields label {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.fields label > span {
  font-size: 12px;
  color: var(--c-text-2);
}
.fields small {
  font-size: 11px;
  color: var(--c-text-3);
}
.fields small.err {
  color: var(--c-danger);
}
.nums {
  display: flex;
  gap: 12px;
}
.nums label {
  flex: 1;
}
.models-head strong {
  font-size: 13px;
  flex: 1;
}
.search {
  max-width: 200px;
}
.models {
  border: 1px solid var(--c-border);
  border-radius: 10px;
  max-height: 300px;
  overflow: auto;
}
.model {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--c-border);
}
.model:last-child {
  border-bottom: 0;
}
.mname {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
.mid {
  font-size: 13px;
  font-family: var(--font-mono, monospace);
}
.model:not(.on) .mid {
  color: var(--c-text-2);
}
.mname small {
  font-size: 11px;
  color: var(--c-text-3);
}
.tag {
  font-size: 11px;
  padding: 1px 7px;
  border-radius: 999px;
  color: var(--c-text-2);
  background: color-mix(in srgb, var(--c-text) 6%, transparent);
  white-space: nowrap;
}
.tag.cap {
  color: var(--c-primary);
  background: color-mix(in srgb, var(--c-primary) 10%, transparent);
}
.tag.ok {
  color: var(--c-success);
  background: var(--c-success-soft);
}
.result {
  font-size: 11px;
  color: var(--c-danger);
  white-space: nowrap;
}
.result.ok {
  color: var(--c-success);
}
.empty {
  margin: 0;
  padding: 16px;
  text-align: center;
  font-size: 12px;
  color: var(--c-text-2);
}
.add-model {
  max-width: 420px;
}
.preset-group h4 {
  margin: 4px 0 8px;
  font-size: 12px;
  font-weight: 500;
  color: var(--c-text-2);
}
.preset-group + .preset-group {
  margin-top: 12px;
}
.preset-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 4px;
}
.preset {
  border: 1px solid var(--c-border);
}
</style>
