<script setup lang="ts">
// 图片识别：截图识别、批量图片、二维码合在一页，顶部切换模式；各模式的状态切换后保留。
//
// 标题与模式切换固定在外层（不随子页面重建），子页面标题行放一个等大的隐形占位；
// 这样切换时分段控件的滑块平滑移动，描述与内容一起淡入淡出。
import { computed } from "vue";
import { useRoute, useRouter } from "vue-router";
import { useI18n } from "vue-i18n";

import Segmented from "../components/ui/Segmented.vue";
import BatchOcr from "./BatchOcr.vue";
import QrCode from "./QrCode.vue";
import ScreenshotOcr from "./ScreenshotOcr.vue";

const { t } = useI18n();
const route = useRoute();
const router = useRouter();

const modes = ["screenshot", "batch", "qrcode"] as const;
type Mode = (typeof modes)[number];
const pages = { screenshot: ScreenshotOcr, batch: BatchOcr, qrcode: QrCode };
const descKey: Record<Mode, string> = {
  screenshot: "screenshot.desc",
  batch: "batchOcr.desc",
  qrcode: "qrcode.desc",
};

const mode = computed<Mode>({
  get: () => {
    const m = route.params.mode;
    return modes.includes(m as Mode) ? (m as Mode) : "screenshot";
  },
  set: (m) => router.replace(`/image/${m}`),
});
const options = computed(() => modes.map((m) => ({ label: t(`imageHub.modes.${m}`), value: m })));
</script>

<template>
  <div class="hub">
    <Transition name="mode" mode="out-in">
      <KeepAlive>
        <component :is="pages[mode]" :key="mode">
          <template #title>
            <!-- 占位：撑出与真实标题相同的高度，真实标题在外层 -->
            <div class="title placeholder" aria-hidden="true">
              <h1>{{ t("nav.image") }}</h1>
              <Segmented :model-value="mode" :options="options" />
            </div>
            <p>{{ t(descKey[mode]) }}</p>
          </template>
        </component>
      </KeepAlive>
    </Transition>

    <div class="hub-title page-head">
      <div class="title">
        <h1>{{ t("nav.image") }}</h1>
        <Segmented v-model="mode" :options="options" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.hub {
  position: relative;
  height: 100%;
}
/* 与 .page 的内边距对齐，盖在子页面标题占位上 */
.hub-title {
  position: absolute;
  top: 4px;
  left: 26px;
  z-index: 1;
}
.title {
  display: flex;
  align-items: center;
  gap: 16px;
}
.title h1 {
  margin: 0;
}
.placeholder {
  visibility: hidden;
}
.mode-enter-active,
.mode-leave-active {
  transition: opacity 0.12s ease;
}
.mode-enter-from,
.mode-leave-to {
  opacity: 0;
}
</style>
