<script setup lang="ts" generic="T extends string | number">
// iOS 风格分段控件。
defineProps<{ options: { label: string; value: T }[]; disabled?: boolean }>();
const model = defineModel<T>({ required: true });
</script>

<template>
  <div class="seg" :class="{ disabled }" role="radiogroup">
    <button
      v-for="o in options"
      :key="String(o.value)"
      type="button"
      role="radio"
      :aria-checked="model === o.value"
      :class="{ on: model === o.value }"
      :disabled="disabled"
      @click="model = o.value"
    >
      {{ o.label }}
    </button>
  </div>
</template>

<style scoped>
.seg {
  display: inline-flex;
  padding: 3px;
  gap: 2px;
  border-radius: 10px;
  background: color-mix(in srgb, var(--c-text) 6%, transparent);
  border: 1px solid color-mix(in srgb, var(--c-text) 4%, transparent);
}
.seg button {
  border: 0;
  background: transparent;
  color: var(--c-text-2);
  font: inherit;
  font-size: 12.5px;
  font-weight: 500;
  padding: 4px 12px;
  border-radius: 7px;
  cursor: pointer;
  white-space: nowrap;
  transition:
    background 0.15s ease,
    color 0.15s ease,
    box-shadow 0.15s ease;
}
.seg button:hover:not(.on):not(:disabled) {
  color: var(--c-text);
}
.seg button.on {
  background: var(--c-surface);
  color: var(--c-text);
  font-weight: 600;
  box-shadow:
    0 1px 3px rgba(15, 23, 42, 0.12),
    0 0 0 1px var(--c-border);
}
.seg.disabled {
  opacity: 0.5;
}
</style>
