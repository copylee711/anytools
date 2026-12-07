<script setup lang="ts">
// PDF 翻译：保留版面与公式，输出单语与双语对照 PDF。模型在“AI 服务”页选择。
import { computed, onMounted } from "vue";
import { useRouter } from "vue-router";
import { open } from "@tauri-apps/plugin-dialog";
import { openPath, revealItemInDir } from "@tauri-apps/plugin-opener";
import {
  NButton,
  NCollapse,
  NCollapseItem,
  NInput,
  NInputNumber,
  NProgress,
  NSelect,
  NSwitch,
  useMessage,
} from "naive-ui";
import { useI18n } from "vue-i18n";

import { scanFiles } from "../api/app";
import { LANGS, translateCancel, translateStart } from "../api/translate";
import AppIcon from "../components/AppIcon.vue";
import Group from "../components/ui/Group.vue";
import Row from "../components/ui/Row.vue";
import Segmented from "../components/ui/Segmented.vue";
import { useDropFiles } from "../composables/useDropFiles";
import { useSettings } from "../stores/settings";
import { type TranslateFile, useTranslateTask } from "../stores/translate";

const { t } = useI18n();
const message = useMessage();
const router = useRouter();
const settings = useSettings();
const task = useTranslateTask();
const o = computed(() => settings.s.translate);

onMounted(() => task.ensureListening());

/** 翻译使用的模型（AI 服务中的分配）。 */
const model = computed(() => {
  const r = settings.s.llm.assign.translate;
  if (!r?.provider) return null;
  const p = settings.s.llm.providers.find((x) => x.id === r.provider);
  return p ? `${r.model} · ${p.name || p.preset}` : null;
});

async function add(paths: string[]) {
  const files = await scanFiles(paths, true, "doc");
  if (!files.length) message.warning(t("task.noDocs"));
  task.add(files);
}

const { hovering } = useDropFiles((paths) => !task.running && add(paths));

async function pick() {
  const sel = await open({ multiple: true, filters: [{ name: "PDF", extensions: ["pdf"] }] });
  if (Array.isArray(sel)) await add(sel);
  else if (typeof sel === "string") await add([sel]);
}

async function pickGlossary() {
  const sel = await open({ multiple: false, filters: [{ name: "CSV", extensions: ["csv"] }] });
  if (typeof sel === "string") o.value.glossary = sel;
}

async function pickDir() {
  const dir = await open({ directory: true, multiple: false });
  if (typeof dir === "string") o.value.outputDir = dir;
}

async function pickFont() {
  const sel = await open({ multiple: false, filters: [{ name: "Font", extensions: ["ttf", "otf", "ttc"] }] });
  if (typeof sel === "string") o.value.font = sel;
}

const canStart = computed(
  () => task.files.length > 0 && !task.running && !!model.value && (o.value.mono || o.value.dual),
);

async function start() {
  const list = task.files.filter((f) => f.stage !== "done");
  const targets = list.length ? list : task.files;
  try {
    const id = await translateStart(
      targets.map((f) => f.path),
      JSON.parse(JSON.stringify(o.value)),
    );
    task.begin(id, targets);
  } catch (e) {
    message.error(String(e));
  }
}

async function stop() {
  if (task.jobId !== null) await translateCancel(task.jobId);
}

function clear() {
  task.files.splice(0, task.files.length);
}

const langOptions = computed(() => LANGS.map((l) => ({ label: t(`translate.lang.${l.replace("-", "_")}`), value: l })));
const targetOptions = computed(() => langOptions.value.filter((x) => x.value !== "auto"));

const fontOptions = computed(() => [
  { label: t("translate.fonts.auto"), value: "auto" },
  { label: t("translate.fonts.sans"), value: "sans" },
  ...(["auto", "serif", "sans"].includes(o.value.font) ? [] : [{ label: o.value.font, value: o.value.font }]),
]);

function percent(f: TranslateFile) {
  const weights: Record<string, [number, number]> = {
    prepare: [0, 3],
    layout: [3, 20],
    terms: [20, 25],
    translate: [25, 92],
    render: [92, 100],
  };
  if (f.stage === "done") return 100;
  const w = weights[f.stage];
  if (!w) return 0;
  const frac = f.total ? f.done / f.total : 0;
  return Math.round(w[0] + (w[1] - w[0]) * frac);
}

