<script setup lang="ts">
import { computed, useId } from 'vue'
import { sanitizeAmount } from './sanitizeAmount'

// 金额／数量／价格：值与 modelValue 一律是字符串，只含十进制数字与至多一个小数点。
const props = withDefaults(
  defineProps<{ label: string; hint?: string; error?: string; disabled?: boolean; placeholder?: string }>(),
  { hint: undefined, error: undefined, disabled: false, placeholder: undefined },
)
const model = defineModel<string>({ default: '' })
const id = useId()
const describedby = computed(() =>
  [props.hint ? `${id}-hint` : '', props.error ? `${id}-err` : ''].filter(Boolean).join(' ') || undefined,
)

function onInput(e: Event) {
  const el = e.target as HTMLInputElement
  const clean = sanitizeAmount(el.value)
  if (el.value !== clean) el.value = clean
  model.value = clean
}

function onPaste(e: ClipboardEvent) {
  const el = e.target as HTMLInputElement
  const text = e.clipboardData?.getData('text') ?? ''
  e.preventDefault()
  const start = el.selectionStart ?? el.value.length
  const end = el.selectionEnd ?? el.value.length
  const clean = sanitizeAmount(el.value.slice(0, start) + text + el.value.slice(end))
  el.value = clean
  model.value = clean
}
</script>

<template>
  <div class="field">
    <label
      :for="id"
      class="lbl"
    >{{ label }}</label>
    <input
      :id="id"
      class="ctl"
      type="text"
      inputmode="decimal"
      autocomplete="off"
      :value="model"
      :disabled="disabled"
      :placeholder="placeholder"
      :aria-invalid="error ? 'true' : undefined"
      :aria-describedby="describedby"
      @input="onInput"
      @paste="onPaste"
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
  text-align: right;
  font-variant-numeric: tabular-nums;
  background: var(--surface);
  color: var(--text);
  border: 1px solid var(--border-strong);
  border-radius: 8px;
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
