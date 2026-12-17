<script setup lang="ts">
defineOptions({ name: 'UiDialog' })

import { ref, useId } from 'vue'
import { useModal } from './useModal'

const props = withDefaults(
  defineProps<{ title: string; closeOnOverlay?: boolean; danger?: boolean }>(),
  { closeOnOverlay: false, danger: false },
)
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
    data-testid="dialog-overlay"
    @mousedown="onOverlay"
  >
    <div
      ref="root"
      class="dialog"
      :class="{ danger }"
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
      <div
        v-if="$slots['footer']"
        class="foot"
      >
        <slot
          name="footer"
          :close="close"
        />
      </div>
    </div>
  </div>
</template>

<style scoped>
.overlay {
  position: fixed;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  background: var(--scrim);
  z-index: 100;
}
.dialog {
  width: min(var(--dialog-width), 100%);
  max-height: 90vh;
  overflow: auto;
  background: var(--surface);
  color: var(--text);
  border: 1px solid var(--border);
  border-radius: 12px;
  padding: 20px;
  animation: pop 160ms ease-out;
}
.dialog.danger {
  border-color: var(--danger);
}
.dialog:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.title {
  margin: 0 0 12px;
  font-size: 16px;
  line-height: 24px;
  font-weight: 600;
}
.foot {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 16px;
}
@keyframes pop {
  from {
    opacity: 0;
    transform: translateY(8px);
  }
}
@media (prefers-reduced-motion: reduce) {
  .dialog {
    animation: none;
  }
}
</style>
