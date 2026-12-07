<script setup lang="ts">
// iOS Inset Grouped 列表分组：小标题 + 圆角卡片 + 底部说明。
defineProps<{ title?: string; footer?: string }>();
</script>

<template>
  <section class="group">
    <h3 v-if="title">{{ title }}</h3>
    <div class="rows"><slot /></div>
    <p v-if="footer" class="footer">{{ footer }}</p>
  </section>
</template>

<style scoped>
.group {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
h3 {
  margin: 0 0 0 4px;
  font-size: 11.5px;
  font-weight: 600;
  letter-spacing: 0.03em;
  color: var(--c-text-2);
}
.rows {
  background: var(--c-surface);
  border-radius: 12px;
  overflow: hidden;
  border: 1px solid var(--c-border);
  box-shadow: var(--shadow-sm);
}
.rows > :deep(.row + .row) {
  border-top: 1px solid var(--c-border);
}
.footer {
  margin: 0 4px;
  font-size: 12px;
  color: var(--c-text-2);
  line-height: 1.5;
}
</style>
