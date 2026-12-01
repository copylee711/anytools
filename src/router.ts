import { createRouter, createWebHashHistory, type RouteRecordRaw } from "vue-router";

export interface NavItem {
  path: string;
  /** i18n key */
  label: string;
  icon: string;
}

/** 左侧导航。截图、批量图片、二维码合并在“图片识别”里切换。 */
export const navItems: NavItem[] = [
  { path: "/image", label: "nav.image", icon: "scan" },
  { path: "/batch-doc", label: "nav.batchDoc", icon: "document" },
  { path: "/translate", label: "nav.translate", icon: "translate" },
];

export const bottomNavItems: NavItem[] = [
  { path: "/ai", label: "nav.ai", icon: "sparkle" },
  { path: "/settings", label: "nav.settings", icon: "settings" },
  { path: "/about", label: "nav.about", icon: "info" },
];

const routes: RouteRecordRaw[] = [
  { path: "/", redirect: "/image/screenshot" },
  { path: "/image/:mode?", component: () => import("./pages/ImageHub.vue") },
  // 旧路径（快捷键截图后跳转等）
  { path: "/screenshot", redirect: "/image/screenshot" },
  { path: "/batch-ocr", redirect: "/image/batch" },
  { path: "/qrcode", redirect: "/image/qrcode" },
  { path: "/batch-doc", component: () => import("./pages/BatchDoc.vue") },
  { path: "/translate", component: () => import("./pages/PdfTranslate.vue") },
  { path: "/ai", component: () => import("./pages/AiServices.vue") },
  { path: "/settings", component: () => import("./pages/Settings.vue") },
  { path: "/about", component: () => import("./pages/About.vue") },
  { path: "/overlay", component: () => import("./pages/Overlay.vue") },
];

export const router = createRouter({ history: createWebHashHistory(), routes });
