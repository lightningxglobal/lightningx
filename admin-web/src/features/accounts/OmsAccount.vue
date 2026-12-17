<script setup lang="ts">
import { ref, computed, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { Button, Card } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'

interface Response {
  group: string
  account: string
  as_of: string
  source: string
  trading?: Record<string, string | boolean>
  positions?: Record<string, string>[]
  items?: Record<string, string>[]
}
const { locale } = useI18n()
const cn = computed(() => locale.value.startsWith('zh'))
const session = useSessionStore()
const id = ref('')
const view = ref<Response>()
const busy = ref(false)
const failed = ref(false)
const fields = computed(() => view.value?.items
  ? ['transfer_id', 'direction', 'amount', 'status', 'reject_reason', 'created_at', 'finished_at']
  : ['instrument', 'margin_mode', 'qty', 'entry_price', 'mark_price', 'unrealized_pnl', 'used_margin', 'maintenance_margin', 'leverage'])
watch(id, () => { view.value = undefined; failed.value = false })
async function load(path: 'live' | 'transfers') {
  if (busy.value || !/^[1-9]\d*$/.test(id.value)) return
  busy.value = true
  view.value = undefined
  failed.value = false
  try {
    view.value = await requestJson('GET', ADMIN_BASE + '/accounts/' + id.value + '/' + path, {}, undefined) as Response
  } catch (e) {
    failed.value = true
    session.handleApiError(e)
  } finally { busy.value = false }
}
</script>

<template>
  <Card :title="cn ? 'OMS 实时交易账户与划转流水' : 'OMS live trading account and transfer ledger'">
    <label>{{ cn ? '交易账户 ID' : 'Trading account ID' }}
      <input
        v-model.trim="id"
        inputmode="numeric"
        :disabled="busy"
        data-testid="oms-account-id"
      >
    </label>
    <Button
      :disabled="busy || !id"
      @click="load('live')"
    >
      {{ cn ? '实时资金与持仓' : 'Live balance and positions' }}
    </Button>
    <Button
      :disabled="busy || !id"
      @click="load('transfers')"
    >
      {{ cn ? '最近 50 笔划转' : 'Last 50 transfers' }}
    </Button>
    <p
      v-if="failed"
      role="alert"
    >
      {{ cn ? '无法读取该账户所属的 OMS，请核对账户和分片配置。' : 'Account unavailable. Check account and OMS shard configuration.' }}
    </p>
    <template v-if="view">
      <p>{{ view.source }} · {{ view.group }} · {{ view.account }} · {{ view.as_of }}</p>
      <p
        v-if="view.trading?.['mark_available'] === false"
        role="alert"
      >
        {{ cn ? '缺少标记价，权益估值不完整' : 'Missing mark price. Equity valuation incomplete.' }}
      </p>
      <dl v-if="view.trading">
        <div
          v-for="(value, key) in view.trading"
          :key="key"
        >
          <dt>{{ key }}</dt>
          <dd>{{ value ?? '—' }}</dd>
        </div>
      </dl>
      <div class="records">
        <table>
          <thead>
            <tr>
              <th
                v-for="k in fields"
                :key="k"
              >
                {{ k }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="(row, n) in view.items ?? view.positions"
              :key="n"
            >
              <td
                v-for="k in fields"
                :key="k"
              >
                {{ row[k] || '—' }}
              </td>
            </tr>
          </tbody>
        </table>
        <p v-if="!(view.items ?? view.positions)?.length">
          {{ cn ? '无记录' : 'No records' }}
        </p>
      </div>
    </template>
  </Card>
</template>

<style scoped>
dl { display: flex; flex-wrap: wrap; gap: 16px; }
dd { margin: 0; font-variant-numeric: tabular-nums; }
.records { overflow: auto; }
th, td { text-align: left; padding: 8px; border-bottom: 1px solid var(--border-strong); }
input { color: var(--text); padding: 8px; border: 1px solid var(--border-strong); background: var(--surface); border-radius: 6px; }
</style>
