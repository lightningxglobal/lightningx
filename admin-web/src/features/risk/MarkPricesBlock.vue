<script setup lang="ts">
import { computed, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useApi } from '../../api/index.ts'
import { cellText, scaledText } from '../../shared/reads/cell.ts'
import ReadStatus from '../../shared/reads/ReadStatus.vue'
import { useReadList } from '../../shared/reads/useReadList.ts'
import { Card } from '../../shared/ui/index.ts'

const props = defineProps<{ group: string }>()
const { t, locale } = useI18n()
const marks = useReadList({ perm: 'risk.read', fetch: (_p, s) => useApi().riskMarkPrices(props.group, s) })
function reload(): void {
  if (props.group) void marks.load()
}
watch(() => props.group, reload, { immediate: true })
defineExpose({ reload })

const STALE_MS = 60000
const RFC3339 = /^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):\d{2}:\d{2}(?:\.\d{1,9})?(?:Z|[+-]\d{2}:\d{2})$/
const utcTime = computed(() => new Intl.DateTimeFormat(locale.value, {
  timeZone: 'UTC',
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  fractionalSecondDigits: 3,
  hourCycle: 'h23',
}))
function parseUpdatedAt(iso: string): number {
  const ms = Date.parse(iso)
  if (!Number.isFinite(ms)) return NaN
  // Date.parse can normalize nonexistent dates. Check the source date before applying its offset.
  const day = iso.slice(0, 10)
  const midnight = new Date(day + 'T00:00:00Z')
  return midnight.toISOString().startsWith(day) ? ms : NaN
}

const rows = computed(() => {
  const now = Date.now()
  return marks.rows.value.map((row) => {
    const value = row['updated_at']
    const iso = typeof value === 'string' && RFC3339.test(value) ? value : undefined
    const updatedMs = iso ? parseUpdatedAt(iso) : NaN
    return {
      row,
      updatedAt: Number.isFinite(updatedMs) ? iso : undefined,
      updatedMs,
      ageWarning: now - updatedMs > STALE_MS,
    }
  })
})
</script>

<template>
  <Card
    pad="lg"
    data-testid="read-marks"
  >
    <h3 class="h3">
      {{ t('riskFund.read.marks.title') }}
    </h3>
    <ReadStatus
      :list="marks"
      who="risk"
      testid="marks"
    />
    <p
      v-if="marks.status.value === 'ok' && marks.rows.value.length === 0"
      class="note"
      data-testid="marks-empty"
    >
      {{ t('riskFund.read.empty') }}
    </p>
    <div
      v-else-if="marks.status.value === 'ok'"
      class="wrap"
    >
      <table class="tbl">
        <thead>
          <tr>
            <th
              v-for="c in ['instrument', 'mark', 'version', 'source', 'updatedAt']"
              :key="c"
              scope="col"
            >
              {{ t(`riskFund.read.marks.columns.${c}`) }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="{ row: r, updatedAt, updatedMs, ageWarning } in rows"
            :key="cellText(r['instrument'])"
            :data-testid="`mark-row-${cellText(r['instrument'])}`"
          >
            <td>{{ cellText(r['instrument']) }}</td>
            <td class="num">
              {{ scaledText(r['mark_price'], r['scale']) }}
            </td>
            <td class="num">
              {{ cellText(r['version']) }}
            </td>
            <td>{{ cellText(r['source']) }}</td>
            <td>
              <time
                v-if="updatedAt"
                :datetime="updatedAt"
              >{{ utcTime.format(updatedMs) }}</time>
              <template v-else>
                —
              </template>
              <span
                v-if="r['stale'] === true"
                class="warn"
                data-testid="mark-stale"
              >▲ {{ t('riskFund.read.marks.stale') }}</span>
              <span
                v-else-if="ageWarning"
                class="warn"
              >{{ t('riskFund.read.marks.ageWarning') }}</span>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </Card>
</template>

<style scoped>
.h3 {
  margin: 0 0 var(--sp-2);
  font-size: 16px;
  font-weight: var(--fw-semibold);
}
.note {
  margin: 0 0 var(--sp-2);
  color: var(--text-2);
  font-size: 13px;
}
.wrap {
  overflow-x: auto;
}
.tbl {
  border-collapse: collapse;
  width: 100%;
  font-size: 13px;
}
.tbl th,
.tbl td {
  text-align: left;
  padding: 6px 10px;
  border-bottom: 1px solid var(--border);
  white-space: nowrap;
}
.tbl .num {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.warn {
  color: var(--warn);
  font-size: 12px;
}
</style>
