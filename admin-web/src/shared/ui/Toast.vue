<script setup lang="ts">
defineOptions({ name: 'UiToast' })

import { computed, onBeforeUnmount, onMounted } from 'vue'

// severity=alert 用 assertive（只给 late／部分生效等告警），其余 polite。
const props = withDefaults(
  defineProps<{
    severity?: 'info' | 'success' | 'warn' | 'alert'
    closeLabel: string
    duration?: number
  }>(),
  { severity: 'info', duration: 0 },
)
const emit = defineEmits<{ close: [] }>()
const live = computed(() => (props.severity === 'alert' ? 'assertive' : 'polite'))
let timer: ReturnType<typeof setTimeout> | undefined

onMounted(() => {
  if (props.duration > 0 && props.severity !== 'alert') {
    timer = setTimeout(() => emit('close'), props.duration)
  }
})
onBeforeUnmount(() => clearTimeout(timer))
</script>

<template>
  <div
    class="toast"
    :class="`t-${severity}`"
    :role="severity === 'alert' ? 'alert' : 'status'"
    :aria-live="live"
  >
    <div class="msg">
      <slot />
    </div>
    <button
      type="button"
      class="x"
      :aria-label="closeLabel"
      @click="emit('close')"
    >
      <span aria-hidden="true">×</span>
    </button>
  </div>
</template>

<style scoped>
.toast {
  display: flex;
  align-items: flex-start;
  gap: 12px;
  padding: 12px 16px;
  min-width: 240px;
  background: var(--surface);
  color: var(--text);
  border: 1px solid var(--border-strong);
  border-left-width: 4px;
  border-radius: 8px;
}
.t-success {
  border-left-color: var(--ok);
}
.t-warn {
  border-left-color: var(--warn);
}
.t-alert {
  border-left-color: var(--bad);
}
.msg {
  flex: 1;
}
.x {
  font: inherit;
  background: transparent;
  color: var(--text-2);
  border: 0;
  cursor: pointer;
  border-radius: 4px;
}
.x:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
</style>
