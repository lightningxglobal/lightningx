<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Button, Card, EmptyState, Input, Skeleton, StatusPill, type PillStatus } from '../../shared/ui/index.ts'
import { formatDecimal, groupDigits, signOf, trimFrac } from '../overview/decimal.ts'
import MarketPager from '../market/MarketPager.vue'
import { DEFAULT_PAGE_SIZE, paginate } from '../market/marketModel.ts'
import { marketProblem, useInstrumentsSource, useTickerSource } from '../market/useMarketSources.ts'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { writeExtraCheck } from '../danger/writeExtra.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import { useSessionStore } from '../../stores/session.ts'
import PushStatusCard from './PushStatusCard.vue'
import AssetCatalogCard from './AssetCatalogCard.vue'
import CatalogCard from './CatalogCard.vue'
import CatalogResult from './CatalogResult.vue'
import DelistFields from './DelistFields.vue'
import ListFields from './ListFields.vue'
import BootstrapFields from './BootstrapFields.vue'
import { bootstrapTemplateText } from './bootstrapForm.ts'
import RegisterAssetFields from './RegisterAssetFields.vue'
import RegisterInstrumentFields from './RegisterInstrumentFields.vue'
import UpdateFields from './UpdateFields.vue'
import RiskEditFields from './RiskEditFields.vue'
import { riskEditPayload, riskEditable } from './riskEdit.ts'
import { buildInstrumentRows, searchInstruments, type InstrumentRow } from './instrumentModel.ts'
import { emptyListPayload, scaleOf } from './listForm.ts'
import { listPayload, parseRisk, scaleOfPayload, type RiskSource } from './riskForm.ts'
import { haltView, type HaltView } from '../danger/haltView.ts'
import { currentOf, updatableState, updatePayload } from './updateForm.ts'
import CatalogEditor from './CatalogEditor.vue'
import type { Snapshot } from './rustCatalog.ts'
import { parseItems } from './catalogModel.ts'
import { safeText } from './pushModel.ts'
import { useCatalog } from './useCatalog.ts'
import { useApi } from '../../api/index.ts'

