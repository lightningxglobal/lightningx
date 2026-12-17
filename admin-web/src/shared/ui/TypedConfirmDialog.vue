<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import Dialog from './Dialog.vue'
import Button from './Button.vue'

// 危险操作：必须键入 expected（区分大小写、不去空格）才能确认。文案全由 props／slots 传入。
const props = withDefaults(
  defineProps<{
    title: string
    expected: string
    inputLabel: string
    confirmLabel: string
    cancelLabel: string
    danger?: boolean
  }>(),
  { danger: true },
)
const emit = defineEmits<{ confirm: [] }>()
const open = defineModel<boolean>({ required: true })
const typed = ref('')
const matched = computed(() => props.expected !== '' && typed.value === props.expected)

watch(open, (v) => {
  if (v) typed.value = ''
})

function confirm() {
  if (matched.value) emit('confirm')
}
</script>

<template>
  <Dialog
    v-model="open"
    :title="title"
    :danger="danger"
  >
    <slot />
    <label class="field">
      <span class="lbl">{{ inputLabel }}</span>
      <input
        v-model="typed"
        class="input"
        type="text"
        autocomplete="off"
        spellcheck="false"
        @keydown.enter.prevent="confirm"
      >
    </label>
    <template #footer="{ close }">
      <Button
        variant="secondary"
        @click="close"
      >
        {{ cancelLabel }}
      </Button>
      <Button
        :variant="danger ? 'danger' : 'primary'"
        :disabled="!matched"
        data-testid="confirm"
        @click="confirm"
      >
        {{
          confirmLabel
        }}
      </Button>
    </template>
  </Dialog>
</template>

<style scoped>
.field {
  display: block;
  margin-top: 12px;
}
.lbl {
  display: block;
  margin-bottom: 4px;
  color: var(--text-2);
  font-size: 13px;
}
.input {
  width: 100%;
  box-sizing: border-box;
  min-height: 36px;
  padding: 0 12px;
  font: inherit;
  background: var(--surface);
  color: var(--text);
  border: 1px solid var(--border-strong);
  border-radius: 8px;
}
.input:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
</style>
