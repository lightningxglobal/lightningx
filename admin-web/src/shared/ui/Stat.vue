<script setup lang="ts">
defineOptions({ name: 'UiStat' })

// value 与 change 是字符串，原样显示，不转 number。
defineProps<{ label: string; value: string; change?: string; trend?: 'up' | 'down' | 'flat' }>()
</script>

<template>
  <div class="stat">
    <div class="label">
      {{ label }}
    </div>
    <div class="value">
      {{ value }}
    </div>
    <div
      v-if="change"
      class="change"
      :class="trend ? `trend-${trend}` : ''"
    >
      <span
        v-if="trend"
        class="arrow"
        aria-hidden="true"
      >{{
        trend === 'up' ? '↑' : trend === 'down' ? '↓' : '→'
      }}</span>
      {{ change }}
    </div>
  </div>
</template>

<style scoped>
.label {
  font-size: 12px;
  line-height: 16px;
  color: var(--muted);
}
.value {
  font-size: 28px;
  line-height: 36px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  color: var(--text);
}
.change {
  font-size: 13px;
  line-height: 20px;
  color: var(--text-2);
  font-variant-numeric: tabular-nums;
}
.trend-up {
  color: var(--ok);
}
.trend-down {
  color: var(--bad);
}
</style>
