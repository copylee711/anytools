// PDF 翻译：选项、启动任务。进度通过 `translate` 事件推送。
import { invoke } from "@tauri-apps/api/core";

export interface TranslateOptions {
  /** 源语言，auto 为自动 */
  sourceLang: string;
  targetLang: string;
  /** 页范围，如 1-3,5；空为全部 */
  pages: string;
  /** 输出单语（只有译文）PDF */
  mono: boolean;
  /** 输出双语对照 PDF */
  dual: boolean;
  /** side：原文与译文左右并排；alternate：原文页与译文页交替 */
  dualMode: "side" | "alternate";
  /** 双语对照时译文在前（左侧 / 前一页） */
  translationFirst: boolean;
  /** 不翻译参考文献 */
  skipReferences: boolean;
  /** 翻译表格中的文字 */
  translateTables: boolean;
  /** 输出只保留翻译过的页 */
  onlyTranslatedPages: boolean;
  /** 术语表 CSV 路径（列：source,target[,tgt_lng]） */
  glossary: string;
  /** 翻译前用大模型自动提取全文术语，统一译名 */
  autoTerms: boolean;
  /** 追加到系统提示词的自定义要求 */
  prompt: string;
  /** 译文字体：auto / serif / sans / 字体文件路径 */
  font: string;
  /** 扫描页先 OCR 再翻译 */
  ocrScanned: boolean;
  /** 版面分析模型 */
  layoutModel: string;
  /** 输出目录，空为与原文件同目录 */
  outputDir: string;
  /** 跳过文档末尾的页数 */
  skipLastPages: number;
  /** 不使用缓存的译文 */
  ignoreCache: boolean;
  /** 另存术语表（含自动提取的术语） */
  saveGlossary: boolean;
}

export function defaultTranslateOptions(): TranslateOptions {
  return {
    sourceLang: "auto",
    targetLang: "zh-CN",
    pages: "",
    mono: true,
    dual: true,
    dualMode: "side",
    translationFirst: false,
    skipReferences: true,
    translateTables: false,
    onlyTranslatedPages: false,
    glossary: "",
    autoTerms: true,
    prompt: "",
    font: "auto",
    ocrScanned: false,
    layoutModel: "pp-doclayoutv3",
    outputDir: "",
    skipLastPages: 0,
    ignoreCache: false,
    saveGlossary: false,
  };
}

export const LANGS = ["auto", "en", "zh-CN", "zh-TW", "ja", "ko", "fr", "de", "es", "ru", "pt", "it", "ar"] as const;

/** 翻译任务进度事件。 */
export interface TranslateEvent {
  job: number;
  file: string;
  stage: "layout" | "terms" | "translate" | "render" | "done" | "failed" | "cancelled";
  done: number;
  total: number;
  message?: string;
  outputs?: string[];
  stats?: TranslateStats;
}

export interface TranslateStats {
  pages: number;
  paragraphs: number;
  cached: number;
  promptTokens: number;
  completionTokens: number;
  elapsedMs: number;
}

export const translateStart = (files: string[], options: TranslateOptions) =>
  invoke<number>("translate_start", { files, options });

export const translateCancel = (job: number) => invoke<boolean>("job_cancel", { job });
