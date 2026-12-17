<script setup lang="ts">
defineOptions({ name: 'UiTooltip' })

import { ref, useId } from 'vue'

defineProps<{ text: string }>()
const shown = ref(false)
const id = useId()
</script>

<template>
  <span
    class="tt"
    @mouseenter="shown = true"
    @mouseleave="shown = false"
    @focusin="shown = true"
    @focusout="shown = false"
    @keydown.esc="shown = false"
  >
    <slot :describedby="id" />
    <span
      v-show="shown"
      :id="id"
      role="tooltip"
      class="bubble"
    >{{ text }}</span>
  </span>
</template>

<style scoped>
.tt {
  position: relative;
  display: inline-block;
}
.bubble {
  position: absolute;
  left: 50%;
  bottom: calc(100% + 6px);
  transform: translateX(-50%);
  z-index: 50;
  padding: 4px 8px;
  font-size: 12px;
  line-height: 16px;
  white-space: nowrap;
  background: var(--surface-2);
  color: var(--text);
  border: 1px solid var(--border-strong);
  border-radius: 8px;
}
</style>
