<script setup lang="ts">
import { computed, watchEffect } from "vue";
import { darkTheme, NConfigProvider, NMessageProvider, useOsTheme } from "naive-ui";
import { useI18n } from "vue-i18n";

import AppIcon from "./components/AppIcon.vue";
import ContextMenu from "./components/ContextMenu.vue";
import GlobalListeners from "./components/GlobalListeners.vue";
import TitleBar from "./components/TitleBar.vue";
import UpdateDialog from "./components/UpdateDialog.vue";
import { bottomNavItems, navItems } from "./router";
import { useSettings } from "./stores/settings";
import { darkOverrides, lightOverrides } from "./theme";

const { t, locale } = useI18n();
const osTheme = useOsTheme();
const settings = useSettings();
// 截图遮罩窗口只渲染遮罩页，不加载主界面
const isOverlay = window.location.hash.startsWith("#/overlay");

const isDark = computed(() => {
  const pref = settings.s.ui.theme;
  return pref === "dark" || (pref === "system" && osTheme.value === "dark");
});

// 主题与语言跟随设置
watchEffect(() => {
  document.documentElement.dataset.theme = isDark.value ? "dark" : "light";
  const lang = settings.s.ui.language;
  locale.value = lang === "auto" ? (navigator.language.startsWith("zh") ? "zh-CN" : "en") : lang;
});
</script>

<template>
  <RouterView v-if="isOverlay" />
  <NConfigProvider
    v-else
    style="height: 100%"
    :theme="isDark ? darkTheme : null"
    :theme-overrides="isDark ? darkOverrides : lightOverrides"
  >
    <NMessageProvider>
      <GlobalListeners />
      <UpdateDialog />
      <div class="shell">
        <!-- iPadOS 风格侧栏：毛玻璃材质、图标+文字、胶囊形选中态 -->
        <aside class="sidebar" data-tauri-drag-region>
          <div class="brand" data-tauri-drag-region>
            <img src="/logo.svg" alt="" class="logo" />
            <div class="brand-text">
              <strong>{{ t("app.name") }}</strong>
              <small>{{ t("app.tagline") }}</small>
            </div>
          </div>
          <nav class="nav">
            <RouterLink v-for="item in navItems" :key="item.path" :to="item.path" class="nav-item">
              <AppIcon :name="item.icon" :size="19" />
              <span>{{ t(item.label) }}</span>
            </RouterLink>
          </nav>
          <nav class="nav nav-bottom">
            <RouterLink v-for="item in bottomNavItems" :key="item.path" :to="item.path" class="nav-item">
              <AppIcon :name="item.icon" :size="19" />
              <span>{{ t(item.label) }}</span>
            </RouterLink>
          </nav>
        </aside>
        <main class="main">
          <TitleBar />
          <div class="content">
            <RouterView v-slot="{ Component }">
              <Transition name="fade" mode="out-in">
                <component :is="Component" />
              </Transition>
            </RouterView>
          </div>
        </main>
        <ContextMenu />
      </div>
    </NMessageProvider>
  </NConfigProvider>
</template>

<style scoped>
.shell {
  display: flex;
  height: 100%;
  background: var(--c-bg);
}

.sidebar {
  width: 212px;
  flex: none;
  display: flex;
  flex-direction: column;
  padding: 16px 10px 12px;
  gap: 14px;
  background: var(--c-sidebar);
  border-right: 1px solid var(--c-border);
}

.brand {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 4px 8px 10px;
}
.logo {
  width: 34px;
  height: 34px;
  border-radius: 9px;
  box-shadow: 0 4px 12px -4px rgba(15, 23, 42, 0.35);
}
.brand-text {
  display: flex;
  flex-direction: column;
  line-height: 1.25;
  min-width: 0;
}
.brand-text strong {
  font-size: 15px;
  font-weight: 700;
  letter-spacing: -0.02em;
  color: var(--c-text);
}
.brand-text small {
  font-size: 11px;
  color: var(--c-text-2);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.nav {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.nav-bottom {
  margin-top: auto;
  padding-top: 10px;
  border-top: 1px solid var(--c-border);
}

.nav-item {
  position: relative;
  display: flex;
  align-items: center;
  gap: 10px;
  height: 36px;
  padding: 0 11px;
  border-radius: 9px;
  font-size: 13.5px;
  font-weight: 500;
  color: var(--c-text-2);
  text-decoration: none;
  transition:
    background 0.15s ease,
    color 0.15s ease,
    box-shadow 0.15s ease;
}
.nav-item svg {
  flex: none;
  color: var(--c-text-3);
  transition: color 0.15s ease;
}
.nav-item:hover {
  background: color-mix(in srgb, var(--c-text) 5%, transparent);
  color: var(--c-text);
}
.nav-item:hover svg {
  color: var(--c-text-2);
}
.nav-item.router-link-active {
  background: var(--c-surface);
  color: var(--c-text);
  font-weight: 600;
  box-shadow:
    var(--shadow-sm),
    inset 0 0 0 1px var(--c-border);
}
.nav-item.router-link-active::before {
  content: "";
  position: absolute;
  left: 0;
  top: 8px;
  bottom: 8px;
  width: 3px;
  border-radius: 0 3px 3px 0;
  background: var(--c-primary);
}
.nav-item.router-link-active svg {
  color: var(--c-primary);
}

.main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.content {
  flex: 1;
  min-height: 0;
  /* 切换动画的位移不能撑出外层滚动条，滚动只发生在页面内部 */
  overflow: hidden;
  position: relative;
}

.fade-enter-active,
.fade-leave-active {
  transition:
    opacity 0.15s ease,
    transform 0.15s ease;
}
.fade-enter-from {
  opacity: 0;
  transform: translateY(3px);
}
.fade-leave-to {
  opacity: 0;
}
</style>
