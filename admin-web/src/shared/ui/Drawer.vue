<script setup lang="ts">
defineOptions({ name: 'UiDrawer' })

import { ref, useId } from 'vue'
import { useModal } from './useModal'

const props = withDefaults(defineProps<{ title: string; closeOnOverlay?: boolean }>(), {
  closeOnOverlay: true,
})
const emit = defineEmits<{ close: [] }>()
const open = defineModel<boolean>({ required: true })
const root = ref<HTMLElement | null>(null)
const titleId = useId()

function close() {
  open.value = false
  emit('close')
}
const { onKeydown } = useModal(open, root, close)

function onOverlay(e: MouseEvent) {
  if (props.closeOnOverlay && e.target === e.currentTarget) close()
}
</script>

<template>
  <div
    v-if="open"
    class="overlay"
    data-testid="drawer-overlay"
    @mousedown="onOverlay"
  >
    <aside
      ref="root"
      class="drawer"
      role="dialog"
      aria-modal="true"
      :aria-labelledby="titleId"
      tabindex="-1"
      @keydown="onKeydown"
    >
      <h2
        :id="titleId"
        class="title"
      >
        {{ title }}
      </h2>
      <div class="body">
        <slot />
      </div>
    </aside>
  </div>
</template>

<style scoped>
.overlay {
  position: fixed;
  inset: 0;
  display: flex;
  justify-content: flex-end;
  background: var(--scrim);
  z-index: 100;
}
.drawer {
  width: min(var(--drawer-width), 100%);
  height: 100%;
  overflow: auto;
  box-sizing: border-box;
  background: var(--surface);
  color: var(--text);
  border-left: 1px solid var(--border);
  padding: 20px;
  animation: slide 200ms ease-out;
}
.drawer:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: -2px;
}
.title {
  margin: 0 0 12px;
  font-size: 16px;
  line-height: 24px;
  font-weight: 600;
}
@keyframes slide {
  from {
    transform: translateX(24px);
    opacity: 0;
  }
}
@media (prefers-reduced-motion: reduce) {
  .drawer {
    animation: none;
  }
}
</style>
