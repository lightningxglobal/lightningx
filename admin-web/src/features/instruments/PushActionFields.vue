<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner, Input, Select } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'

// 合约更新推送人工动作对话框的表单项（fields-after 插槽）：目标（只读，端点名或集群组名）；注销的后果提示（必需采用方另给一条）；
// 裁决权威倒退的选择（已处理／误报）与备注。键入确认的词：端点名／集群组名／固定确认串（对话框里写明）。
const props = defineProps<{ action: DangerousAction; disabled: boolean }>()
const { t } = useI18n()
const payload = props.action.form.payload
const id = computed(() => props.action.spec.value?.id ?? '')
const text = (k: string): string => (typeof payload[k] === 'string' ? (payload[k] as string) : '')
const isGroup = computed(() => id.value === 'resubmitGroup')
const isAdjudicate = computed(() => id.value === 'adjudicateRegression')
const isDeregister = computed(() => id.value === 'deregisterEndpoint')
const target = computed(() => (isGroup.value ? text('cluster_group') : text('endpoint')))
const verdict = computed({
  get: () => text('action'),
  set: (v: string) => {
    payload['action'] = v
  },
})
const note = computed({
  get: () => text('note'),
  set: (v: string) => {
    payload['note'] = v
  },
})
const verdictOptions = (['handled', 'false_alarm'] as const).map((v) => ({ value: v, label: t(`instruments.push.fields.actions.${v}`) }))
const err = (code: string) => {
  const c = props.action.extra.value.find((x) => x === code)
  return c ? t(`writeForm.errors.${c}`) : undefined
}
</script>

<template>
  <div
    v-if="!isAdjudicate"
    class="full"
  >
    <span class="k">{{ isGroup ? t('instruments.push.fields.group') : t('instruments.push.fields.endpoint') }}</span>
    <code
      class="sym"
      data-testid="push-act-target"
    >{{ target }}</code>
    <small class="hint">{{ isGroup ? t('instruments.push.fields.groupConfirmHint') : t('instruments.push.fields.confirmHint') }}</small>
  </div>
  <template v-if="isDeregister">
    <Banner
      variant="error"
      class="full"
      data-testid="push-dereg-warn"
    >
      <strong>{{ t('instruments.push.fields.deregisterWarn') }}</strong>
    </Banner>
    <Banner
      v-if="text('required') === '1'"
      variant="warn"
      class="full"
      data-testid="push-dereg-required"
    >
      {{ t('instruments.push.fields.deregisterRequired') }}
    </Banner>
  </template>
  <template v-if="isAdjudicate">
    <Select
      v-model="verdict"
      :label="t('instruments.push.fields.action')"
      :options="verdictOptions"
      :error="err('adjudicate_action_invalid')"
      :disabled="disabled"
      data-testid="field-adjudicate-action"
    />
    <p
      class="full note"
      data-testid="adjudicate-hint"
    >
      {{ verdict === 'false_alarm' ? t('instruments.push.fields.falseAlarmHint') : t('instruments.push.fields.handledHint') }}
    </p>
    <Input
      v-model="note"
      :label="t('instruments.push.fields.note')"
      :hint="t('instruments.push.fields.noteHint')"
      :error="err('adjudicate_note_invalid')"
      :disabled="disabled"
      data-testid="field-adjudicate-note"
    />
  </template>
</template>

<style scoped>
.full {
  grid-column: 1 / -1;
}
.k {
  margin-right: var(--sp-2);
  color: var(--text-2);
}
.sym {
  font-family: var(--font-mono);
}
.hint,
.note {
  display: block;
  color: var(--text-2);
}
</style>