// 合约目录：公共合约表＋ticker（只读），加合约目录服务的 release 视图与登记／上币／下币（功能项 instrument.manage 写档才有按钮；docs/specs/admin-web.md §5.2）。
// 先登记、后上币：登记只写合约参数、不开放交易；上币是单独的一步。两者都只发布一个新 release，不等于生效：采用需要风控侧的定序指令（缺口），结果里「已发布」与「采用状态」分开呈现。
// 已上币且公共合约表里有它的行，另有「暂停交易／继续交易」（trade.stop／trade.resume 写档）：走交易控制的按合约范围接口，不是子系统进程暂停。
const { t } = useI18n()
const instruments = useInstrumentsSource()
const ticker = useTickerSource()
const state = useStateSource()
const catalog = useCatalog(() => useApi().getInstrumentCatalog())
const live = computed(() => catalog.data.value as { source?: string; catalog?: Snapshot; writable?: boolean } | null)
const legacyActions = computed(() => live.value?.source !== 'lightning-data' && !catalog.failed.value && !catalog.loading.value)
const assets = useCatalog(() => useApi().getInstrumentAssets())
const assetCodes = computed(() => {
  const view = assets.data.value
  return !assets.failed.value && view?.status === 'ok' ? (view.items ?? []).map((asset) => asset.code) : []
})
// 登记表单里「撮合实例」的候选：目录里已有归属行的实例（后端另要求该实例在创世里至少拥有一个合约，不是则拒绝）
const knownInstances = computed(() => [...new Set(parseItems(catalog.data.value?.items).flatMap((i) => (i.matcherInstance === undefined ? [] : [i.matcherInstance])))].sort((a, b) => a - b))
const session = useSessionStore()
// 资产和推送状态读口都需要 state.read。
const canReadState = computed(() => session.has('state.read'))
const manage = useFeatureTier('instrument.manage')
const canRegisterAsset = computed(() => manage.canWrite.value && session.has('instrument.asset.register'))
const canResendMatcher = computed(() => manage.canWrite.value && session.has('instrument.list'))
const stop = useFeatureTier('trade.stop')
const resume = useFeatureTier('trade.resume')
const action = useDangerousAction({ extraCheck: (id, f) => writeExtraCheck(id, f, [], assetCodes.value) })
const control = useDangerousAction()
const publicStates = computed(() => (instruments.data.value ? new Map(instruments.data.value.map((i) => [i.symbol, i.trading_state])) : null))
const publicIds = computed(() => (instruments.data.value ? new Map(instruments.data.value.flatMap((i) => (i.instrument ? [[i.symbol, String(i.instrument)] as [string, string]] : []))) : null))
// 任一组整个平台暂停时，按合约的继续／暂停按钮没有意义：行上不下判断（整个平台的恢复在交易控制页）。
const platformHalted = computed(() => state.data.value?.groups.some((g) => g.trading_halt?.platform === true) ?? false)
// 「实时交易状态」列用：不因平台暂停而置空（haltView 自己处理 platform，逐组判断，与对话框下拉一致）。
const liveViews = computed(() => (publicIds.value ? new Map([...publicIds.value].map(([sym, id]) => [sym, haltView(state.data.value, id)] as [string, HaltView])) : null))
const haltViews = computed(() => (publicIds.value && !platformHalted.value ? new Map([...publicIds.value].map(([sym, id]) => [sym, haltView(state.data.value, id)] as [string, HaltView])) : null))
const CATALOG_ACTIONS = ['bootstrapCatalog', 'registerInstrument', 'listInstrument', 'updateInstrument', 'updateInstrumentRisk', 'delistInstrument']
const isCatalogAction = computed(() => CATALOG_ACTIONS.includes(action.spec.value?.id ?? ''))
const catalogResponse = computed(() => {
  const r = action.result.value
  return r?.ok === true && isCatalogAction.value ? (r.response.catalog ?? null) : null
})
const isAssetRegistration = computed(() => action.spec.value?.id === 'registerInstrumentAsset')
const isMatcherResend = computed(() => action.spec.value?.id === 'addMatcherInstrument')
const matcherReceipt = computed(() => action.result.value?.ok ? action.result.value.response.matcherAdd ?? null : null)
const matcherIdEntry = computed({
  get: () => String(action.form.payload['public_id'] || action.form.payload['instrument_id'] || ''),
  set: (value: string) => { action.form.payload['instrument_id'] = value.trim() },
})
const assetRegistration = computed(() => {
  const r = action.result.value
  return r?.ok === true && isAssetRegistration.value ? (r.response.assetRegistration ?? null) : null
})
// 初始化目录：只在目录库还没有任何 release 时出现；打开时预填模板（常驻栈的首批合约），操作员在文本里改。
function openBootstrap(): void {
  action.begin('bootstrapCatalog', { payload: { content: bootstrapTemplateText() } })
}
function openRegister(): void {
  action.begin('registerInstrument', { payload: emptyListPayload() })
}
// 资产精度（代码 → 小数位）：风险参数里的金额按结算资产精度显示与输入；资产目录读不到就是空表（金额改用最小单位）。
const assetScales = computed(() => {
  const view = assets.data.value
  const out = new Map<string, number>()
  if (!assets.failed.value && view?.status === 'ok') {
    for (const a of view.items ?? []) {
      const n = scaleOf(a.amount_scale)
      if (n !== null) out.set(a.code, n)
    }
  }
  return out
})
// 可上币的合约结算资产＝计价资产（目录编译规则），所以结算资产精度按目录行的计价资产取。
const settleScale = (quote: string | null): number | null => (quote === null ? null : (assetScales.value.get(quote) ?? null))
// 上币表单的预填来源：目录表里带风险参数的已上市合约（按表的顺序）。
const riskSources = computed<RiskSource[]>(() => parseItems(catalog.data.value?.items).flatMap((i) => (i.status === 'listed' && i.risk ? [{ symbol: i.symbol, risk: i.risk, scale: settleScale(i.quote) }] : [])))
// 上币：风险参数预填第一个来源的值（没有来源就是空表单），操作员在对话框里核对、修改或换来源。
function openList(symbol: string): void {
  const item = parseItems(catalog.data.value?.items).find((i) => i.symbol === symbol)
  // 预填来源：优先带资金费的已上市合约（永续要填资金费），没有就取第一个
  const source = riskSources.value.find((s) => s.risk.funding) ?? riskSources.value[0]
  action.begin('listInstrument', { payload: listPayload(symbol, item?.quote ?? null, settleScale(item?.quote ?? null), source, item?.product) })
}
// 上币回执里显示本次提交的参数：取自实际发出的请求体。
const submittedRisk = computed(() => {
  const r = action.request.value
  return action.spec.value?.id === 'listInstrument' && r ? parseRisk(r.body['risk']) : undefined
})
// 修改参数：打开时冻结目录这一行的当前值与修订号（base_revision 取自它）；目录没给出所需字段、或状态不可改就不打开。
function openUpdate(symbol: string): void {
  const item = parseItems(catalog.data.value?.items).find((i) => i.symbol === symbol)
  const cur = item ? currentOf(item) : null
  if (!cur) return
  action.begin('updateInstrument', { payload: updatePayload(cur, haltView(state.data.value, publicIds.value?.get(symbol)).toUpperCase()) })
}
// 修改风险参数（资金费）：权限是 instrument.update（与修改参数同）。打开时冻结目录这一行的修订号与当前风险参数；目录里还没有资金费（先于规则上市的永续）就预填同类永续的值并写明来源。
const canEditRisk = computed(() => manage.canWrite.value && session.has('instrument.update'))
function openRiskEdit(symbol: string): void {
  const item = parseItems(catalog.data.value?.items).find((i) => i.symbol === symbol)
  if (!item || riskEditable(item) !== 'ok' || !item.risk || !item.revision) return
  const source = riskSources.value.find((s) => s.symbol !== symbol && s.risk.funding)
  action.begin('updateInstrumentRisk', { payload: riskEditPayload({ symbol, revision: item.revision, product: item.product, asset: item.quote, scale: settleScale(item.quote), risk: item.risk, source }) })
}
// 打开着的上币／修改风险参数对话框所对的目录行（目录重读后跟着更新）
const dialogItem = computed(() => {
  const sym = action.form.payload['symbol']
  return typeof sym === 'string' ? parseItems(catalog.data.value?.items).find((i) => i.symbol === sym) : undefined
})
const dialogCanUpdate = computed(() => dialogItem.value !== undefined && canEditRisk.value && updatableState(dialogItem.value) === 'ok')
// 按合约暂停／继续交易：复用交易控制页的操作（haltInstrument／resumeInstrument），预填合约，其余（风控组、ref、原因、键入确认）在对话框里填。
const openHalt = (symbol: string): void => control.begin('haltInstrument', { instrument: symbol })
const openResume = (symbol: string): void => control.begin('resumeInstrument', { instrument: symbol })
// 下币有两步：listed 行默认 delisting（下币登记），delisting 行预选 delisted（完成摘牌）；对话框里仍可改（封闭集合）。
function openDelist(symbol: string, mode: 'delisting' | 'delisted' = 'delisting'): void {
  action.begin('delistInstrument', { payload: { symbol, mode } })
}
function openMatcherResend(symbol: string): void {
  if (!canResendMatcher.value) return
  const row = parseItems(catalog.data.value?.items).find((item) => item.symbol === symbol)
  if (row?.status !== 'listed' || row.matcherInstance === undefined) return
  action.begin('addMatcherInstrument', {
    instrument: symbol,
    payload: { instance: row.matcherInstance, public_id: publicIds.value?.get(symbol) ?? '' },
  })
}
// 写有了结果（成功、拒绝、未知）就重读目录：以目录为准。
watch(
  () => action.result.value,
  (r) => {
    if (r !== null && isCatalogAction.value) void catalog.load()
    if (r?.ok && (r.response.assetRegistration?.applied || (action.spec.value?.id === 'bootstrapCatalog' && r.response.catalog?.applied))) void assets.load()
  },
)

