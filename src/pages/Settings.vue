<script setup lang="ts">
// 设置：识别引擎、在线引擎链与密钥、快捷键、外观、存储。
import { computed, onMounted, ref } from "vue";
import { isTauri } from "@tauri-apps/api/core";
import { openPath } from "@tauri-apps/plugin-opener";
import { NButton, NSelect, NSwitch } from "naive-ui";
import { useI18n } from "vue-i18n";
import { useRouter } from "vue-router";

import { appInfo, type AppInfo } from "../api/app";
import AppIcon from "../components/AppIcon.vue";
import Group from "../components/ui/Group.vue";
import Row from "../components/ui/Row.vue";

/** 公式识别模型（与 anytools_engines::formula::MODELS 对应；llm 为“AI 服务”里的视觉大模型） */
const formulaModels = ["pp-formulanet_plus-m", "pp-formulanet_plus-s", "pp-formulanet_plus-l", "llm"] as const;
import HotkeyInput from "../components/ui/HotkeyInput.vue";
import OnlineEngines from "../components/OnlineEngines.vue";
import VlmSettings from "../components/VlmSettings.vue";
import Segmented from "../components/ui/Segmented.vue";
import { useSettings } from "../stores/settings";
import { useUpdater } from "../stores/updater";

const { t } = useI18n();
const settings = useSettings();
const info = ref<AppInfo | null>(null);
const updater = useUpdater();

const updateStatus = computed(() => {
  switch (updater.status) {
    case "checking":
      return t("update.checking");
    case "latest":
      return t("update.latest");
    case "available":
      return t("update.available", { v: updater.update?.version ?? "" });
    case "error":
      return t("update.failed", { e: updater.error ?? "" });
    default:
      return undefined;
  }
});

/** 手动检查：有新版本时弹窗（即使之前忽略过）。 */
async function manualCheck() {
  const found = await updater.checkNow(false);
  if (found) updater.dialog = true;
}

onMounted(async () => {
  if (isTauri()) info.value = await appInfo();
});

const router = useRouter();

/** 设置分组（左侧列表），记住上次打开的分组。 */
const sections = [
  { key: "general", icon: "settings" },
  { key: "engine", icon: "chip" },
  { key: "online", icon: "cloud" },
  { key: "review", icon: "sparkle" },
  { key: "capture", icon: "scan" },
] as const;
type SectionKey = (typeof sections)[number]["key"];
const readSection = (): SectionKey => {
  try {
    const v = localStorage.getItem("settings.section");
    if (sections.some((s) => s.key === v)) return v as SectionKey;
  } catch {
    /* 存储不可用时用默认分组 */
  }
  return "general";
};
const active = ref<SectionKey>(readSection());
function select(k: SectionKey) {
  active.value = k;
  try {
    localStorage.setItem("settings.section", k);
  } catch {
    /* 忽略 */
  }
}

const models = ["pp-ocrv6-tiny", "pp-ocrv6-small", "pp-ocrv6-medium", "pp-ocrv5-mobile", "pp-ocrv5-server"];
</script>

