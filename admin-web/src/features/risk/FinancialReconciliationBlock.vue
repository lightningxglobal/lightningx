<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { ApiError } from '../../api/client.ts'
import type { FinancialDifference, FinancialReconciliationAsset, FinancialReconciliationResponse } from '../../api/generated/adminApi.ts'
import { useApi } from '../../api/index.ts'
import { refreshConfig } from '../../app/env.ts'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { useDataSource } from '../../shared/refresh/dataSource.ts'
import { Button, StatusPill, type PillStatus } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { scaleOf } from '../instruments/listForm.ts'
import { rawToDecimal } from './riskModel.ts'

const { t, te } = useI18n()
const session = useSessionStore()
const cfg = refreshConfig()
const source = useDataSource<FinancialReconciliationResponse>({
  key: 'financial-reconciliation',
  fetch: (signal) => useApi().getFinancialReconciliation(signal),
  defaultIntervalMs: cfg.defaultMs,
  minIntervalMs: cfg.minMs,
  backoffMaxMs: cfg.backoffMaxMs,
  storageKey: 'admin-web.refresh.financial-reconciliation',
  onAuthFailed: (err) => session.handleApiError(err),
})
const overview = source.data
const latest = computed(() => overview.value?.latest ?? null)
const lastComplete = computed(() => overview.value?.last_complete ?? null)
const pills: Record<string, PillStatus> = {
  consistent: 'healthy', pass: 'healthy', difference: 'unhealthy', fail: 'unhealthy', confirmed: 'unhealthy',
  incomparable: 'stale', observed: 'neutral', unverified: 'not_wired',
}
type Report = NonNullable<FinancialReconciliationResponse['latest']>
const historical = ref<Report | null>(null)
const viewed = computed(() => historical.value ?? latest.value)
const selected = ref<Report | null>(null)
const rows = ref<FinancialDifference[]>([])
const next = ref<string>()
const group = ref('')
const account = ref('')
const asset = ref('')
const loading = ref(false)
const detailError = ref('')
let request: AbortController | undefined
let applied = { group: '', account: '', asset: '' }
onBeforeUnmount(() => request?.abort())

function status(value: string): string {
  const key = 'financialReconciliation.status.' + value
  return te(key) ? t(key) : value
}

function reason(value: string): string {
  const key = 'financialReconciliation.reason.' + value
  return te(key) ? t(key) : value
}

function utc(iso: string): string {
  return iso.replace('T', ' ').replace(/(\.\d+)?Z$/, ' UTC')
}

function amount(raw: string, row: FinancialReconciliationAsset): string {
  return row.scale === undefined ? raw : (rawToDecimal(raw, scaleOf(row.scale)) ?? raw)
}

async function load(append = false): Promise<void> {
  const id = selected.value?.id
  if (!id) return
  request?.abort()
  const controller = new AbortController()
  request = controller
  loading.value = true
  detailError.value = ''
  if (!append) {
    rows.value = []
    next.value = undefined
    applied = { group: group.value.trim(), account: account.value.trim(), asset: asset.value.trim() }
  }
  try {
    const page = await useApi().listFinancialReconciliationDifferences(id, {
      ...applied,
      cursor: append ? next.value : undefined,
    }, controller.signal)
    if (controller.signal.aborted) return
    if (page.report !== id) {
      detailError.value = 'expired'
      return
    }
    rows.value = append ? [...rows.value, ...page.rows] : page.rows
    next.value = page.next
  } catch (error) {
    if (controller.signal.aborted) return
    session.handleApiError(error)
    detailError.value = error instanceof ApiError && error.status === 404 ? 'expired' : 'readError'
  } finally {
    if (request === controller) loading.value = false
  }
}

function view(report: Report | null): void {
  historical.value = report
  request?.abort()
  selected.value = null
}

function select(report: Report): void {
  selected.value = report
  group.value = ''
  account.value = ''
  asset.value = ''
  void load()
}
</script>