function stageText(f: TranslateFile) {
  if (f.stage === "failed") return f.message ?? t("translate.stage.failed");
  if (f.stage === "prepare" && f.message) return f.message;
  if (f.stage === "done" && f.stats) {
    const s = f.stats;
    return t("translate.summary", {
      pages: s.pages,
      paras: s.paragraphs,
      s: (s.elapsedMs / 1000).toFixed(1),
      tokens: Math.round((s.promptTokens + s.completionTokens) / 100) / 10,
    });
  }
  const base = t(`translate.stage.${f.stage}`);
  return f.total && ["layout", "translate"].includes(f.stage) ? `${base} ${f.done}/${f.total}` : base;
}

const outputName = (p: string) => (p.endsWith(".dual.pdf") ? t("translate.openDual") : t("translate.openMono"));
</script>

<template>
  <section class="page">
    <header class="page-head row">
      <div class="head-text">
        <h1>{{ t("translate.title") }}</h1>
        <p>{{ t("translate.desc") }}</p>
      </div>
      <div class="actions">
        <NButton v-if="task.files.length && !task.running" quaternary @click="clear">{{ t("task.clear") }}</NButton>
        <NButton :disabled="task.running" @click="pick">
          <template #icon><AppIcon name="open" :size="16" /></template>
          {{ t("task.addFiles") }}
        </NButton>
        <NButton v-if="task.running" type="error" @click="stop">
          <template #icon><AppIcon name="stop" :size="14" /></template>
          {{ t("task.stop") }}
        </NButton>
        <NButton v-else type="primary" :disabled="!canStart" @click="start">
          <template #icon><AppIcon name="translate" :size="16" /></template>
          {{ t("translate.start") }}
        </NButton>
      </div>
    </header>

    <div class="workspace">
      <div class="card files" :class="{ hovering }">
        <button v-if="!task.files.length" class="empty" @click="pick">
          <div class="empty-icon">
            <AppIcon name="translate" :size="28" />
          </div>
          <strong>{{ t("translate.empty") }}</strong>
          <small>{{ t("translate.emptyHint") }}</small>
        </button>
        <div
          v-for="(f, i) in task.files"
          v-else
          :key="f.path"
          class="file"
          :class="{ active: !['waiting', 'done', 'failed'].includes(f.stage) }"
        >
          <div class="file-head">
            <span class="file-icon" :class="f.stage">
              <AppIcon name="document" :size="16" />
            </span>
            <span class="name" :title="f.path">{{ f.name }}</span>
            <span class="grow" />
            <span v-if="!['waiting', 'done', 'failed'].includes(f.stage)" class="pct">{{ percent(f) }}%</span>
            <NButton
              v-if="!task.running"
              size="tiny"
              quaternary
              :aria-label="t('task.remove')"
              @click="task.files.splice(i, 1)"
            >
              <template #icon><AppIcon name="close" :size="14" /></template>
            </NButton>
          </div>
          <NProgress
            v-if="f.stage !== 'waiting'"
            type="line"
            :percentage="percent(f)"
            :status="f.stage === 'failed' ? 'error' : f.stage === 'done' ? 'success' : 'default'"
            :show-indicator="false"
            :height="5"
            :border-radius="4"
          />
          <div class="file-foot">
            <small class="stage" :class="f.stage">{{
              f.stage === "waiting" ? t("translate.stage.waiting") : stageText(f)
            }}</small>
            <span class="grow" />
            <template v-if="f.stage === 'done'">
              <NButton v-for="p in f.outputs" :key="p" size="tiny" secondary type="primary" @click="openPath(p)">
                {{ outputName(p) }}
              </NButton>
              <NButton size="tiny" quaternary @click="revealItemInDir(f.outputs[0] ?? f.path)">
                {{ t("translate.reveal") }}
              </NButton>
            </template>
          </div>
        </div>
      </div>

      <aside class="options">
        <Group>
          <Row :label="t('translate.model')">
            <button type="button" class="model-chip" :class="{ missing: !model }" @click="router.push('/ai')">
              <AppIcon name="sparkle" :size="13" />
              <span>{{ model ?? t("translate.noModel") }}</span>
            </button>
          </Row>
          <Row :label="t('translate.from')">
            <NSelect v-model:value="o.sourceLang" :options="langOptions" size="small" style="width: 150px" />
          </Row>
          <Row :label="t('translate.to')">
            <NSelect v-model:value="o.targetLang" :options="targetOptions" size="small" style="width: 150px" />
          </Row>
        </Group>

        <Group :title="t('translate.output')">
          <Row :label="t('translate.mono')" :hint="t('translate.monoHint')">
            <NSwitch v-model:value="o.mono" />
          </Row>
          <Row :label="t('translate.dual')" :hint="t('translate.dualHint')">
            <NSwitch v-model:value="o.dual" />
          </Row>
          <Row v-if="o.dual" :label="t('translate.dualMode')" stacked>
            <Segmented
              v-model="o.dualMode"
              :options="[
                { label: t('translate.dualModes.side'), value: 'side' },
                { label: t('translate.dualModes.alternate'), value: 'alternate' },
              ]"
            />
          </Row>
          <Row v-if="o.dual" :label="t('translate.translationFirst')">
            <NSwitch v-model:value="o.translationFirst" />
          </Row>
        </Group>

        <Group :title="t('translate.scope')">
          <Row :label="t('translate.pages')">
            <NInput v-model:value="o.pages" size="small" :placeholder="t('translate.allPages')" style="width: 130px" />
          </Row>
          <Row :label="t('translate.skipLast')" :hint="t('translate.skipLastHint')">
            <NInputNumber v-model:value="o.skipLastPages" size="small" :min="0" :max="999" style="width: 100px" />
          </Row>
          <Row :label="t('translate.skipReferences')">
            <NSwitch v-model:value="o.skipReferences" />
          </Row>
          <Row :label="t('translate.translateTables')" :hint="t('translate.translateTablesHint')">
            <NSwitch v-model:value="o.translateTables" />
          </Row>
          <Row :label="t('translate.onlyTranslated')">
            <NSwitch v-model:value="o.onlyTranslatedPages" />
          </Row>
          <Row :label="t('translate.ocrScanned')" :hint="t('translate.ocrScannedHint')">
            <NSwitch v-model:value="o.ocrScanned" />
          </Row>
        </Group>

        <Group :title="t('translate.terms')" :footer="t('translate.termsHint')">
          <Row :label="t('translate.autoTerms')" :hint="t('translate.autoTermsHint')">
            <NSwitch v-model:value="o.autoTerms" />
          </Row>
          <Row :label="t('translate.glossary')" stacked>
            <div class="inline">
              <NInput v-model:value="o.glossary" size="small" clearable :placeholder="t('translate.glossaryPh')" />
              <NButton size="small" @click="pickGlossary">{{ t("translate.choose") }}</NButton>
            </div>
          </Row>
          <Row :label="t('translate.saveGlossary')">
            <NSwitch v-model:value="o.saveGlossary" />
          </Row>
        </Group>

        <NCollapse>
          <NCollapseItem :title="t('translate.advanced')" name="adv">
            <Group>
              <Row :label="t('translate.prompt')" stacked>
                <NInput
                  v-model:value="o.prompt"
                  type="textarea"
                  size="small"
                  :autosize="{ minRows: 2, maxRows: 6 }"
                  :placeholder="t('translate.promptPh')"
                />
              </Row>
              <Row :label="t('translate.font')" stacked>
                <div class="inline">
                  <NSelect v-model:value="o.font" :options="fontOptions" size="small" />
                  <NButton size="small" @click="pickFont">{{ t("translate.choose") }}</NButton>
                </div>
              </Row>
              <Row :label="t('translate.layoutModel')" :hint="t('translate.layoutModelHint')" stacked>
                <NSelect
                  v-model:value="o.layoutModel"
                  size="small"
                  :options="[
                    { label: 'PP-DocLayoutV3（推荐，130 MB）', value: 'pp-doclayoutv3' },
                    { label: 'PP-DocLayout-M（23 MB）', value: 'pp-doclayout-m' },
                    { label: 'PP-DocLayout-S（5 MB）', value: 'pp-doclayout-s' },
                  ]"
                />
              </Row>
              <Row :label="t('translate.outputDir')" stacked>
                <div class="inline">
                  <NInput v-model:value="o.outputDir" size="small" clearable :placeholder="t('translate.sameDir')" />
                  <NButton size="small" @click="pickDir">{{ t("translate.choose") }}</NButton>
                </div>
              </Row>
              <Row :label="t('translate.ignoreCache')" :hint="t('translate.ignoreCacheHint')">
                <NSwitch v-model:value="o.ignoreCache" />
              </Row>
            </Group>
          </NCollapseItem>
        </NCollapse>
      </aside>
    </div>
  </section>
