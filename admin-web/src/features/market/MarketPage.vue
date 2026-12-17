<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Button, Card, EmptyState, Input, Skeleton, StatusPill, type PillStatus, type TableColumn, Table } from '../../shared/ui/index.ts'
import { formatDecimal, groupDigits, signOf, trimFrac } from '../overview/decimal.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import MarketPager from './MarketPager.vue'
import { buildMarketRows, filterRows, indexOpenInterest, paginate, sortRows, summarizeRows, type MarketRow, type OiEntry, type OiGroupLine, type SortKey } from './marketModel.ts'
import { DEFAULT_STATE, parseTableState, toQuery, type TableState } from './urlState.ts'
import { marketProblem, useInstrumentsSource, useOpenInterestSource, useTickerSource } from './useMarketSources.ts'

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const ticker = useTickerSource()
const instruments = useInstrumentsSource()
const risk = useStateSource()
const oiSource = useOpenInterestSource()

// ---- 表格状态 ＝ URL 查询参数（刷新页面保持，参数非法回退默认）----
const targetSymbol = computed(() => typeof route.params['symbol'] === 'string' ? route.params['symbol'] : '')
const st = computed(() => parseTableState(targetSymbol.value ? { ...route.query, q: targetSymbol.value } : route.query))
function update(patch: Partial<TableState>) {
  void router.replace({ path: targetSymbol.value && patch.q !== undefined && patch.q !== targetSymbol.value ? '/market' : route.path, query: toQuery({ ...st.value, ...patch }, route.query) })
}

const qInput = ref(st.value.q)
watch(
  () => st.value.q,
  (q) => {
    if (q !== qInput.value) qInput.value = q
  },
)
function onSearch(v: string) {
  qInput.value = v
  if (v !== st.value.q) update({ q: v, page: DEFAULT_STATE.page }) // 搜索变化回第 1 页
}
function onSort(key: string) {
  const k = key as SortKey
  const dir = k === st.value.sort ? (st.value.dir === 'asc' ? 'desc' : 'asc') : k === 'symbol' || k === 'quote' || k === 'state' ? 'asc' : 'desc'
  update({ sort: k, dir, page: DEFAULT_STATE.page }) // 排序变化回第 1 页
}
function onSize(size: number) {
  update({ size, page: DEFAULT_STATE.page })
}

// ---- 数据 ----
const tickers = ticker.data
const insts = instruments.data
const rows = computed<MarketRow[]>(() => (tickers.value ? buildMarketRows(tickers.value, insts.value, risk.lastError.value === null ? risk.data.value : null) : []))
const summary = computed(() => summarizeRows(rows.value))
const shown = computed(() => sortRows(targetSymbol.value ? rows.value.filter(row => row.symbol === targetSymbol.value) : filterRows(rows.value, st.value.q), st.value.sort, st.value.dir))
const paged = computed(() => paginate(shown.value, st.value.page, st.value.size))
// 刷新后当前页超出范围：回到最后一页（URL 也改过去）。数据还没到时不改，免得深链接的页码被冲掉。
watch(
  () => [tickers.value !== null, paged.value.page, st.value.page] as const,
  ([has, eff, want]) => {
    if (has && eff !== want) update({ page: eff })
  },
  { immediate: true },
)

const problem = computed(() => marketProblem(ticker.lastError.value))
const reason = computed(() => {
  const e = ticker.lastError.value
  if (!e) return ''
  if (problem.value === 'not_deployed') return t('market.notDeployedReason')
  if (problem.value === 'rate_limited') return t('market.rateLimitedReason')
  if (problem.value === 'gateway_unavailable') return t('market.gatewayUnavailableReason')
  return refreshErrorText(t, e)
})
const stale = computed(() => tickers.value !== null && ticker.lastError.value !== null)
const showSkeleton = computed(() => tickers.value === null && ticker.lastError.value === null)
const showError = computed(() => tickers.value === null && ticker.lastError.value !== null)
const noInstruments = computed(() => insts.value === null && instruments.lastError.value !== null)

