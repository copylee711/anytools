<script setup lang="ts">
// 图片识别：截图识别、批量图片、二维码合在一页，顶部固定标题与模式切换，子视图状态切换后保留。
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
  <section class="hub">
    <header class="hub-head page-head">
      <div class="hub-title">
        <h1>{{ t("nav.image") }}</h1>
        <Segmented v-model="mode" :options="options" />
      </div>
      <p class="hub-desc">{{ t(descKey[mode]) }}</p>
    </header>

    <div class="hub-body">
      <Transition name="mode" mode="out-in">
        <KeepAlive>
          <component :is="pages[mode]" :key="mode" embedded />
        </KeepAlive>
      </Transition>
    </div>
  </section>
</template>

<style scoped>
.hub {
  height: 100%;
  display: flex;
  flex-direction: column;
  padding: 2px 24px 20px;
  gap: 12px;
  overflow: hidden;
}
.hub-head {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.hub-title {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 14px;
}
.hub-desc {
  margin: 0;
}
.hub-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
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
