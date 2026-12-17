<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { classifyWriteOutcome } from '../../api/errors.ts'
import { Button, Table, type TableColumn } from '../../shared/ui/index.ts'
import { combineChannels, headlineKey, slowUsed, type ChannelState, type OutcomeRow } from './outcome.ts'

// 逐组结果：applied／pending／failed／superseded／cancelled，附 reason 与 attempts；图标＋文字，不只靠颜色。
// 只有全部 applied（且没有迟到结果）才写「全部确认」；部分 pending 写「部分生效，后台仍在重发」；
// late 只出现在待办／意图读口的行上（写响应的 results[] 里没有），红色人工核对告警。
const props = withDefaults(defineProps<{ rows: OutcomeRow[]; canCancel?: boolean; headline?: boolean }>(), { canCancel: false, headline: true })
const emit = defineEmits<{ cancel: [intentId: string] }>()
const { t } = useI18n()

const outcome = computed(() => classifyWriteOutcome({ results: props.rows.map((r) => ({ outcome: combineChannels(r.channels), late: r.late })) }))
const showChannels = computed(() => slowUsed(props.rows))
const lateRows = computed(() => props.rows.filter((r) => r.late !== ''))
// 全部 applied 但带迟到结果：不是「全部确认」，改写需人工核对。
const headline_ = computed(() => (outcome.value.kind === 'all_applied' && !outcome.value.allConfirmed ? 'danger.headline.applied_late' : headlineKey(outcome.value.kind)))
const partial = computed(() => outcome.value.kind === 'partial_pending')

const ICON: Record<ChannelState, string> = { applied: '✓', pending: '⏱', failed: '✕', superseded: '↷', cancelled: '⊘', unknown: '?' }
const columns = computed<TableColumn[]>(() => [
  { key: 'group', label: t('danger.outcome.columns.group') },
  { key: 'intent', label: t('danger.outcome.columns.intent') },
  { key: 'result', label: t('danger.outcome.columns.result') },
  { key: 'reason', label: t('danger.outcome.columns.reason') },
  { key: 'attempts', label: t('danger.outcome.columns.attempts'), numeric: true },
  ...(showChannels.value ? [{ key: 'channel', label: t('danger.outcome.columns.channel') }] : []),
  { key: 'action', label: t('danger.outcome.columns.action') },
])
const tableRows = computed(() => props.rows as unknown as Record<string, unknown>[])
const asRow = (r: Record<string, unknown>) => r as unknown as OutcomeRow
const tone = (r: Record<string, unknown>) => (asRow(r).outcome === 'failed' || asRow(r).late !== '' ? ('bad' as const) : undefined)
</script>

<template>
  <div
    class="outcome"
    data-testid="danger-outcome"
    :data-kind="outcome.kind"
  >
    <!-- assertive 只用于迟到与部分生效告警 -->
    <div
      v-if="lateRows.length > 0"
      class="alert bad"
      role="alert"
      data-testid="late-alert"
    >
      <strong>{{ t('danger.outcome.lateTitle') }}</strong>
      {{ t('danger.outcome.lateBody') }}
      <code
        v-for="r in lateRows"
        :key="r.intentId"
      >{{ r.intentId }}</code>
    </div>
    <div
      v-if="partial"
      class="alert warn"
      role="alert"
      data-testid="partial-alert"
    >
      ▲ {{ t('danger.headline.partial_pending') }}
    </div>
    <p
      v-else-if="headline && rows.length > 0"
      class="headline"
      role="status"
      aria-live="polite"
      data-testid="outcome-headline"
    >
      <span
        v-if="outcome.allConfirmed"
        class="ic"
        aria-hidden="true"
      >✓</span>{{ t(headline_) }}
    </p>
    <Table
      v-if="rows.length > 0"
      :columns="columns"
      :rows="tableRows"
      row-key="intentId"
      density="compact"
      :row-tone="tone"
      :caption="t('danger.outcome.caption')"
    >
      <template #cell-group="{ row }">
        {{ asRow(row).group }}
      </template>
      <template #cell-intent="{ row }">
        <span class="mono">{{ asRow(row).intentId }}</span>
      </template>
      <template #cell-result="{ row }">
        <span
          :data-testid="`outcome-${asRow(row).group}`"
          :data-outcome="asRow(row).outcome"
        >
          <span
            class="ic"
            aria-hidden="true"
          >{{ ICON[asRow(row).outcome] }}</span>{{ t(`danger.outcome.state.${asRow(row).outcome}`) }}
        </span>
      </template>
      <template #cell-reason="{ row }">
        <!-- 后端给的原因原样显示（pending 的 reason 可以字面等于 not_sent，不翻译） -->
        <code v-if="asRow(row).reason">{{ asRow(row).reason }}</code>
      </template>
      <template #cell-attempts="{ row }">
        {{ asRow(row).attempts }}
      </template>
      <template #cell-channel="{ row }">
        {{ t(`danger.outcome.channel.fast`) }}：{{ t(`danger.outcome.state.${asRow(row).channels.fast}`) }}；{{ t('danger.outcome.channel.slow') }}：{{ asRow(row).channels.slow === 'na' ? t('danger.outcome.channel.na') : t(`danger.outcome.state.${asRow(row).channels.slow}`) }}
      </template>
      <template #cell-action="{ row }">
        <Button
          v-if="canCancel && asRow(row).outcome === 'pending'"
          :data-testid="`cancel-intent-${asRow(row).intentId}`"
          @click="emit('cancel', asRow(row).intentId)"
        >
          {{ t('danger.buttons.cancelIntent') }}
        </Button>
      </template>
    </Table>
  </div>
</template>

<style scoped>
.outcome {
  display: grid;
  gap: 8px;
}
.headline {
  margin: 0;
  font-weight: 600;
}
.alert {
  padding: 8px 12px;
  border-radius: 10px;
  border: 1px solid;
  font-size: 14px;
}
.alert.bad {
  background: var(--bad-bg);
  color: var(--bad);
  border-color: var(--bad);
}
.alert.warn {
  background: var(--warn-bg);
  color: var(--warn);
  border-color: var(--warn);
  font-weight: 600;
}
code {
  margin-left: 6px;
}
.ic {
  margin-right: 4px;
}
</style>
