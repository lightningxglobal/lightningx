<script setup lang="ts">
defineOptions({ name: 'UiInput' })

import { computed, useId } from 'vue'

const props = withDefaults(
  defineProps<{
    label: string
    type?: 'text' | 'password' | 'search' | 'email'
    hint?: string
    error?: string
    disabled?: boolean
    placeholder?: string
    autocomplete?: string
  }>(),
  { type: 'text', hint: undefined, error: undefined, disabled: false, placeholder: undefined, autocomplete: undefined },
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
    <input
      :id="id"
      v-model="model"
      class="ctl"
      :type="type"
      :disabled="disabled"
      :placeholder="placeholder"
      :autocomplete="autocomplete"
      :aria-invalid="error ? 'true' : undefined"
      :aria-describedby="describedby"
    >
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
  min-height: 36px;
  padding: 0 12px;
  font: inherit;
  background: var(--surface);
  color: var(--text);
  border: 1px solid var(--border-strong);
  border-radius: 8px;
}
.ctl:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.ctl:disabled {
  opacity: 0.55;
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
