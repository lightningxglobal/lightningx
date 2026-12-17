<script setup lang="ts">
defineOptions({ name: 'UiTextarea' })

import { computed, useId } from 'vue'

const props = withDefaults(
  defineProps<{ label: string; hint?: string; error?: string; disabled?: boolean; rows?: number }>(),
  { hint: undefined, error: undefined, disabled: false, rows: 4 },
)
const model = defineModel<string>({ default: '' })
const id = useId()
const describedby = computed(() =>
  [props.hint ? `${id}-hint` : '', props.error ? `${id}-err` : ''].filter(Boolean).join(' ') || undefined,
)
</script>

<template>
  <div class="field">
    <label
      :for="id"
      class="lbl"
    >{{ label }}</label>
    <textarea
      :id="id"
      v-model="model"
      class="ctl"
      :rows="rows"
      :disabled="disabled"
      :aria-invalid="error ? 'true' : undefined"
      :aria-describedby="describedby"
    />
    <div
      v-if="hint"
      :id="`${id}-hint`"
      class="hint"
    >
      {{ hint }}
    </div>
    <div
      v-if="error"
      :id="`${id}-err`"
      class="err"
    >
      {{ error }}
    </div>
  </div>
</template>

<style scoped>
.field {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.lbl {
  font-size: 13px;
  color: var(--text-2);
}
.ctl {
  padding: 8px 12px;
  font: inherit;
  background: var(--surface);
  color: var(--text);
  border: 1px solid var(--border-strong);
  border-radius: 8px;
  resize: vertical;
}
.ctl:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.ctl[aria-invalid='true'] {
  border-color: var(--bad);
}
.hint {
  font-size: 12px;
  color: var(--muted);
}
.err {
  font-size: 12px;
  color: var(--bad);
}
</style>