// ---- 持仓量（管理接口，与行情各自刷新；具名状态不是错误）----
type OiView = 'loading' | 'error' | 'named' | 'ok'
const oi = oiSource.data
const oiView = computed<OiView>(() => {
  const d = oi.value
  if (d === null) return oiSource.lastError.value === null ? 'loading' : 'error'
  return d.status === 'ok' ? 'ok' : 'named'
})
const oiIndex = computed(() => (oi.value !== null && oi.value.status === 'ok' ? indexOpenInterest(oi.value) : new Map<string, OiEntry>()))
const oiStale = computed(() => oi.value !== null && oiSource.lastError.value !== null)
const OI_STATUSES = ['not_supported', 'unavailable', 'unauthorized', 'unknown', 'not_configured', 'ok']
const oiStatusText = (st: string) => (OI_STATUSES.includes(st) ? t(`market.oi.status.${st}`) : t('market.oi.status.unknown'))
const oiReason = computed(() => {
  if (oiView.value === 'named') return oiStatusText(oi.value?.status ?? 'unknown')
  const e = oiSource.lastError.value
  return e ? refreshErrorText(t, e) : ''
})
const oiSummary = computed(() => {
  switch (oiView.value) {
    case 'ok':
      return t('market.oi.summaryValue', { n: oiIndex.value.size })
    case 'loading':
      return t('market.oi.loading')
    default:
      return oiView.value === 'named' && oi.value?.status === 'not_supported' ? oiReason.value : t('market.oi.error', { reason: oiReason.value })
  }
})
const oiAsOf = computed(() => oi.value?.as_of ?? null)
// 合约号在持仓量里有、但合约表里没有对应交易对的个数（不在表里显示，只在汇总里提示）。
const oiUnmapped = computed(() => {
  const mapped = new Set(rows.value.map((r) => r.instrumentId).filter((x): x is string => x !== null))
  let n = 0
  for (const id of oiIndex.value.keys()) if (!mapped.has(id)) n += 1
  return n
})
const expanded = ref(new Set<string>())
function toggleDetail(symbol: string) {
  const next = new Set(expanded.value)
  if (!next.delete(symbol)) next.add(symbol)
  expanded.value = next
}
function oiMeta(l: OiGroupLine): string {
  const parts = [t('market.oi.detailScale', { scale: l.scale }), t('market.oi.detailAccounts', { n: l.accounts })]
  if (l.asOf) parts.push(t('market.oi.detailAsOf', { at: l.asOf }))
  return parts.join(' · ')
}
function oiEntry(r: MarketRow): OiEntry | null {
  return r.instrumentId === null ? null : (oiIndex.value.get(r.instrumentId) ?? null)
}

// ---- 展示 ----
const columns = computed<TableColumn[]>(() => [
  { key: 'symbol', label: t('market.columns.symbol'), sortable: true },
  { key: 'quote', label: t('market.columns.quote'), sortable: true },
  { key: 'last', label: t('market.columns.last'), numeric: true, sortable: true },
  { key: 'change_pct', label: t('market.columns.change_pct'), numeric: true, sortable: true },
  { key: 'volume', label: t('market.columns.volume'), numeric: true, sortable: true },
  { key: 'quote_volume', label: t('market.columns.quote_volume'), numeric: true, sortable: true },
  { key: 'trade_count', label: t('market.columns.trade_count'), numeric: true, sortable: true },
  { key: 'oi', label: t('market.columns.oi'), numeric: true },
  { key: 'bid_price', label: t('market.columns.bid_price'), numeric: true, sortable: true },
  { key: 'state', label: t('market.columns.state'), sortable: true },
])
const sortLabel = (c: TableColumn) =>
  `${t('market.sortBy', { column: c.label })}${c.key === st.value.sort ? `（${st.value.dir === 'asc' ? t('market.sortAsc') : t('market.sortDesc')}）` : ''}`
const tableRows = computed(() => paged.value.items)
const rowTone = (r: Record<string, unknown>) => ((r as MarketRow).available ? undefined : 'muted')
const asRow = (r: Record<string, unknown>) => r as MarketRow

