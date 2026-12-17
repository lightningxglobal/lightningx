<script setup lang="ts">
// 只有图标的按钮必须有可访问名称：label 是必填 prop，渲染为 aria-label。
withDefaults(defineProps<{ label: string; disabled?: boolean; type?: 'button' | 'submit' }>(), {
  disabled: false,
  type: 'button',
})
</script>

<template>
  <button
    :type="type"
    class="icon-btn"
    :aria-label="label"
    :disabled="disabled"
  >
    <slot />
  </button>
</template>

<style scoped>
.icon-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 36px;
  height: 36px;
  padding: 0;
  font: inherit;
  border-radius: 8px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--text-2);
  cursor: pointer;
}
.icon-btn:hover:not(:disabled) {
  background: var(--surface-2);
  color: var(--text);
}
.icon-btn:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.icon-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}
</style>
