<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { IntentState, PendingIntent } from '../../api/types.ts'
import { formatInstant } from '../../shared/format/time.ts'
import AdminName from '../../shared/ui/AdminName.vue'
import { Button, Card, EmptyState, StatusPill, Table, type PillStatus, type TableColumn } from '../../shared/ui/index.ts'

// 待办表：来自 /state 的 pending[]（只含调用者可见的部分）。每行是一个风控组上的一条意图；
// 「取消」只对仍待生效的行出现，且只在有 pending.cancel 写档时。已持续多久按 nowMs（最近一次读到数据的时刻）算。
const props = defineProps<{ rows: PendingIntent[]; nowMs: number; canCancel: boolean; canCheck?: boolean; checking?: boolean }>()
const emit = defineEmits<{ check: [intentId: string]; cancel: [intentId: string] }>()
const { t, locale } = useI18n()

const columns = computed<TableColumn[]>(() => {
  const keys = ['intent', 'kindres', 'group', 'opref', 'state', 'age', ...(props.canCancel || props.canCheck ? ['action'] : [])]
  return keys.map((k) => ({ key: k, label: t(`pendingView.columns.${k}`) }))
})
const rows = computed(() => props.rows as unknown as Record<string, unknown>[])
const asIntent = (r: Record<string, unknown>) => r as unknown as PendingIntent
const PILL: Record<IntentState, PillStatus> = { applied: 'healthy', pending: 'stale', failed: 'unhealthy', superseded: 'neutral', cancelled: 'neutral' }
const isLate = (p: PendingIntent) => p.late !== undefined && p.late !== ''
const tone = (r: Record<string, unknown>) => (isLate(asIntent(r)) ? ('bad' as const) : undefined)

function age(p: PendingIntent): string {
  const at = Date.parse(p.created_at)
  if (!Number.isFinite(at)) return '—'
  const s = Math.max(0, Math.floor((props.nowMs - at) / 1000))
  if (s < 60) return t('pendingView.age.s', { s })
  if (s < 3600) return t('pendingView.age.ms', { m: Math.floor(s / 60), s: s % 60 })
  if (s < 86400) return t('pendingView.age.hm', { h: Math.floor(s / 3600), m: Math.floor((s % 3600) / 60) })
  return t('pendingView.age.dh', { d: Math.floor(s / 86400), h: Math.floor((s % 86400) / 3600) })
}
</script>

<template>
  <Card pad="none">
    <Table
      :columns="columns"
      :rows="rows"
      row-key="intent_id"
      density="comfortable"
      :row-tone="tone"
      :caption="t('pendingView.pendingTitle')"
      data-testid="pending-list"
    >
      <template #cell-intent="{ row }">
        <span class="stack">
          <span class="mono">{{ asIntent(row).intent_id }}</span>
          <small>{{ formatInstant(asIntent(row).created_at, locale) }}</small>
        </span>
      </template>
      <template #cell-kindres="{ row }">
        <span class="stack">
          {{ asIntent(row).kind }}
          <small>{{ asIntent(row).resource }}</small>
        </span>
      </template>
      <template #cell-group="{ row }">
        {{ asIntent(row).group }}
      </template>
      <template #cell-opref="{ row }">
        <span class="stack">
          <AdminName :value="asIntent(row).operator" />
          <small><AdminName :value="asIntent(row).ref" /></small>
        </span>
      </template>
      <template #cell-state="{ row }">
        <span class="stack">
          <StatusPill
            :status="PILL[asIntent(row).state] ?? 'neutral'"
            :label="t(`danger.outcome.state.${asIntent(row).state}`)"
          />
          <small v-if="asIntent(row).last_error">{{ asIntent(row).last_error }} · {{ t('pendingView.attempts', { n: asIntent(row).attempts }) }}</small>
          <small
            v-if="isLate(asIntent(row))"
            class="late"
            :data-testid="`late-${asIntent(row).intent_id}`"
          ><span aria-hidden="true">✕ </span>{{ asIntent(row).late }}</small>
        </span>
      </template>
      <template #cell-age="{ row }">
        <span :data-testid="`age-${asIntent(row).intent_id}`">{{ age(asIntent(row)) }}</span>
      </template>
      <template #cell-action="{ row }">
        <Button
          v-if="canCheck"
          :disabled="checking"
          :data-testid="`receipt-${asIntent(row).intent_id}`"
          @click="emit('check', asIntent(row).intent_id)"
        >
          {{ t('pendingView.checkReceipt') }}
        </Button>
        <Button
          v-if="canCancel && asIntent(row).state === 'pending'"
          variant="danger"
          :data-testid="`cancel-${asIntent(row).intent_id}`"
          @click="emit('cancel', asIntent(row).intent_id)"
        >
          {{ t('danger.actions.cancelPending.entry') }}
        </Button>
        <span
          v-else-if="!canCheck"
          class="muted"
        >—</span>
      </template>
      <template #empty>
        <EmptyState
          :title="t('pendingView.empty.title')"
          :description="t('pendingView.empty.body')"
          data-testid="pending-empty"
        />
      </template>
    </Table>
  </Card>
</template>

<style scoped>
:deep(.cap) {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
.stack {
  display: block;
}
.stack small {
  display: block;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--muted);
}
[data-tone='bad'] .stack small {
  color: var(--bad);
}
.stack small.late {
  color: var(--bad);
  font-weight: var(--fw-semibold);
}
.mono {
  font-family: var(--font-mono);
}
.muted {
  color: var(--muted);
}
</style>