<template>
  <section
    class="financial"
    data-testid="financial-reconciliation"
  >
    <header class="financial-head">
      <h2>{{ t('financialReconciliation.title') }}</h2>
      <Button
        :loading="source.refreshing.value"
        @click="source.refresh()"
      >
        {{ t('refresh.refreshNow') }}
      </Button>
    </header>
    <p
      v-if="source.lastError.value"
      role="alert"
    >
      {{ refreshErrorText(t, source.lastError.value) }}
    </p>
    <p
      v-if="overview"
      role="status"
    >
      {{ status(overview.status) }}
    </p>
    <div
      v-if="historical || (latest && lastComplete && lastComplete.id !== latest.id)"
      class="financial-status"
    >
      <span v-if="lastComplete && !historical">
        {{ t('financialReconciliation.lastComplete') }}
        <time :datetime="lastComplete.finished_at">{{ utc(lastComplete.finished_at) }}</time>
      </span>
      <Button
        v-if="!historical && lastComplete"
        data-testid="financial-view-complete"
        @click="view(lastComplete)"
      >
        {{ t('financialReconciliation.viewComplete') }}
      </Button>
      <Button
        v-else
        data-testid="financial-view-latest"
        @click="view(null)"
      >
        {{ t('financialReconciliation.viewLatest') }}
      </Button>
    </div>
    <p v-if="latest && historical">
      {{ t('financialReconciliation.latestStatus') }} · {{ status(latest.funds_status) }} · {{ status(latest.positions_status) }}
      <time :datetime="latest.finished_at">{{ utc(latest.finished_at) }}</time>
    </p>
    <article
      v-if="viewed"
      data-testid="financial-report"
    >
      <p>
        {{ t('financialReconciliation.sampleTime') }}
        <time :datetime="viewed.finished_at">{{ utc(viewed.finished_at) }}</time>
      </p>
      <p>{{ t('financialReconciliation.coverage', { funds: viewed.funds_checked_groups, positions: viewed.positions_checked_groups, total: viewed.groups.length }) }}</p>
      <div class="financial-status">
        <StatusPill
          :status="pills[viewed.funds_status] ?? 'neutral'"
          :label="t('financialReconciliation.funds') + ' · ' + status(viewed.funds_status)"
        />
        <StatusPill
          :status="pills[viewed.positions_status] ?? 'neutral'"
          :label="t('financialReconciliation.positions') + ' · ' + status(viewed.positions_status)"
        />
        <StatusPill
          :status="pills[viewed.positions_by_account_status] ?? 'neutral'"
          :label="t('financialReconciliation.accountPositions') + ' · ' + status(viewed.positions_by_account_status)"
        />
      </div>
      <p v-if="viewed.fund_totals_reason">
        {{ reason(viewed.fund_totals_reason) }}
      </p>
      <div
        v-if="viewed.fund_totals.length"
        class="financial-scroll"
      >
        <table>
          <caption>{{ t('financialReconciliation.fundTotals') }}</caption>
          <thead>
            <tr>
              <th>{{ t('financialReconciliation.asset') }}</th>
              <th>{{ t('financialReconciliation.accounts') }}</th>
              <th>{{ t('financialReconciliation.confirmed') }}</th>
              <th>{{ t('financialReconciliation.observed') }}</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="item in viewed.fund_totals"
              :key="item.asset"
            >
              <td>{{ item.code ?? item.asset }}</td>
              <td>{{ item.accounts }}</td>
              <td>{{ item.confirmed.rows }} · {{ amount(item.confirmed.net, item) }} / {{ amount(item.confirmed.absolute, item) }}</td>
              <td>{{ item.observed.rows }} · {{ amount(item.observed.net, item) }} / {{ amount(item.observed.absolute, item) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <div
        v-if="viewed.position_totals.length"
        class="financial-scroll"
      >
        <table>
          <caption>{{ t('financialReconciliation.positionTotals') }}</caption>
          <thead>
            <tr>
              <th>{{ t('financialReconciliation.instrument') }}</th>
              <th>{{ t('financialReconciliation.netUnits') }}</th>
              <th>{{ t('financialReconciliation.accounts') }}</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="item in viewed.position_totals"
              :key="item.instrument"
            >
              <td>{{ item.instrument }}</td><td>{{ item.net }}</td><td>{{ item.nonzero_accounts }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <details
        v-for="item in viewed.groups"
        :key="item.group"
        :data-testid="'financial-group-' + item.group"
      >
        <summary>
          {{ t('financialReconciliation.group') }} {{ item.group }} · {{ t('financialReconciliation.funds') }} {{ status(item.funds.status) }} ·
          {{ t('financialReconciliation.watermarks') }} {{ item.funds.baseline_seq ?? '—' }} / {{ item.funds.projection_seq ?? '—' }} ·
          {{ t('financialReconciliation.positionWatermark') }} {{ item.positions.group_seq ?? '—' }}
        </summary>
        <p v-if="item.funds.reason">
          {{ reason(item.funds.reason) }}
        </p>
        <p v-if="item.positions.reason">
          {{ reason(item.positions.reason) }}
        </p>
        <ul v-if="item.funds.checks?.length">
          <li
            v-for="check in item.funds.checks"
            :key="check.check"
          >
            {{ check.check }} · {{ status(check.status) }} · {{ reason(check.reason) }}
          </li>
        </ul>
        <ul v-if="item.funds.totals?.length">
          <li
            v-for="total in item.funds.totals"
            :key="total.asset"
          >
            {{ t('financialReconciliation.asset') }} {{ total.code ?? total.asset }} · {{ t('financialReconciliation.confirmed') }}
            {{ total.confirmed.rows }} · {{ amount(total.confirmed.net, total) }} / {{ amount(total.confirmed.absolute, total) }} · {{ t('financialReconciliation.observed') }}
            {{ total.observed.rows }} · {{ amount(total.observed.net, total) }} / {{ amount(total.observed.absolute, total) }}
            <span v-if="total.scale === undefined">{{ t('financialReconciliation.rawUnits') }}</span>
          </li>
        </ul>
        <ul v-if="item.positions.instruments?.length">
          <li
            v-for="position in item.positions.instruments"
            :key="position.instrument"
          >
            {{ t('financialReconciliation.instrument') }} {{ position.instrument }} · {{ t('financialReconciliation.netUnits') }} {{ position.net }}
          </li>
        </ul>
      </details>
      <p v-if="viewed.retained_differences !== viewed.total_differences">
        {{ t('financialReconciliation.truncated', { retained: viewed.retained_differences, total: viewed.total_differences }) }}
      </p>
      <Button
        data-testid="financial-open-differences"
        @click="select(viewed)"
      >
        {{ t('financialReconciliation.openDifferences', { count: viewed.total_differences }) }}
      </Button>
    </article>

    <article
      v-if="selected"
      data-testid="financial-differences"
    >
      <h3>{{ t('financialReconciliation.differences') }}</h3>
      <p>
        {{ t('financialReconciliation.sampleTime') }} <time :datetime="selected.finished_at">{{ utc(selected.finished_at) }}</time>
      </p>
      <form
        class="financial-status"
        @submit.prevent="load()"
      >
        <label>{{ t('financialReconciliation.group') }} <input
          v-model="group"
          inputmode="numeric"
        ></label>
        <label>{{ t('financialReconciliation.account') }} <input
          v-model="account"
          inputmode="numeric"
        ></label>
        <label>{{ t('financialReconciliation.asset') }} <input
          v-model="asset"
          inputmode="numeric"
        ></label>
        <Button
          type="submit"
          :loading="loading"
        >
          {{ t('financialReconciliation.filter') }}
        </Button>
      </form>
      <p
        v-if="detailError"
        role="alert"
      >
        {{ t('financialReconciliation.' + detailError) }}
      </p>
      <p v-else-if="!loading && rows.length === 0">
        {{ t('financialReconciliation.empty') }}
      </p>
      <div
        v-if="rows.length"
        class="financial-scroll"
      >
        <table>
          <caption>{{ t('financialReconciliation.rawUnits') }}</caption>
          <thead>
            <tr>
              <th>{{ t('financialReconciliation.group') }}</th>
              <th>{{ t('financialReconciliation.check') }}</th>
              <th>{{ t('financialReconciliation.account') }}</th>
              <th>{{ t('financialReconciliation.asset') }}</th>
              <th>{{ t('financialReconciliation.bucket') }}</th>
              <th>{{ t('financialReconciliation.baseline') }}</th>
              <th>{{ t('financialReconciliation.projection') }}</th>
              <th>{{ t('financialReconciliation.delta') }}</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="(row, index) in rows"
              :key="index"
            >
              <td>{{ row.group }}</td><td>{{ row.check }}</td><td>{{ row.account || '—' }}</td><td>{{ row.asset }}</td>
              <td>{{ row.account ? row.bucket : '—' }}</td><td>{{ row.baseline }}</td><td>{{ row.projection }}</td>
              <td>{{ row.delta }} · {{ status(row.status) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <Button
        v-if="next && !detailError"
        data-testid="financial-more"
        :loading="loading"
        @click="load(true)"
      >
        {{ t('financialReconciliation.more') }}
      </Button>
    </article>
  </section>
</template>

<style scoped>
.financial { display: grid; gap: var(--sp-4); padding: var(--sp-5); }
.financial-head, .financial-status { display: flex; flex-wrap: wrap; align-items: center; gap: var(--sp-3); }
.financial-head { justify-content: space-between; }
article { display: grid; gap: var(--sp-3); }
.financial-scroll { overflow-x: auto; }
table { width: 100%; border-collapse: collapse; font-variant-numeric: tabular-nums; }
caption, th, td { padding: var(--sp-2); text-align: start; }
caption { font-weight: 600; }
summary { cursor: pointer; }
input { max-width: 9rem; }
</style>
