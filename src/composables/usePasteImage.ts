// 页面内 Ctrl+V 识别剪贴板图片。
//
// 优先用 DOM `paste` 事件（与输入法无关，WebView 直接给出图片字节）；
// 若浏览器没有派发 paste 事件（焦点不在可编辑元素时少数情况），按 `e.code === "KeyV"`
// 兜底调用后端读取系统剪贴板。不用 `e.key`：中文输入法激活时它可能是 "Process"。
import { onActivated, onBeforeUnmount, onDeactivated, onMounted } from "vue";

function isEditable(el: EventTarget | null): boolean {
  const h = el as HTMLElement | null;
  if (!h) return false;
  return h.tagName === "INPUT" || h.tagName === "TEXTAREA" || h.isContentEditable;
}

/**
 * @param onBytes 拿到图片字节（png/jpg 等编码数据）
 * @param onSystem 没有拿到字节时，让后端读系统剪贴板
 * @param enabled 当前是否响应（如二维码页只在“识别”标签下响应）
 */
export function usePasteImage(
  onBytes: (bytes: Uint8Array) => void,
  onSystem: () => void,
  enabled: () => boolean = () => true,
) {
  let fallback: ReturnType<typeof setTimeout> | null = null;

  function onPaste(e: ClipboardEvent) {
    if (!enabled() || isEditable(e.target)) return;
    if (fallback) {
      clearTimeout(fallback);
      fallback = null;
    }
    const file = Array.from(e.clipboardData?.files ?? []).find((f) => f.type.startsWith("image/"));
    e.preventDefault();
    if (file) file.arrayBuffer().then((b) => onBytes(new Uint8Array(b)));
    else onSystem();
  }

  function onKey(e: KeyboardEvent) {
    if (!enabled() || !(e.ctrlKey || e.metaKey) || e.code !== "KeyV" || isEditable(e.target)) return;
    if (fallback) clearTimeout(fallback);
    fallback = setTimeout(() => {
      fallback = null;
      onSystem();
    }, 150);
  }

  // 页面在 KeepAlive 中隐藏时也要停止响应，避免几个模式同时识别
  const on = () => {
    window.addEventListener("paste", onPaste);
    window.addEventListener("keydown", onKey);
  };
  const off = () => {
    window.removeEventListener("paste", onPaste);
    window.removeEventListener("keydown", onKey);
    if (fallback) clearTimeout(fallback);
  };
  onMounted(on);
  onActivated(on);
  onDeactivated(off);
  onBeforeUnmount(off);
}
