import { defineStore } from "pinia";
import { isTauri } from "@tauri-apps/api/core";
import { ref, watch } from "vue";

import { defaultTranslateOptions } from "../api/translate";
import { getSettings, type LayerMode, type OutputArgs, saveSettings } from "../api/app";
import type { LlmSettings } from "../api/llm";
import type { ParserKey } from "../api/ocr";
import type { TranslateOptions } from "../api/translate";

export interface Settings {
  engine: {
    model: string;
    device: "auto" | "cpu" | "directml" | "cuda";
    workers: number;
    textlineOrientation: boolean;
    /** 识别数学公式并输出 LaTeX */
    formula: boolean;
    /** 公式模型：pp-formulanet_plus-m / -s / -l */
    formulaModel: string;
  };
  ui: { theme: "system" | "light" | "dark"; language: "auto" | "zh-CN" | "en" };
  screenshot: { parser: ParserKey; copy: boolean; popMainWindow: boolean; hideWindow: boolean };
  hotkeys: { screenshot: string; paste: string; reScreenshot: string; qrScreenshot: string };
  qrcode: {
    preprocess: { medianFilterSize: number; sharpnessFactor: number; contrastFactor: number; threshold: number };
    write: { format: string; width: number; height: number; quietZone: number; ecLevel: string };
  };
  doc: {
    /** pages：逐页识别并写文字层；mineru：转 Markdown（MinerU 优先，不可用时本地识别） */
    engineMode: "pages" | "mineru";
    mode: LayerMode;
    pages: string;
    dpi: number;
    parser: ParserKey;
    writePdf: boolean;
    pdfSuffix: string;
    output: OutputArgs;
  };
  batch: { parser: ParserKey; recurse: boolean; output: OutputArgs };
  online: {
    /** 引擎优先级链，`local` 为本地引擎 */
    chain: string[];
    /** 单页超时（秒） */
    timeout: number;
    /** 纯在线链的并行请求数 */
    concurrency: number;
    /** 各引擎的非密钥字段（模型、地域等） */
    engines: Record<string, Record<string, string>>;
  };
  update: {
    /** 启动时自动检查更新 */
    autoCheck: boolean;
    /** 用户选择忽略的版本，自动检查时不再为它弹窗 */
    ignoredVersion: string;
  };
  /** AI 服务：服务商列表与各功能使用的模型（首次启动时由后端从旧的 vlm 设置迁移生成） */
  llm: LlmSettings;
  translate: TranslateOptions;
  vlm: {
    provider: string;
    /** 为空用预设默认模型 */
    model: string;
    /** 为空用预设地址 */
    baseUrl: string;
    timeout: number;
    review: {
      /** 文档与批量图片任务并行复核 */
      enabled: boolean;
      /** 截图识别后复核 */
      screenshot: boolean;
      concurrency: number;
      /** OCR 完成后最多再等的秒数 */
      grace: number;
      /** 大于 0 时只复核含低于该置信度行的页 */
      lowConf: number;
    };
  };
}

const defaultOutput = (formats: OutputArgs["formats"]): OutputArgs => ({
  dirType: "source",
  dir: "",
  formats,
  fileNameTemplate: "[OCR]_%name_%date",
  datetimeFormat: "%Y-%m-%d_%H-%M",
  ignoreBlank: true,
});

export function defaultSettings(): Settings {
  return {
    engine: {
      model: "pp-ocrv6-small",
      device: "auto",
      workers: 0,
      textlineOrientation: false,
      formula: false,
      formulaModel: "pp-formulanet_plus-m",
    },
    ui: { theme: "system", language: "auto" },
    screenshot: { parser: "multi_para", copy: true, popMainWindow: true, hideWindow: true },
    hotkeys: { screenshot: "F4", paste: "", reScreenshot: "", qrScreenshot: "" },
    qrcode: {
      preprocess: { medianFilterSize: 0, sharpnessFactor: 1, contrastFactor: 1, threshold: 0 },
      write: { format: "QR_CODE", width: 256, height: 256, quietZone: 2, ecLevel: "M" },
    },
    doc: {
      engineMode: "pages",
      mode: "skip-text",
      pages: "",
      dpi: 200,
      parser: "multi_para",
      writePdf: true,
      pdfSuffix: ".ocr",
      output: defaultOutput([]),
    },
    batch: { parser: "multi_para", recurse: true, output: defaultOutput(["txt"]) },
    online: { chain: ["local"], timeout: 60, concurrency: 4, engines: {} },
    update: { autoCheck: true, ignoredVersion: "" },
    llm: { providers: [], assign: {} },
    translate: defaultTranslateOptions(),
    vlm: {
      provider: "deepseek",
      model: "",
      baseUrl: "",
      timeout: 60,
      review: { enabled: false, screenshot: false, concurrency: 4, grace: 10, lowConf: 0 },
    },
  };
}

/** 以默认值为骨架合并已保存的设置（只接受类型一致的字段，兼容旧版本配置）。 */
export function mergeSettings<T>(base: T, saved: unknown): T {
  if (Array.isArray(base)) return (Array.isArray(saved) ? saved : base) as T;
  if (base && typeof base === "object") {
    // 空对象表示键不固定的字典（如各引擎的字段），整体采用已保存的值
    if (Object.keys(base).length === 0) {
      return (saved && typeof saved === "object" && !Array.isArray(saved) ? saved : base) as T;
    }
    const out: Record<string, unknown> = { ...(base as Record<string, unknown>) };
    if (saved && typeof saved === "object" && !Array.isArray(saved)) {
      for (const [k, v] of Object.entries(saved as Record<string, unknown>)) {
        if (k in out) out[k] = mergeSettings(out[k], v);
      }
    }
    return out as T;
  }
  return (typeof saved === typeof base ? saved : base) as T;
}

export const useSettings = defineStore("settings", () => {
  const s = ref<Settings>(defaultSettings());
  const loaded = ref(false);
  let timer: ReturnType<typeof setTimeout> | undefined;

  async function load() {
    if (isTauri()) {
      try {
        s.value = mergeSettings(defaultSettings(), await getSettings());
      } catch (e) {
        console.error("读取设置失败", e);
      }
    }
    loaded.value = true;
  }

  // 任意修改 400ms 后自动保存
  watch(
    s,
    (v) => {
      if (!loaded.value || !isTauri()) return;
      clearTimeout(timer);
      timer = setTimeout(() => saveSettings(JSON.parse(JSON.stringify(v))).catch(console.error), 400);
    },
    { deep: true },
  );

  return { s, loaded, load };
});