<template>
  <section class="page">
    <header class="page-head">
      <h1>{{ t("settings.title") }}</h1>
      <p>{{ t("settings.desc") }}</p>
    </header>

    <div class="layout">
      <nav class="sections">
        <button
          v-for="sec in sections"
          :key="sec.key"
          class="sec"
          :class="{ active: active === sec.key }"
          @click="select(sec.key)"
        >
          <AppIcon :name="sec.icon" :size="17" />
          <span>{{ t(`settings.sections.${sec.key}`) }}</span>
        </button>
        <button class="sec link" @click="router.push('/ai')">
          <AppIcon name="sparkle" :size="17" />
          <span>{{ t("nav.ai") }}</span>
          <AppIcon name="chevron" :size="14" class="chev" />
        </button>
      </nav>

      <div class="groups">
        <template v-if="active === 'general'">
          <Group :title="t('settings.appearance')">
            <Row :label="t('settings.theme')">
              <Segmented
                v-model="settings.s.ui.theme"
                :options="[
                  { label: t('settings.themes.system'), value: 'system' },
                  { label: t('settings.themes.light'), value: 'light' },
                  { label: t('settings.themes.dark'), value: 'dark' },
                ]"
              />
            </Row>
            <Row :label="t('settings.language')">
              <Segmented
                v-model="settings.s.ui.language"
                :options="[
                  { label: t('settings.themes.system'), value: 'auto' },
                  { label: '简体中文', value: 'zh-CN' },
                  { label: 'English', value: 'en' },
                ]"
              />
            </Row>
          </Group>
          <Group :title="t('update.group')" :footer="t('update.hint')">
            <Row :label="t('settings.version')" :hint="updateStatus">
              <span class="muted">{{ info?.version ?? "—" }}</span>
              <NButton
                size="small"
                :loading="updater.status === 'checking'"
                :disabled="updater.status === 'downloading'"
                @click="manualCheck"
              >
                {{ t("update.check") }}
              </NButton>
            </Row>
            <Row :label="t('update.auto')">
              <NSwitch v-model:value="settings.s.update.autoCheck" />
            </Row>
            <Row
              v-if="settings.s.update.ignoredVersion"
              :label="t('update.ignored', { v: settings.s.update.ignoredVersion })"
            >
              <NButton size="small" quaternary @click="settings.s.update.ignoredVersion = ''">{{
                t("update.unignore")
              }}</NButton>
            </Row>
          </Group>
          <Group :title="t('settings.storage')" :footer="t('settings.storageHint')">
            <Row :label="t('settings.modelsDir')" :hint="info?.modelsDir">
              <NButton size="small" :disabled="!info" @click="info && openPath(info.modelsDir)">
                {{ t("task.reveal") }}
              </NButton>
            </Row>
          </Group>
        </template>

        <template v-else-if="active === 'engine'">
          <Group :title="t('settings.engine')" :footer="t('settings.engineHint')">
            <Row :label="t('settings.model')">
              <NSelect
                v-model:value="settings.s.engine.model"
                size="small"
                style="width: 220px"
                :options="models.map((m) => ({ label: t(`model.${m}`), value: m }))"
              />
            </Row>
            <Row :label="t('settings.device')" :hint="t('settings.deviceHint')">
              <Segmented
                v-model="settings.s.engine.device"
                :options="[
                  { label: t('settings.devices.auto'), value: 'auto' },
                  { label: 'CPU', value: 'cpu' },
                  { label: 'DirectML', value: 'directml' },
                  { label: 'CUDA', value: 'cuda' },
                ]"
              />
            </Row>
            <Row :label="t('settings.workers')" :hint="t('settings.workersHint')">
              <NSelect
                v-model:value="settings.s.engine.workers"
                size="small"
                style="width: 120px"
                :options="
                  [0, 1, 2, 3, 4].map((n) => ({ label: n === 0 ? t('settings.devices.auto') : String(n), value: n }))
                "
              />
            </Row>
            <Row :label="t('settings.textline')" :hint="t('settings.textlineHint')">
              <NSwitch v-model:value="settings.s.engine.textlineOrientation" />
            </Row>
          </Group>
          <Group :title="t('settings.formula')" :footer="t('settings.formulaHint')">
            <Row :label="t('settings.formulaEnable')" :hint="t('settings.formulaEnableHint')">
              <NSwitch v-model:value="settings.s.engine.formula" />
            </Row>
            <Row :label="t('settings.formulaModel')">
              <NSelect
                v-model:value="settings.s.engine.formulaModel"
                size="small"
                style="width: 220px"
                :options="formulaModels.map((m) => ({ label: t(`settings.formulaModels.${m}`), value: m }))"
              />
            </Row>
          </Group>
        </template>

        <template v-else-if="active === 'online'">
          <OnlineEngines />
        </template>

        <template v-else-if="active === 'review'">
          <VlmSettings />
        </template>

        <template v-else-if="active === 'capture'">
          <Group :title="t('settings.hotkeys')" :footer="t('settings.hotkeysHint')">
            <Row
              v-for="k in ['screenshot', 'paste', 'reScreenshot', 'qrScreenshot'] as const"
              :key="k"
              :label="t(`hotkey.names.${k}`)"
            >
              <HotkeyInput v-model="settings.s.hotkeys[k]" />
            </Row>
          </Group>
          <Group :title="t('settings.screenshot')">
            <Row :label="t('settings.copyResult')">
              <NSwitch v-model:value="settings.s.screenshot.copy" />
            </Row>
            <Row :label="t('settings.popMain')">
              <NSwitch v-model:value="settings.s.screenshot.popMainWindow" />
            </Row>
            <Row :label="t('settings.hideWindow')" :hint="t('settings.hideWindowHint')">
              <NSwitch v-model:value="settings.s.screenshot.hideWindow" />
            </Row>
          </Group>
        </template>
      </div>
    </div>
  </section>
</template>

<style scoped>
.layout {
  flex: 1;
  min-height: 0;
  display: grid;
  grid-template-columns: 190px minmax(0, 1fr);
  gap: 20px;
}
.sections {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.sec {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 12px;
  border: 1px solid transparent;
  border-radius: 9px;
  background: transparent;
  color: var(--c-text-2);
  font: inherit;
  font-size: 13.5px;
  font-weight: 500;
  text-align: left;
  cursor: pointer;
  transition:
    background 0.14s ease,
    color 0.14s ease,
    border-color 0.14s ease,
    box-shadow 0.14s ease;
}
.sec svg {
  color: var(--c-text-3);
}
.sec:hover {
  background: color-mix(in srgb, var(--c-text) 5%, transparent);
  color: var(--c-text);
}
.sec.active {
  background: var(--c-surface);
  color: var(--c-text);
  border-color: var(--c-border);
  box-shadow: var(--shadow-sm);
  font-weight: 600;
}
.sec.active svg {
  color: var(--c-primary);
}
.sec.link {
  margin-top: 10px;
}
.chev {
  margin-left: auto;
}
.groups {
  display: flex;
  flex-direction: column;
  gap: 22px;
  max-width: 720px;
  min-height: 0;
  overflow: auto;
  padding-bottom: 12px;
}
.muted {
  color: var(--c-text-2);
  font-size: 13px;
}
</style>
