<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useApi } from '../../api/index.ts'
import { cellText, scaledText } from '../../shared/reads/cell.ts'
import ReadStatus from '../../shared/reads/ReadStatus.vue'
import { useReadList } from '../../shared/reads/useReadList.ts'
import { Button, Card, Select } from '../../shared/ui/index.ts'
import InsuranceLedgerBlock from './InsuranceLedgerBlock.vue'
import MarkPricesBlock from './MarkPricesBlock.vue'
import LiquidationsBlock from './LiquidationsBlock.vue'

// 风控四个只读读口（risk.read）：标记价、强平进行中、资金费残留、卡住的订单预留。按风控组选择；行原样展示，数值全是字符串。
// 强平行的「重试强平」只在持有 liquidation.retry（功能项 account.restrict 写档）时出现，由页面接手走危险操作流程。
const props = defineProps<{ groups: string[]; canRetry: boolean }>()
const emit = defineEmits<{ retry: [row: { account: string; instrument: string; group: string }] }>()
const { t } = useI18n()

const group = ref('')
const options = computed(() => props.groups.map((g) => ({ value: g, label: t('riskFund.groupTitle', { group: g }) })))
watch(
  () => props.groups,
  (gs) => {
    if (!gs.includes(group.value)) group.value = gs[0] ?? ''
  },
  { immediate: true },
)

const residue = useReadList({ perm: 'risk.read', fetch: (_p, s) => useApi().riskFundingResidual(group.value, s) })
const stuck = useReadList({ perm: 'risk.read', fetch: (p, s) => useApi().riskStuckReservations(group.value, p, s) })
const insurance = ref<InstanceType<typeof InsuranceLedgerBlock> | null>(null)
const markBlock = ref<InstanceType<typeof MarkPricesBlock> | null>(null)
const liqBlock = ref<InstanceType<typeof LiquidationsBlock> | null>(null)
function reloadLists(): void {
  if (group.value === '') return
  void residue.load()
  void stuck.load()
  liqBlock.value?.reload()
}
function reloadAll(): void {
  reloadLists()
	insurance.value?.reload()
  markBlock.value?.reload()
}
watch(group, reloadLists, { immediate: true })
defineExpose({ reload: reloadAll })

const listText = (v: unknown): string => (Array.isArray(v) ? v.map(cellText).join(', ') : cellText(v))
</script>

<template>
  <div
    class="root"
    data-testid="risk-reads"
  >
    <div class="bar">
      <Select
        v-model="group"
        :label="t('riskFund.read.group')"
        :options="options"
        :disabled="groups.length === 0"
        data-testid="read-group"
      />
      <Button
        :disabled="group === ''"
        data-testid="read-reload"
        @click="reloadAll()"
      >
        {{ t('riskFund.read.reload') }}
      </Button>
    </div>
    <p
      v-if="groups.length === 0"
      class="note"
      data-testid="read-nogroup"
    >
      {{ t('riskFund.read.noGroup') }}
    </p>
    <template v-else>
      <InsuranceLedgerBlock ref="insurance" :group="group" />
      <MarkPricesBlock
        ref="markBlock"
        :group="group"
      />

      <LiquidationsBlock
        ref="liqBlock"
        :group="group"
        :can-retry="canRetry"
        @retry="(r) => emit('retry', r)"
      />

      <Card
        pad="lg"
        data-testid="read-funding"
      >
        <h3 class="h3">
          {{ t('riskFund.read.residue.title') }}
        </h3>
        <ReadStatus
          :list="residue"
          who="risk"
          testid="residue"
        />
        <p
          v-if="residue.status.value === 'ok' && residue.rows.value.length === 0"
          class="note"
          data-testid="residue-empty"
        >
          {{ t('riskFund.read.residue.empty') }}
        </p>
        <div
          v-else-if="residue.status.value === 'ok'"
          class="wrap"
        >
          <table class="tbl">
            <thead>
              <tr>
                <th
                  v-for="c in ['asset', 'amount', 'since', 'instruments']"
                  :key="c"
                  scope="col"
                >
                  {{ t(`riskFund.read.residue.columns.${c}`) }}
                </th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="r in residue.rows.value"
                :key="cellText(r['asset'])"
                :data-testid="`residue-row-${cellText(r['asset'])}`"
              >
                <td>{{ cellText(r['asset']) }}</td>
                <td class="num">
                  {{ scaledText(r['amount'], r['scale']) }}
                </td>
                <td>{{ cellText(r['since']) }}</td>
                <td>{{ listText(r['instruments']) }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </Card>

      <Card
        pad="lg"
        data-testid="read-stuck"
      >
        <h3 class="h3">
          {{ t('riskFund.read.stuck.title') }}
        </h3>
        <p class="note">
          {{ t('riskFund.read.stuck.desc') }}
        </p>
        <ReadStatus
          :list="stuck"
          who="risk"
          testid="stuck"
        />
        <p
          v-if="stuck.status.value === 'ok' && stuck.rows.value.length === 0"
          class="note"
          data-testid="stuck-empty"
        >
          {{ t('riskFund.read.stuck.empty') }}
        </p>
        <div
          v-else-if="stuck.status.value === 'ok'"
          class="wrap"
        >
          <table class="tbl">
            <thead>
              <tr>
                <th
                  v-for="c in ['account', 'orderRef', 'asset', 'amount', 'since', 'reason']"
                  :key="c"
                  scope="col"
                >
                  {{ t(`riskFund.read.stuck.columns.${c}`) }}
                </th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="r in stuck.rows.value"
                :key="cellText(r['order_ref'])"
                :data-testid="`stuck-row-${cellText(r['order_ref'])}`"
              >
                <td class="num">
                  {{ cellText(r['account']) }}
                </td>
                <td>{{ cellText(r['order_ref']) }}</td>
                <td>{{ cellText(r['asset']) }}</td>
                <td class="num">
                  {{ scaledText(r['amount'], r['scale']) }}
                </td>
                <td>{{ cellText(r['since']) }}</td>
                <td>{{ cellText(r['reason']) }}</td>
              </tr>
            </tbody>
          </table>
        </div>
        <Button
          v-if="stuck.nextCursor.value !== ''"
          :disabled="stuck.moreBusy.value"
          data-testid="stuck-more"
          @click="stuck.more()"
        >
          {{ t('riskFund.read.more') }}
        </Button>
      </Card>
    </template>
  </div>
</template>

<style scoped>
.bar {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-3);
  flex-wrap: wrap;
  margin-bottom: var(--sp-3);
}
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
.root {
  display: grid;
  gap: var(--sp-4);
}
</style>
