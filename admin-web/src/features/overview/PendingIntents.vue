<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { IntentState, PendingIntent } from '../../api/types.ts'
import { formatInstant } from '../../shared/format/time.ts'
import AdminName from '../../shared/ui/AdminName.vue'
import { Card, EmptyState, StatusPill, Table, type PillStatus, type TableColumn } from '../../shared/ui/index.ts'

const props = defineProps<{ rows: PendingIntent[] }>()
const { t, locale } = useI18n()

// 合并列：每列仍对应 PendingIntent 的字段（COLUMN_KEYS 全覆盖），只是把相关的两个字段叠在一格里。
const columns = computed<TableColumn[]>(() => {
  const c = (k: keyof PendingIntent) => t(`overview.columns.${k}`)
  return [
    { key: 'intent', label: `${c('intent_id')} / ${c('created_at')}` },
    { key: 'group', label: c('group') },
    { key: 'kindres', label: `${c('kind')} / ${c('resource')}` },
    { key: 'opref', label: `${c('operator')} / ${c('ref')}` },
    { key: 'state', label: c('state') },
    { key: 'attempts', label: c('attempts'), numeric: true },
    { key: 'err', label: `${c('last_error')} / ${c('next_attempt_at')}` },
    { key: 'late', label: c('late') },
  ]
})
const rows = computed(() => props.rows as unknown as Record<string, unknown>[])
const asIntent = (r: Record<string, unknown>) => r as unknown as PendingIntent
const isLate = (p: PendingIntent) => p.late !== undefined && p.late !== ''
const tone = (r: Record<string, unknown>) => (isLate(asIntent(r)) ? ('bad' as const) : undefined)
const PILL: Record<IntentState, PillStatus> = { applied: 'healthy', pending: 'stale', failed: 'unhealthy', superseded: 'neutral', cancelled: 'neutral' }
const fmt = (v: string | undefined) => (v ? formatInstant(v, locale.value) : '')
</script>

<template>
  <Card pad="none">
    <Table
      :columns="columns"
      :rows="rows"
      row-key="intent_id"
      density="comfortable"
      :row-tone="tone"
      :caption="t('overview.pendingTitle')"
      data-testid="pending-table"
    >
      <template #cell-intent="{ row }">
        <span class="stack">
          <span class="mono">{{ asIntent(row).intent_id }}</span>
          <small>{{ t('overview.createdShort', { time: fmt(asIntent(row).created_at) }) }}</small>
        </span>
      </template>
      <template #cell-group="{ row }">
        {{ asIntent(row).group }}
      </template>
      <template #cell-kindres="{ row }">
        <span class="stack">
          {{ asIntent(row).kind }}
          <small>{{ asIntent(row).resource }}</small>
        </span>
      </template>
      <template #cell-opref="{ row }">
        <span class="stack">
          <AdminName :value="asIntent(row).operator" />
          <small><AdminName :value="asIntent(row).ref" /></small>
        </span>
      </template>
      <template #cell-state="{ row }">
        <StatusPill
          :status="PILL[asIntent(row).state] ?? 'neutral'"
          :label="asIntent(row).state"
        />
      </template>
      <template #cell-attempts="{ row }">
        <span class="mono">{{ asIntent(row).attempts }}</span>
      </template>
      <template #cell-err="{ row }">
        <span
          v-if="asIntent(row).last_error || asIntent(row).next_attempt_at"
          class="stack"
        >
          {{ asIntent(row).last_error }}
          <small v-if="asIntent(row).next_attempt_at">{{ t('overview.nextShort', { time: fmt(asIntent(row).next_attempt_at) }) }}</small>
        </span>
        <span
          v-else
          class="muted"
        >—</span>
      </template>
      <template #cell-late="{ row }">
        <span
          v-if="isLate(asIntent(row))"
          class="late"
          :data-testid="`late-${asIntent(row).intent_id}`"
        ><span aria-hidden="true">✕ </span>{{ asIntent(row).late }}</span>
        <span
          v-else
          class="muted"
        >—</span>
      </template>
      <template #empty>
        <EmptyState :title="t('overview.pendingEmpty')" />
      </template>
    </Table>
  </Card>
</template>

<style scoped>
/* 表格 caption 给读屏器用（可见标题是外面的 h2），视觉上隐藏，免得窄屏卡片列表里被挤成竖排 */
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
.mono {
  font-family: var(--font-mono);
}
.muted {
  color: var(--muted);
}
.late {
  color: var(--bad);
  font-weight: var(--fw-semibold);
}
</style>
