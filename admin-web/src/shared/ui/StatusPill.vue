<script setup lang="ts">
import { computed } from 'vue'

export type PillStatus = 'healthy' | 'unhealthy' | 'unreachable' | 'parse_error' | 'stale' | 'not_wired' | 'neutral'

const props = defineProps<{ status: PillStatus; label: string }>()

// 每态固定图标＋文字，不只靠颜色；未接入用虚线描边。
const ICONS: Record<PillStatus, string> = {
  healthy: '●',
  unhealthy: '▲',
  unreachable: '◌',
  parse_error: '？',
  stale: '⏱',
  not_wired: '┄',
  neutral: '○',
}
const icon = computed(() => ICONS[props.status])
</script>

<template>
  <span
    class="pill"
    :class="`pill-${status}`"
    :data-status="status"
  >
    <span
      class="icon"
      aria-hidden="true"
    >{{ icon }}</span>
    <span class="text">{{ label }}</span>
  </span>
</template>

<style scoped>
.pill {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 10px;
  font-size: 12px;
  line-height: 16px;
  font-weight: 500;
  border-radius: 999px;
  border: 1px solid transparent;
  white-space: nowrap;
}
.pill-healthy {
  color: var(--ok);
  background: var(--ok-bg);
}
.pill-unhealthy {
  color: var(--bad);
  background: var(--bad-bg);
}
.pill-unreachable,
.pill-parse_error,
.pill-stale {
  color: var(--warn);
  background: var(--warn-bg);
}
.pill-neutral {
  color: var(--idle);
  background: var(--idle-bg);
}
.pill-not_wired {
  color: var(--idle);
  background: var(--idle-bg);
  border: 1px dashed var(--idle);
}
</style>