const dash = computed(() => t('market.dash'))
const fmt = (v: string | null, scale: number | null) => (v === null ? dash.value : (formatDecimal(v, scale) ?? dash.value))
const count = (v: string | null) => (v === null ? dash.value : (groupDigits(v) ?? dash.value))
function change(r: MarketRow): { text: string; icon: string; tone: 'up' | 'down' | 'flat'; label: string } | null {
  const v = r.changePct
  const sg = v === null ? null : signOf(v)
  const body = v === null ? null : trimFrac(v, 2)
  if (sg === null || body === null) return null
  if (sg > 0) return { text: `+${body}%`, icon: '▲', tone: 'up', label: t('market.up') }
  if (sg < 0) return { text: `${body}%`, icon: '▼', tone: 'down', label: t('market.down') }
  return { text: `${body}%`, icon: '■', tone: 'flat', label: t('market.flat') }
}
function bidAsk(r: MarketRow): string {
  if (!r.available) return dash.value
  return `${fmt(r.bidPrice, r.priceScale)} / ${fmt(r.askPrice, r.priceScale)}`
}
const PILL: Record<string, PillStatus> = { TRADING: 'healthy', CLOSE_ONLY: 'unreachable', HALTED: 'unhealthy', MIXED: 'unreachable', NOT_LISTED: 'not_wired' }
const pill = (state: string): PillStatus => PILL[state] ?? 'neutral'
const stateLabel = (state: string) => (state in PILL ? t(`market.states.${state}`) : t('market.states.unknown'))
function quoteTotalText(total: string | null, scale: number | null): string {
  return total === null ? dash.value : (formatDecimal(total, scale) ?? dash.value)
}
</script>

