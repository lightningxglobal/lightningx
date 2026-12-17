<script setup lang="ts">
defineOptions({ name: 'UiSkeleton' })

// 加载占位：label 给读屏器（可选）；视觉块本身对读屏隐藏。
withDefaults(defineProps<{ lines?: number; height?: string; width?: string; label?: string }>(), {
  lines: 1,
  height: '16px',
  width: '100%',
  label: undefined,
})
</script>

<template>
  <div
    class="sk"
    role="status"
    aria-busy="true"
  >
    <span
      v-if="label"
      class="sr"
    >{{ label }}</span>
    <span
      v-for="n in lines"
      :key="n"
      class="bar"
      aria-hidden="true"
      :style="{ height, width: n === lines && lines > 1 ? '60%' : width }"
    />
  </div>
</template>

<style scoped>
.sk {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.bar {
  display: block;
  border-radius: 8px;
  background: var(--surface-2);
  animation: pulse 1.4s ease-in-out infinite;
}
.sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
@keyframes pulse {
  50% {
    opacity: 0.5;
  }
}
@media (prefers-reduced-motion: reduce) {
  .bar {
    animation: none;
  }
}
</style>
