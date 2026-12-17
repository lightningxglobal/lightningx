<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { Button, Card, Table } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'

const { locale, t } = useI18n()
const session = useSessionStore()
const cn = computed(() => locale.value.startsWith('zh'))
const choices = computed(() => ({
  adl: cn.value ? 'ADL 双边结算' : 'ADL settlement',
  insurance: cn.value ? '强平 IOC 与保险基金' : 'Liquidation IOC & insurance',
  orders: cn.value ? '委托' : 'Orders',
  fills: cn.value ? '成交' : 'Fills',
  pnl: cn.value ? '每日已实现盈亏' : 'Daily realized PnL',
}))
type Report = keyof typeof choices.value
type Row = Record<string, string | number | boolean | null>
interface Result { items: Row[]; queried_at: string; truncated: boolean }
const report = ref<Report>('adl')
const account = ref('')
const symbol = ref('')
const hours = ref(24)
const busy = ref(false)
const failed = ref(false)
const results = ref<Result>()
const range = ref('')
const requiresId = computed(() => !['adl','insurance'].includes(report.value))
watch([account,symbol,report,hours], () => { results.value = undefined; failed.value = false })
const columns = computed(() => Object.keys(results.value?.items[0] ?? {}).map(key => ({ key, label: key.replaceAll('_', ' ') })))
const rows = computed(() => (results.value?.items ?? []).map(item => Object.fromEntries(
  Object.entries(item).map(([k,v]) => {
    if (k.endsWith('_mode')) return [k, v === 1 ? (cn.value ? '全仓' : 'Cross') : v === 2 ? (cn.value ? '逐仓' : 'Isolated') : '—']
    if (v !== null && k.endsWith('_at')) return [k, new Date(String(v)).toLocaleString()]
    return [k,v ?? '—']
  }),
)))
async function load() {
  if (busy.value) return
  busy.value = true
  failed.value = false
  results.value = undefined
  const to = new Date()
  const from = new Date(to.getTime()-hours.value*3600000)
  range.value = from.toLocaleString() + ' – ' + to.toLocaleString()
  const query = new URLSearchParams({ from: from.toISOString(), to: to.toISOString() })
  if (account.value) query.set('account',account.value)
  if (symbol.value) query.set('symbol',symbol.value.toUpperCase())
  try {
    results.value = await requestJson('GET', ADMIN_BASE + '/reports/' + report.value + '?' + query, {}) as Result
  } catch (e) {
    session.handleApiError(e)
    failed.value = true
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <section>
    <h1>{{ t('pages.liquidations') }}</h1>
    <Card>
      <form @submit.prevent="load">
        <fieldset :disabled="busy">
          <label>{{ cn ? '查询记录' : 'Report' }}
            <select v-model="report"><option
              v-for="(label, key) in choices"
              :key="key"
              :value="key"
            >{{ label }}</option></select>
          </label>
          <label>{{ cn ? '交易账户 ID' : 'Account ID' }}{{ requiresId ? ' *' : '' }}
            <input
              v-model.trim="account"
              inputmode="numeric"
              pattern="[1-9][0-9]*"
              :required="requiresId"
            >
          </label>
          <label>{{ cn ? '合约' : 'Instrument' }}
            <input
              v-model.trim="symbol"
              maxlength="16"
              pattern="[A-Za-z0-9_]+"
            >
          </label>
          <label>{{ cn ? '最近小时数' : 'Hours back' }}
            <input
              v-model.number="hours"
              type="number"
              min="1"
              required
            >
          </label>
          <Button type="submit">
            {{ busy ? '…' : cn ? '查询' : 'Search' }}
          </Button>
        </fieldset>
      </form>
      <p>{{ cn ? '历史投影，入库水位未知。金额以原子单位显示。组合保证金未启用。' : 'Historical projection. Ingestion watermark unknown. Monetary values in atoms. Portfolio margin unavailable.' }}</p>
      <p v-if="report === 'pnl'">
        {{ cn ? '按 UTC 日汇总区间内的成交。已实现盈亏和手续费分列，未计资金费和未实现盈亏。' : 'UTC days within the selected range. Realized PnL and fees shown separately. Excludes funding and unrealized PnL.' }}
      </p>
      <p
        v-if="failed"
        role="alert"
      >
        {{ cn ? '查询不可用，请检查服务连接和查询范围。' : 'Report unavailable. Check the connection and query range.' }}
      </p>
      <template v-if="results">
        <p>query-service · {{ range }} · {{ Intl.DateTimeFormat().resolvedOptions().timeZone }} · {{ cn ? '查询于' : 'Queried' }} {{ new Date(results.queried_at).toLocaleString() }}</p>
        <p v-if="results.truncated">
          {{ cn ? '仅显示最近 200 行，请缩小查询范围。' : 'Latest 200 rows only. Narrow the range.' }}
        </p>
        <Table
          v-if="rows.length"
          :columns="columns"
          :rows="rows"
          :caption="choices[report]"
          :row-tone="row => row.settlement === 'pending' ? 'bad' : undefined"
        />
        <p v-else>
          {{ cn ? '此范围内没有记录' : 'No records in this range' }}
        </p>
      </template>
    </Card>
  </section>
</template>

<style scoped>
fieldset { display: flex; flex-wrap: wrap; align-items: end; gap: 12px; padding: 0; border: 0; }
label { display: grid; gap: 6px; }
input, select { padding: 8px; color: inherit; background: transparent; border: 1px solid currentColor; border-radius: 6px; }
</style>
