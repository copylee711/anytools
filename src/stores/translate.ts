// PDF 翻译任务状态：文件列表与进度。事件监听在首次使用时注册，切换页面不丢失进度。
import { defineStore } from "pinia";
import { isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { reactive, ref } from "vue";

import type { TranslateStats } from "../api/translate";

export type TranslateStage =
  "waiting" | "prepare" | "layout" | "terms" | "translate" | "render" | "done" | "failed" | "cancelled";

export interface TranslateFile {
  path: string;
  name: string;
  stage: TranslateStage;
  done: number;
  total: number;
  message?: string;
  outputs: string[];
  stats?: TranslateStats;
}

interface TranslateEventPayload {
  job: number;
  index: number;
  file: string;
  stage: TranslateStage | "finished";
  done: number;
  total: number;
  message: string | null;
  outputs: string[];
  stats: TranslateStats | null;
}

export const useTranslateTask = defineStore("translate-task", () => {
  const files = reactive<TranslateFile[]>([]);
  const jobId = ref<number | null>(null);
  const running = ref(false);
  let listening = false;

  async function ensureListening() {
    if (listening || !isTauri()) return;
    listening = true;
    await listen<TranslateEventPayload>("translate", (e) => {
      const p = e.payload;
      if (p.job !== jobId.value) return;
      if (p.stage === "finished") {
        running.value = false;
        return;
      }
      // 任务只包含开始时待翻译的文件，按顺序对应
      const f = pending.value[p.index];
      if (!f) return;
      f.stage = p.stage;
      f.done = p.done;
      f.total = p.total;
      if (p.message) f.message = p.message;
      if (p.outputs.length) f.outputs = p.outputs;
      if (p.stats) f.stats = p.stats;
    });
  }

  /** 本次任务处理的文件（开始时快照）。 */
  const pending = ref<TranslateFile[]>([]);

  function add(paths: string[]) {
    for (const path of paths) {
      if (files.some((f) => f.path === path)) continue;
      files.push({
        path,
        name: path.split(/[\\/]/).pop() ?? path,
        stage: "waiting",
        done: 0,
        total: 0,
        outputs: [],
      });
    }
  }

  function begin(id: number, list: TranslateFile[]) {
    pending.value = list;
    for (const f of list) {
      f.stage = "waiting";
      f.done = 0;
      f.total = 0;
      f.message = undefined;
      f.outputs = [];
      f.stats = undefined;
    }
    jobId.value = id;
    running.value = true;
  }

  return { files, jobId, running, pending, ensureListening, add, begin };
});