<template>
  <div
    class="page"
    data-testid="market-page"
  >
    <div class="head">
      <div>
        <h1 class="h1">
          {{ t('pages.marketStats') }}
          <span
            class="approx"
            data-testid="market-approx"
          >{{ t('market.approx') }}</span>
        </h1>
        <p class="sub">
          {{ t('market.subtitle') }}
        </p>
      </div>
      <RefreshControl
        :source="ticker"
        :reason="reason"
      />
    </div>

    <Banner
      v-if="noInstruments"
      variant="warn"
      data-testid="no-instruments"
    >
      {{ t('market.noInstrumentsNotice') }}
    </Banner>

    <div
      v-if="showSkeleton"
      data-testid="market-loading"
    >
      <Skeleton
        :lines="6"
        height="40px"
        :label="t('market.loadingLabel')"
      />
    </div>

    <Card
      v-else-if="showError"
      data-testid="market-error"
      :data-problem="problem ?? undefined"
    >
      <EmptyState
        :title="problem === 'not_deployed' ? t('market.notDeployedTitle') : problem === 'rate_limited' ? t('market.rateLimitedTitle') : t('market.errorTitle')"
        :description="problem === 'not_deployed' ? t('market.notDeployedBody') : problem === 'rate_limited' ? t('market.rateLimitedBody') : reason"
      >
        <template #actions>
          <Button
            variant="primary"
            @click="ticker.refresh()"
          >
            {{ t('market.retry') }}
          </Button>
        </template>
      </EmptyState>
    </Card>

    <div
      v-else
      class="body"
      :class="{ stale }"
      :data-stale="stale ? 'true' : 'false'"
      data-testid="market-content"
    >
      <p
        v-if="stale"
        class="stale-note"
        data-testid="stale-note"
      >
        {{ t('market.staleNote') }}
      </p>
      <div
        class="inner"
        :aria-hidden="stale ? 'true' : undefined"
        :inert="stale ? true : undefined"
        data-testid="market-inner"
      >
        <Card
          v-if="rows.length > 0"
          pad="lg"
          class="summary"
          data-testid="market-summary"
        >
          <div class="sum-grid">
            <div
              v-for="q in summary.byQuote"
              :key="q.quote"
              class="sum-item"
              :data-testid="`sum-quote-${q.quote}`"
            >
              <div class="lab">
                {{ t('market.summaryQuoteVolume', { quote: q.quote }) }}
              </div>
              <div class="val">
                {{ quoteTotalText(q.total, q.scale) }}
              </div>
            </div>
            <div
              class="sum-item"
              data-testid="sum-trades"
            >
              <div class="lab">
                {{ t('market.summaryTradeCount') }}
              </div>
              <div class="val">
                {{ count(summary.tradeCount) }}
              </div>
            </div>
            <div
              class="sum-item"
              data-testid="sum-oi"
              :data-oi-view="oiView"
            >
              <div class="lab">
                {{ t('market.oi.label') }}
              </div>
              <div
                class="val oi-sum"
                data-testid="oi-summary"
              >
                {{ oiSummary }}
              </div>
              <div class="oi-badges">
                <span
                  v-if="oiView === 'ok' && oi?.partial"
                  class="badge warn"
                  data-testid="oi-partial"
                >{{ t('market.oi.partial') }}</span>
                <span
                  v-if="oiAsOf !== null"
                  class="oi-asof"
                  data-testid="oi-asof"
                >{{ t('market.oi.asOf', { at: oiAsOf }) }}</span>
                <Button
                  v-if="oiView === 'error' || oiStale"
                  data-testid="oi-retry"
                  @click="oiSource.refresh()"
                >
                  {{ t('market.oi.retry') }}
                </Button>
              </div>
            </div>
            <div
              class="sum-item"
              data-testid="sum-active"
            >
              <div
                class="lab"
                :title="t('market.summaryActiveHint')"
              >
                {{ t('market.summaryActive') }}
              </div>
              <div class="val">
                {{ t('market.summaryActiveValue', { active: summary.active, total: summary.total }) }}
              </div>
            </div>
          </div>
          <p class="note">
            {{ t('market.summaryNote') }}
            <span
              v-if="summary.noQuote > 0"
              data-testid="sum-noquote"
            >{{ t('market.summaryUnknownQuote', { n: summary.noQuote }) }}</span>
          </p>
          <ul
            v-if="oi !== null && oi.groups.length > 0"
            class="oi-groups"
            :aria-label="t('market.oi.groupsTitle')"
            data-testid="oi-groups"
          >
            <li
              v-for="g in oi.groups"
              :key="g.group"
              :data-testid="`oi-group-${g.group}`"
              :data-status="g.status"
            >
              {{ t('market.oi.groupLine', { group: g.group, status: oiStatusText(g.status) }) }}{{ g.follower ? ` · ${t('market.oi.detailFollower')}` : '' }}
            </li>
          </ul>
          <p
            v-if="oiStale"
            class="note"
            data-testid="oi-stale"
          >
            {{ t('market.oi.stale') }}
          </p>
          <p class="note">
            {{ t('market.oi.note') }}
            <span
              v-if="oiUnmapped > 0"
              data-testid="oi-unmapped"
            >{{ t('market.oi.unmapped', { n: oiUnmapped }) }}</span>
          </p>
        </Card>

        <Card pad="none">
          <div class="toolbar">
            <Input
              :model-value="qInput"
              type="search"
              :label="t('market.searchLabel')"
              :placeholder="t('market.searchPlaceholder')"
              autocomplete="off"
              data-testid="market-search"
              @update:model-value="onSearch"
            />
          </div>

          <EmptyState
            v-if="rows.length === 0"
            :title="t('market.emptyTitle')"
            :description="t('market.emptyBody')"
            data-testid="market-empty"
          />
          <template v-else>
            <div class="scroll">
              <Table
                :columns="columns"
                :rows="tableRows"
                row-key="symbol"
                :row-tone="rowTone"
                :sort-key="st.sort"
                :sort-dir="st.dir"
                :sort-label="sortLabel"
                data-testid="market-table"
                @sort="onSort"
              >
                <template #cell-symbol="{ row }">
                  <RouterLink class="sym" :to="{ name: 'entity-symbol', params: { symbol: asRow(row).symbol } }">
                    {{ asRow(row).symbol }}
                  </RouterLink>
                  <span
                    v-if="!asRow(row).available"
                    class="nodata"
                    data-testid="row-nodata"
                  >{{ t('market.noData') }}</span>
                </template>
                <template #cell-quote="{ row }">
                  {{ asRow(row).quote ?? dash }}
                </template>
                <template #cell-last="{ row }">
                  {{ fmt(asRow(row).last, asRow(row).priceScale) }}
                </template>
                <template #cell-change_pct="{ row }">
                  <template v-if="change(asRow(row))">
                    <span
                      class="chg"
                      :class="`chg-${change(asRow(row))?.tone}`"
                      :data-tone="change(asRow(row))?.tone"
                    >
                      <span aria-hidden="true">{{ change(asRow(row))?.icon }}</span>
                      <span class="sr">{{ change(asRow(row))?.label }}</span>
                      {{ change(asRow(row))?.text }}
                    </span>
                  </template>
                  <template v-else>
                    {{ dash }}
                  </template>
                </template>
                <template #cell-volume="{ row }">
                  {{ fmt(asRow(row).volume, asRow(row).qtyScale) }}
                </template>
                <template #cell-quote_volume="{ row }">
                  {{ fmt(asRow(row).quoteVolume, asRow(row).quoteScale) }}
                </template>
                <template #cell-trade_count="{ row }">
                  {{ count(asRow(row).tradeCount) }}
                </template>
                <template #cell-oi="{ row }">
                  <template v-if="oiView === 'ok' && oiEntry(asRow(row))">
                    <span
                      v-if="oiEntry(asRow(row))?.mismatch"
                      class="oi-mismatch"
                      data-testid="oi-mismatch"
                    >{{ t('market.oi.mismatch') }}</span>
                    <span
                      v-else
                      class="oi-val"
                      data-testid="oi-value"
                    >{{ oiEntry(asRow(row))?.long }} / {{ oiEntry(asRow(row))?.short }}</span>
                    <button
                      type="button"
                      class="oi-toggle"
                      :aria-expanded="expanded.has(asRow(row).symbol)"
                      :data-testid="`oi-toggle-${asRow(row).symbol}`"
                      @click="toggleDetail(asRow(row).symbol)"
                    >
                      {{ expanded.has(asRow(row).symbol) ? t('market.oi.hide') : t('market.oi.show') }}
                    </button>
                    <ul
                      v-if="expanded.has(asRow(row).symbol)"
                      class="oi-detail"
                      :data-testid="`oi-detail-${asRow(row).symbol}`"
                    >
                      <li
                        v-for="l in oiEntry(asRow(row))?.lines ?? []"
                        :key="l.group"
                        :data-testid="`oi-line-${l.group}`"
                      >
                        <span class="oi-g">{{ t('market.oi.detailGroup', { group: l.group }) }}</span>
                        <span class="oi-val">{{ t('market.oi.long') }} {{ l.long }} / {{ t('market.oi.short') }} {{ l.short }}</span>
                        <span class="oi-meta">
                          {{ oiMeta(l) }}
                          <b
                            v-if="l.follower"
                            class="oi-follower"
                          >{{ t('market.oi.detailFollower') }}</b>
                        </span>
                      </li>
                      <li v-if="(oiEntry(asRow(row))?.lines.length ?? 0) === 0">
                        {{ t('market.oi.detailNone') }}
                      </li>
                    </ul>
                  </template>
                  <template v-else>
                    {{ dash }}
                  </template>
                </template>
                <template #cell-bid_price="{ row }">
                  {{ bidAsk(asRow(row)) }}
                </template>
                <template #cell-state="{ row }">
                  <StatusPill
                    v-if="asRow(row).state !== null"
                    :status="pill(asRow(row).state as string)"
                    :label="stateLabel(asRow(row).state as string)"
                  />
                  <template v-else>
                    {{ dash }}
                  </template>
                </template>
                <template #empty>
                  <EmptyState
                    :title="t('market.emptySearchTitle')"
                    :description="t('market.emptySearchBody')"
                    data-testid="market-empty-search"
                  >
                    <template #actions>
                      <Button @click="onSearch('')">
                        {{ t('market.clearSearch') }}
                      </Button>
                    </template>
                  </EmptyState>
                </template>
              </Table>
            </div>
            <MarketPager
              :paged="paged"
              :size="st.size"
              @page="(p: number) => update({ page: p })"
              @size="onSize"
            />
          </template>
        </Card>
      </div>
    </div>
  </div>