// 交易控制有了结果（成功、拒绝、未知）就重读合约表，让交易状态反映最新。
watch(
  () => control.result.value,
  (r) => {
    if (r !== null) instruments.refresh()
  },
)

const q = ref('')
const page = ref(1)
const size = ref<number>(DEFAULT_PAGE_SIZE)
const open = ref<string | null>(null)
watch(q, () => {
  page.value = 1
})

const rows = computed<InstrumentRow[]>(() => (instruments.data.value ? buildInstrumentRows(instruments.data.value, ticker.data.value) : []))
const filtered = computed(() => searchInstruments(rows.value, q.value))
const paged = computed(() => paginate(filtered.value, page.value, size.value))

const problem = computed(() => marketProblem(instruments.lastError.value))
const reason = computed(() => {
  const e = instruments.lastError.value
  if (!e) return ''
  if (problem.value === 'rate_limited') return t('market.rateLimitedReason')
  if (problem.value === 'gateway_unavailable') return t('market.gatewayUnavailableReason')
  return refreshErrorText(t, e)
})
const stale = computed(() => instruments.data.value !== null && instruments.lastError.value !== null)
const showSkeleton = computed(() => instruments.data.value === null && instruments.lastError.value === null)
const showError = computed(() => instruments.data.value === null && instruments.lastError.value !== null)
const tickerDown = computed(() => ticker.lastError.value !== null)
const tickerProblem = computed(() => marketProblem(ticker.lastError.value))