</template>

<style scoped>
.row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 10px 16px;
}
.head-text {
  min-width: 0;
}
.actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  margin-left: auto;
}
.workspace {
  flex: 1;
  min-height: 0;
  display: grid;
  grid-template-columns: minmax(0, 1fr) 336px;
  gap: 14px;
}
.files {
  overflow: auto;
  padding: 10px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  transition: border-color 0.15s ease;
}
.files.hovering {
  border-color: var(--c-primary);
  border-style: dashed;
}
.empty {
  flex: 1;
  margin: 2px;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  border: 1.5px dashed var(--c-border-strong);
  border-radius: var(--radius-sm);
  background: var(--c-surface-2);
  color: var(--c-text-2);
  font: inherit;
  cursor: pointer;
  transition:
    border-color 0.15s ease,
    background 0.15s ease;
}
.empty:hover {
  border-color: var(--c-primary);
  background: color-mix(in srgb, var(--c-primary) 4%, var(--c-surface-2));
}
.empty-icon {
  width: 52px;
  height: 52px;
  border-radius: 14px;
  display: grid;
  place-items: center;
  background: var(--c-primary-soft);
  color: var(--c-primary);
}
.empty strong {
  color: var(--c-text);
  font-size: 14.5px;
  font-weight: 600;
}
.empty small {
  font-size: 12.5px;
}
.file {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px 14px;
  border-radius: 11px;
  background: var(--c-surface-2);
  border: 1px solid var(--c-border);
  transition:
    border-color 0.15s ease,
    background 0.15s ease;
}
.file.active {
  border-color: color-mix(in srgb, var(--c-primary) 32%, var(--c-border));
  background: color-mix(in srgb, var(--c-primary) 3%, var(--c-surface));
}
.file-head {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
}
.file-icon {
  width: 28px;
  height: 28px;
  flex: none;
  border-radius: 8px;
  display: grid;
  place-items: center;
  background: color-mix(in srgb, var(--c-text) 6%, transparent);
  color: var(--c-text-2);
}
.file-icon.done {
  background: var(--c-success-soft);
  color: var(--c-success);
}
.file-icon.failed {
  background: var(--c-danger-soft);
  color: var(--c-danger);
}
.file.active .file-icon {
  background: var(--c-primary-soft);
  color: var(--c-primary);
}
.name {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--c-text);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.pct {
  flex: none;
  font-size: 12px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  color: var(--c-primary);
}
.grow {
  flex: 1;
}
.file-foot {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  min-height: 22px;
}
.stage {
  font-size: 12px;
  color: var(--c-text-2);
}
.stage.failed {
  color: var(--c-danger);
}
.stage.done {
  color: var(--c-success);
}
.options {
  display: flex;
  flex-direction: column;
  gap: 14px;
  overflow: auto;
  padding: 0 2px 4px 0;
}
.inline {
  display: flex;
  gap: 6px;
  width: 100%;
}
.model-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 210px;
  padding: 4px 10px;
  border-radius: 8px;
  border: 1px solid var(--c-border);
  background: var(--c-surface-2);
  color: var(--c-text);
  font: 500 12.5px/1.3 var(--font-ui);
  cursor: pointer;
  transition:
    border-color 0.15s ease,
    background 0.15s ease,
    color 0.15s ease;
}
.model-chip svg {
  flex: none;
  color: var(--c-primary);
}
.model-chip span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.model-chip:hover {
  border-color: var(--c-primary);
  background: var(--c-primary-soft);
}
.model-chip.missing {
  border-color: color-mix(in srgb, var(--c-danger) 35%, transparent);
  background: var(--c-danger-soft);
  color: var(--c-danger);
}
.model-chip.missing svg {
  color: var(--c-danger);
}
</style>