</template>

<style scoped>
.page {
  display: flex;
  flex-direction: column;
  gap: var(--sp-6);
}
.head {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  justify-content: space-between;
  gap: var(--sp-4);
}
.h1 {
  margin: 0;
  font-size: var(--fs-page);
  line-height: var(--lh-page);
  font-weight: var(--fw-semibold);
  letter-spacing: -0.01em;
}
.approx {
  margin-left: var(--sp-2);
  padding: 2px 8px;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  font-weight: var(--fw-medium);
  color: var(--text-2);
  background: var(--surface-2);
  border-radius: var(--radius-pill);
  vertical-align: middle;
}
.sub {
  margin: 2px 0 0;
  color: var(--text-2);
}
.body,
.inner {
  display: flex;
  flex-direction: column;
  gap: var(--sp-4);
}
.stale .inner {
  opacity: 0.55;
  filter: grayscale(1);
}
.stale-note {
  margin: 0;
  color: var(--muted);
}
.sum-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
  gap: var(--sp-4) var(--sp-6);
}
.lab {
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--muted);
}
.val {
  font-size: var(--fs-metric);
  line-height: var(--lh-metric);
  font-weight: var(--fw-semibold);
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.note {
  margin: var(--sp-3) 0 0;
  font-size: var(--fs-caption);
  color: var(--muted);
}
.toolbar {
  padding: var(--sp-4);
  max-width: 360px;
}
/* 表头吸顶：表格容器有高度上限，th 在容器里 sticky。 */
.scroll {
  max-height: 68vh;
  overflow: auto;
}
.sym {
  font-family: var(--font-mono);
  font-weight: var(--fw-medium);
}
.nodata {
  margin-left: var(--sp-2);
  padding: 1px 8px;
  font-size: var(--fs-caption);
  color: var(--idle);
  background: var(--idle-bg);
  border-radius: var(--radius-pill);
}
.chg {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-variant-numeric: tabular-nums;
}
.chg-up {
  color: var(--ok);
}
.chg-down {
  color: var(--bad);
}
.oi-sum {
  font-size: var(--fs-body, 14px);
  line-height: 22px;
}
.oi-badges {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--sp-2);
  margin-top: var(--sp-2);
}
.badge {
  padding: 2px 8px;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  font-weight: var(--fw-medium);
  border-radius: var(--radius-pill);
}
.badge.warn {
  color: var(--text);
  background: var(--surface-2);
  border: 1px solid var(--muted);
}
.oi-asof,
.oi-meta {
  font-size: var(--fs-caption);
  color: var(--muted);
}
.oi-groups {
  margin: var(--sp-3) 0 0;
  padding-left: var(--sp-5, 20px);
  font-size: var(--fs-caption);
  color: var(--muted);
}
/* 大数不在数字中间折行：整段 nowrap，放不下时由表格容器横向滚动。 */
.oi-val,
.oi-mismatch {
  white-space: nowrap;
  font-variant-numeric: tabular-nums;
}
.oi-toggle {
  margin-left: var(--sp-2);
  padding: 0;
  font: inherit;
  font-size: var(--fs-caption);
  color: var(--link, inherit);
  text-decoration: underline;
  background: none;
  border: 0;
  cursor: pointer;
}
.oi-detail {
  margin: var(--sp-2) 0 0;
  padding: 0;
  list-style: none;
  text-align: left;
}
.oi-detail li {
  display: flex;
  flex-direction: column;
  padding: 2px 0;
}
.oi-g {
  font-weight: var(--fw-medium);
}
.oi-follower {
  font-weight: var(--fw-medium);
}
.sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
@media (max-width: 640px) {
  .scroll {
    max-height: none;
  }
}
</style>