const dash = '—'
const PILL: Record<string, PillStatus> = { TRADING: 'healthy', CLOSE_ONLY: 'unreachable', HALTED: 'unhealthy', NOT_LISTED: 'not_wired' }
const pill = (s: string): PillStatus => PILL[s] ?? 'neutral'
const stateLabel = (s: string) => (s in PILL ? t(`market.states.${s}`) : t('market.states.unknown'))
const fmt = (v: string | null, scale: number | null) => (v === null ? dash : (formatDecimal(v, scale) ?? dash))
const cnt = (v: string | null) => (v === null ? dash : (groupDigits(v) ?? dash))
function change(v: string | null): { text: string; icon: string; label: string } | null {
  const sg = v === null ? null : signOf(v)
  const body = v === null ? null : trimFrac(v, 2)
  if (sg === null || body === null) return null
  if (sg > 0) return { text: `+${body}%`, icon: '▲', label: t('market.up') }
  if (sg < 0) return { text: `${body}%`, icon: '▼', label: t('market.down') }
  return { text: `${body}%`, icon: '■', label: t('market.flat') }
}
const toggle = (sym: string) => {
  open.value = open.value === sym ? null : sym
}
</script>

<template>
  <div
    class="page"
    data-testid="instruments-page"
  >
    <div class="head">
      <div>
        <h1 class="h1">
          {{ t('pages.instruments') }}
        </h1>
        <p class="sub">
          {{ t('instruments.subtitle') }}
        </p>
      </div>
      <RefreshControl
        :source="instruments"
        :reason="reason"
      />
    </div>

    <UnresolvedBanner />
    <Banner
      v-if="action.auditDegraded.value"
      variant="error"
      data-testid="instruments-audit-banner"
    >
      <strong>{{ t('danger.audit.title') }}</strong>
      {{ t('danger.audit.body') }}
    </Banner>
    <CatalogEditor
      v-if="live?.catalog"
      :snapshot="live.catalog"
      :writable="live.writable === true && !catalog.failed.value && !catalog.loading.value"
      @refresh="catalog.load(); assets.load()"
    />
    <CatalogCard
      :catalog="catalog"
      :can-write="legacyActions && manage.canWrite.value"
      :can-stop="legacyActions && stop.canWrite.value"
      :can-resume="legacyActions && resume.canWrite.value"
      :public-states="publicStates"
      :halt-views="haltViews"
      :live-views="liveViews"
      :public-ids="publicIds"
      :asset-scales="assetScales"
      :can-edit-risk="legacyActions && canEditRisk"
      :can-resend-matcher="legacyActions && canResendMatcher"
      @register="openRegister"
      @bootstrap="openBootstrap"
      @list="openList"
      @update="openUpdate"
      @edit-risk="openRiskEdit"
      @delist="openDelist"
      @halt="openHalt"
      @resume="openResume"
      @resend-matcher="openMatcherResend"
    />
    <p
      class="muted"
      data-testid="catalog-control-note"
    >
      {{ t('instruments.catalog.control.note') }}
    </p>
    <AssetCatalogCard
      v-if="canReadState"
      :assets="assets"
      :can-write="legacyActions && canRegisterAsset"
      @register="action.begin('registerInstrumentAsset')"
    />
    <PushStatusCard
      v-if="canReadState"
      :state="state"
    />
    <Banner
      v-if="tickerDown"
      variant="warn"
      data-testid="ticker-down"
    >
      {{ tickerProblem === 'not_deployed' ? t('instruments.tickerNotDeployed') : t('instruments.tickerDown') }}
    </Banner>

    <div
      v-if="showSkeleton"
      data-testid="instruments-loading"
    >
      <Skeleton
        :lines="6"
        height="40px"
        :label="t('app.loading')"
      />
    </div>
    <Card
      v-else-if="showError"
      data-testid="instruments-error"
    >
      <EmptyState
        :title="t('instruments.errorTitle')"
        :description="reason"
      >
        <template #actions>
          <Button
            variant="primary"
            @click="instruments.refresh()"
          >
            {{ t('market.retry') }}
          </Button>
        </template>
      </EmptyState>
    </Card>

    <div
      v-else
      :class="{ stale }"
      :data-stale="stale ? 'true' : 'false'"
      data-testid="instruments-content"
    >
      <p
        v-if="stale"
        class="stale-note"
        data-testid="stale-note"
      >
        {{ t('market.staleNote') }}
      </p>
      <Card pad="none">
        <div class="toolbar">
          <Input
            v-model="q"
            type="search"
            :label="t('instruments.searchLabel')"
            :placeholder="t('instruments.searchPlaceholder')"
            autocomplete="off"
            data-testid="instruments-search"
          />
        </div>
        <EmptyState
          v-if="rows.length === 0"
          :title="t('instruments.emptyTitle')"
          :description="t('instruments.emptyBody')"
          data-testid="instruments-empty"
        />
        <EmptyState
          v-else-if="filtered.length === 0"
          :title="t('market.emptySearchTitle')"
          :description="t('market.emptySearchBody')"
          data-testid="instruments-empty-search"
        >
          <template #actions>
            <Button @click="q = ''">
              {{ t('market.clearSearch') }}
            </Button>
          </template>
        </EmptyState>
        <template v-else>
          <div class="scroll">
            <table
              class="tbl"
              data-testid="instruments-table"
            >
              <thead>
                <tr>
                  <th
                    v-for="c in ['symbol', 'base', 'quote', 'settle', 'priceScale', 'qtyScale', 'tickSize', 'last', 'changePct', 'state']"
                    :key="c"
                    scope="col"
                  >
                    {{ t(`instruments.columns.${c}`) }}
                  </th>
                </tr>
              </thead>
              <tbody>
                <template
                  v-for="r in paged.items"
                  :key="r.symbol"
                >
                  <tr
                    class="main"
                    :data-testid="`inst-row-${r.symbol}`"
                  >
                    <td>
                      <button
                        type="button"
                        class="exp"
                        :aria-expanded="open === r.symbol"
                        :aria-label="t('instruments.toggle', { symbol: r.symbol })"
                        :data-testid="`inst-toggle-${r.symbol}`"
                        @click="toggle(r.symbol)"
                      >
                        <span aria-hidden="true">{{ open === r.symbol ? '▾' : '▸' }}</span>
                        <span class="sym">{{ r.symbol }}</span>
                      </button>
                    </td>
                    <td>{{ r.base ?? dash }}</td>
                    <td>{{ r.quote ?? dash }}</td>
                    <td :title="r.settle ? undefined : t('instruments.settleHint')">
                      {{ r.settle ?? dash }}
                    </td>
                    <td class="num">
                      {{ r.priceScale }}
                    </td>
                    <td class="num">
                      {{ r.qtyScale }}
                    </td>
                    <td class="num nb">
                      {{ r.tickSize }}
                    </td>
                    <td class="num nb">
                      {{ fmt(r.last, r.priceScale) }}
                    </td>
                    <td class="num nb">
                      <template v-if="change(r.changePct)">
                        <span aria-hidden="true">{{ change(r.changePct)?.icon }}</span>
                        <span class="sr">{{ change(r.changePct)?.label }}</span>
                        {{ change(r.changePct)?.text }}
                      </template>
                      <template v-else>
                        {{ dash }}
                      </template>
                    </td>
                    <td>
                      <StatusPill
                        :status="pill(r.state)"
                        :label="stateLabel(r.state)"
                      />
                    </td>
                  </tr>
                  <tr
                    v-if="open === r.symbol"
                    class="detail"
                    :data-testid="`inst-detail-${r.symbol}`"
                  >
                    <td colspan="10">
                      <dl class="dl">
                        <dt>{{ t('instruments.detail.stepSize') }}</dt>
                        <dd class="nb">
                          {{ r.stepSize }}
                        </dd>
                        <dt>{{ t('instruments.detail.minQty') }}</dt>
                        <dd class="nb">
                          {{ r.minQty }}
                        </dd>
                        <dt>{{ t('instruments.detail.quoteScale') }}</dt>
                        <dd>{{ r.quoteScale ?? dash }}</dd>
                        <dt>{{ t('instruments.detail.high') }}</dt>
                        <dd class="nb">
                          {{ fmt(r.high, r.priceScale) }}
                        </dd>
                        <dt>{{ t('instruments.detail.low') }}</dt>
                        <dd class="nb">
                          {{ fmt(r.low, r.priceScale) }}
                        </dd>
                        <dt>{{ t('instruments.detail.volume') }}</dt>
                        <dd class="nb">
                          {{ fmt(r.volume, r.qtyScale) }}
                        </dd>
                        <dt>{{ t('instruments.detail.quoteVolume') }}</dt>
                        <dd class="nb">
                          {{ fmt(r.quoteVolume, r.quoteScale) }}
                        </dd>
                        <dt>{{ t('instruments.detail.tradeCount') }}</dt>
                        <dd class="nb">
                          {{ cnt(r.tradeCount) }}
                        </dd>
                      </dl>
                      <p
                        v-if="!r.hasTicker"
                        class="muted"
                        data-testid="inst-no-ticker"
                      >
                        {{ t('instruments.noTicker') }}
                      </p>
                    </td>
                  </tr>
                </template>
              </tbody>
            </table>
          </div>
          <MarketPager
            :paged="paged"
            :size="size"
            @page="(p: number) => (page = p)"
            @size="(n: number) => { size = n; page = 1 }"
          />
        </template>
      </Card>
    </div>

    <DangerDialog
      :action="action"
      :state="state"
      :instruments="[]"
      :show-status="false"
    >
      <template #fields-after>
        <BootstrapFields
          v-if="action.spec.value?.id === 'bootstrapCatalog'"
          :action="action"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
        <RegisterAssetFields
          v-if="isAssetRegistration"
          :action="action"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
        <RegisterInstrumentFields
          v-if="action.spec.value?.id === 'registerInstrument'"
          :action="action"
          :instances="knownInstances"
          :asset-codes="assetCodes"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
        <ListFields
          v-if="action.spec.value?.id === 'listInstrument'"
          :action="action"
          :sources="riskSources"
          :item="dialogItem"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
        <RiskEditFields
          v-if="action.spec.value?.id === 'updateInstrumentRisk'"
          :action="action"
          :item="dialogItem"
          :can-update-params="dialogCanUpdate"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
          @open-update="openUpdate"
        />
        <UpdateFields
          v-if="action.spec.value?.id === 'updateInstrument'"
          :action="action"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
        <DelistFields
          v-if="action.spec.value?.id === 'delistInstrument'"
          :action="action"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
        <template v-if="isMatcherResend">
          <p class="muted">
            {{ t('instruments.catalog.matcher.resendTarget', { symbol: action.form.instrument, instance: action.form.payload['instance'] }) }}
          </p>
          <Input
            v-model="matcherIdEntry"
            :label="t('instruments.catalog.matcher.id')"
            :hint="t(action.form.payload['public_id'] ? 'instruments.catalog.matcher.publicId' : 'instruments.catalog.matcher.manualId')"
            :error="matcherIdEntry && action.extra.value.includes('matcher_id_invalid') ? t('writeForm.errors.matcher_id_invalid') : undefined"
            :disabled="Boolean(action.form.payload['public_id']) || action.locked.value || action.finished.value || action.submitting.value"
            autocomplete="off"
            data-testid="matcher-resend-id"
          />
        </template>
      </template>
      <template #receipt>
        <CatalogResult
          :response="catalogResponse"
          :asset-registration="assetRegistration"
          :registered="action.spec.value?.id === 'registerInstrument'"
          :listed="action.spec.value?.id === 'listInstrument'"
          :updated="action.spec.value?.id === 'updateInstrument' || action.spec.value?.id === 'updateInstrumentRisk'"
          :risk="submittedRisk"
          :risk-scale="scaleOfPayload(action.form.payload)"
          :risk-asset="typeof action.form.payload['risk_asset'] === 'string' ? action.form.payload['risk_asset'] : null"
        />
        <Banner
          v-if="matcherReceipt"
          :variant="matcherReceipt.matcher.outcome === 'queued' ? 'info' : 'warn'"
          :data-testid="`matcher-resend-${matcherReceipt.matcher.outcome}`"
        >
          {{ t(`instruments.catalog.matcher.resendResult.${matcherReceipt.matcher.outcome}`, { instance: matcherReceipt.matcher.instance, id: matcherReceipt.matcher.instrument_id }) }}
          <div>{{ t('danger.result.requestId', { id: matcherReceipt.derived_request_id }) }}</div>
        </Banner>
      </template>
      <template #failure="{ info }">
        <CatalogResult
          v-if="!isMatcherResend"
          :info="info"
          :asset-registration-action="isAssetRegistration"
        />
        <p
          v-else-if="info.errMsg"
          class="muted"
          data-testid="matcher-resend-error"
        >
          {{ safeText(info.errMsg) }}
        </p>
      </template>
    </DangerDialog>
    <DangerDialog
      :action="control"
      :state="state"
      :instruments="instruments.data.value ?? []"
    >
      <template #context>
        <Banner
          variant="error"
          data-testid="control-warn"
        >
          <strong>{{ t('instruments.catalog.control.warn') }}</strong>
        </Banner>
      </template>
    </DangerDialog>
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
.sub {
  margin: 2px 0 0;
  color: var(--text-2);
}
.toolbar {
  padding: var(--sp-4) var(--sp-6);
}
.scroll {
  position: relative; /* 让表格里的 .sr（绝对定位的读屏文字）被这层的滚动裁住，否则它们会把整页撑宽 */
  overflow: auto;
}
.tbl {
  width: 100%;
  border-collapse: separate;
  border-spacing: 0;
  font-size: 13px;
  line-height: 20px;
}
th {
  text-align: left;
  font-weight: 600;
  background: var(--surface-2);
  color: var(--text-2);
  padding: 0 12px;
  height: 40px;
  border-bottom: 1px solid var(--border);
  white-space: nowrap;
}
td {
  padding: 0 12px;
  height: 40px;
  border-bottom: 1px solid var(--border);
}
.num {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.nb {
  white-space: nowrap;
}
.exp {
  display: inline-flex;
  gap: 6px;
  padding: 0;
  font: inherit;
  color: inherit;
  background: none;
  border: 0;
  cursor: pointer;
}
.exp:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.sym {
  font-family: var(--font-mono);
  font-weight: var(--fw-semibold);
}
.detail td {
  height: auto;
  padding: var(--sp-4) var(--sp-6);
  background: var(--surface-2);
}
.dl {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
  gap: var(--sp-3) var(--sp-6);
  margin: 0;
}
.dl dt {
  color: var(--text-2);
  font-size: var(--fs-caption);
}
.dl dd {
  margin: 0 0 var(--sp-2);
  font-family: var(--font-mono);
}
.muted,
.stale-note {
  color: var(--muted);
}
.stale {
  opacity: 0.55;
  filter: grayscale(1);
}
.sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
</style>
