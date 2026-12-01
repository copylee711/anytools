<script setup lang="ts">
// 设置页：OCR 并行复核选项。所用模型在“AI 服务”页选择。
import { computed } from "vue";
import { useRouter } from "vue-router";
import { NButton, NInputNumber, NSwitch } from "naive-ui";
import { useI18n } from "vue-i18n";

import { useSettings } from "../stores/settings";
import AppIcon from "./AppIcon.vue";
import Group from "./ui/Group.vue";
import Row from "./ui/Row.vue";

const { t } = useI18n();
const router = useRouter();
const settings = useSettings();
const v = computed(() => settings.s.vlm);
const model = computed(() => settings.s.llm.assign.review?.model ?? "");
const ready = computed(() => !!model.value);
</script>

<template>
  <Group :title="t('vlm.review')" :footer="t('vlm.reviewHint')">
    <Row :label="t('ai.feature.review')" :hint="t('ai.featureHint.review')">
      <span class="model">{{ model || t("ai.pickModel") }}</span>
      <NButton size="small" quaternary @click="router.push('/ai')">
        {{ t("vlm.change") }}
        <template #icon><AppIcon name="chevron" :size="14" /></template>
      </NButton>
    </Row>
    <Row :label="t('vlm.reviewDocs')" :hint="t('vlm.reviewDocsHint')">
      <NSwitch v-model:value="v.review.enabled" :disabled="!ready && !v.review.enabled" />
    </Row>
    <Row :label="t('vlm.reviewShot')" :hint="t('vlm.reviewShotHint')">
      <NSwitch v-model:value="v.review.screenshot" :disabled="!ready && !v.review.screenshot" />
    </Row>
    <Row :label="t('vlm.grace')" :hint="t('vlm.graceHint')">
      <NInputNumber v-model:value="v.review.grace" size="small" :min="0" :max="600" style="width: 110px">
        <template #suffix>s</template>
      </NInputNumber>
    </Row>
    <Row :label="t('vlm.concurrency')">
      <NInputNumber v-model:value="v.review.concurrency" size="small" :min="1" :max="16" style="width: 110px" />
    </Row>
    <Row :label="t('vlm.lowConf')" :hint="t('vlm.lowConfHint')">
      <NInputNumber v-model:value="v.review.lowConf" size="small" :min="0" :max="1" :step="0.05" style="width: 110px" />
    </Row>
  </Group>
</template>

<style scoped>
.model {
  font-size: 13px;
  color: var(--c-text-2);
  font-family: var(--font-mono, monospace);
}
</style>
