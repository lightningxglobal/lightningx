<script setup lang="ts">
import { watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useApi } from '../../api/index.ts'
import { cellText, isCrossPool } from '../../shared/reads/cell.ts'
import ReadStatus from '../../shared/reads/ReadStatus.vue'
import { useReadList } from '../../shared/reads/useReadList.ts'
import { Button, Card } from '../../shared/ui/index.ts'

// 「强平进行中」区块：读口是 GET /risk/liquidations，权限 state.read（不要求 risk.read：只有 account-admin 这类角色也要看清单并点重试）。
// 风险基金页与账户与用户页共用这一个组件；风控组由宿主页给（风险基金页取自保险基金读口，账户与用户页取自平台状态）。
// 「重试强平」只在 canRetry（liquidation.retry，功能项 account.restrict 写档）时出现，由宿主页接手走危险操作流程。
const props = defineProps<{ group: string; canRetry: boolean }>()
const emit = defineEmits<{ retry: [row: { account: string; instrument: string; group: string }] }>()
const { t, te } = useI18n()

const liqs = useReadList({ perm: 'state.read', fetch: (p, s) => useApi().riskLiquidations(props.group, p, s) })
function reload(): void {
  if (props.group !== '') void liqs.load()
}
watch(() => props.group, reload, { immediate: true })
defineExpose({ reload })

const stateText = (v: unknown): string => (typeof v === 'string' && te(`riskFund.read.liqState.${v}`) ? t(`riskFund.read.liqState.${v}`) : cellText(v))
const poolText = (v: unknown): string => (isCrossPool(v) ? t('riskFund.read.crossPool') : cellText(v))
const str = (v: unknown): string => (typeof v === 'string' ? v : '')
</script>

<template>
  <Card
    pad="lg"
    data-testid="read-liquidations"
  >
    <h3 class="h3">
      {{ t('riskFund.read.liqs.title') }}
    </h3>
    <ReadStatus
      :list="liqs"
      who="risk"
      testid="liqs"
    />
    <p
      v-if="liqs.status.value === 'ok' && liqs.rows.value.length === 0"
      class="note"
      data-testid="liqs-empty"
    >
      {{ t('riskFund.read.liqs.empty') }}
    </p>
    <div
      v-else-if="liqs.status.value === 'ok'"
      class="wrap"
    >
      <table class="tbl">
        <thead>
          <tr>
            <th
              v-for="c in ['account', 'instrument', 'state', 'startedAt', 'attempts', 'lastError']"
              :key="c"
              scope="col"
            >
              {{ t(`riskFund.read.liqs.columns.${c}`) }}
            </th>
            <th
              v-if="canRetry"
              scope="col"
            >
              {{ t('riskFund.read.liqs.columns.action') }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="r in liqs.rows.value"
            :key="`${cellText(r['account'])}-${cellText(r['instrument'])}`"
            :data-testid="`liq-row-${cellText(r['account'])}-${cellText(r['instrument'])}`"
          >
            <td class="num">
              {{ cellText(r['account']) }}
            </td>
            <td>{{ poolText(r['instrument']) }}</td>
            <td>{{ stateText(r['state']) }}</td>
            <td>{{ cellText(r['started_at']) }}</td>
            <td class="num">
              {{ cellText(r['attempts']) }}
            </td>
            <td>{{ cellText(r['last_error']) }}</td>
            <td v-if="canRetry">
              <Button
                variant="danger"
                :data-testid="`liq-retry-${cellText(r['account'])}-${cellText(r['instrument'])}`"
                @click="emit('retry', { account: str(r['account']), instrument: str(r['instrument']), group: str(r['group']) || group })"
              >
                {{ t('riskFund.read.liqs.retry') }}
              </Button>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <Button
      v-if="liqs.nextCursor.value !== ''"
      :disabled="liqs.moreBusy.value"
      data-testid="liqs-more"
      @click="liqs.more()"
    >
      {{ t('riskFund.read.more') }}
    </Button>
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
</style>
