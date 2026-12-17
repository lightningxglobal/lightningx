<script setup lang="ts">
defineOptions({ name: 'UiBanner' })

const props = withDefaults(defineProps<{ variant?: 'info' | 'warn' | 'error' }>(), { variant: 'info' })
const ICONS = { info: 'ℹ', warn: '▲', error: '✕' } as const
</script>

<template>
  <div
    class="banner"
    :class="`b-${variant}`"
    :role="variant === 'error' ? 'alert' : 'status'"
  >
    <span
      class="icon"
      aria-hidden="true"
    >{{ ICONS[props.variant] }}</span>
    <div class="msg">
      <slot />
    </div>
  </div>
</template>

<style scoped>
.banner {
  display: flex;
  gap: 8px;
  padding: var(--banner-pad-y) var(--banner-pad-x);
  border-radius: var(--radius-lg);
  border: 1px solid transparent;
  font-size: 14px;
  line-height: 22px;
}
.b-info {
  background: var(--idle-bg);
  color: var(--text);
  border-color: var(--border-strong);
}
.b-warn {
  background: var(--warn-bg);
  color: var(--warn);
  border-color: var(--warn);
}
.b-error {
  background: var(--bad-bg);
  color: var(--bad);
  border-color: var(--bad);
}
.msg {
  flex: 1;
}
</style>
