<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner, Button, Card, StatusPill, type PillStatus } from '../../shared/ui/index.ts'
import { formatInstant } from '../../shared/format/time.ts'
import { adoptionFacts, hashPrefix, parseItems } from './catalogModel.ts'
import { updatableState } from './updateForm.ts'
import { riskEditable } from './riskEdit.ts'
import MatcherRecordDrawer from './MatcherRecordDrawer.vue'
import RiskParamsView from './RiskParamsView.vue'
import type { CatalogSource } from './useCatalog.ts'

// 合约目录的 release 视图：release 编号、内容哈希前缀、发布时间；各状态具名降级；目录里的合约表。
// 先登记、后上币：页头「登记合约」；已登记的行有「上币」，已上币的行有「下币」（delisting 步），下币中的行有「完成摘牌」（delisted 步）。
// 已登记、已上币的行另有「修改参数」（instrument.manage 写档；目录没给出修改所需字段时按钮禁用并说明原因，状态不可改时不显示）。
// 已上币且公共合约表里有该合约的行，另有「暂停交易／继续交易」（按合约范围的交易控制，不是子系统进程暂停）。
// 「公共合约表」一列：目录里是已上币、公共合约表（运行中的系统）却还没有它＝已发布、待各子系统采用。
// 带风险参数的行（已上币、库里存有参数）合约名是一个展开按钮：展开的行详情只读显示它当前的风险参数（金额按 assetScales 给的计价资产精度显示，读不到精度就显示最小单位）。
// publicStates：公共合约表里 合约→交易状态（读不到为 null）；canStop／canResume：trade.stop／trade.resume 的写档
import type { HaltView } from '../danger/haltView.ts'
const props = defineProps<{ catalog: CatalogSource; canWrite: boolean; canStop: boolean; canResume: boolean; publicStates: ReadonlyMap<string, string> | null; publicIds?: ReadonlyMap<string, string> | null; haltViews?: ReadonlyMap<string, HaltView> | null; liveViews?: ReadonlyMap<string, HaltView> | null; assetScales?: ReadonlyMap<string, number>; canEditRisk?: boolean; canResendMatcher?: boolean }>()
const emit = defineEmits<{ bootstrap: []; register: []; list: [symbol: string]; update: [symbol: string]; editRisk: [symbol: string]; delist: [symbol: string, mode?: 'delisting' | 'delisted']; halt: [symbol: string]; resume: [symbol: string]; resendMatcher: [symbol: string] }>()
const { t, locale } = useI18n()

const d = computed(() => props.catalog.data.value)
const status = computed(() => d.value?.status ?? null)
const ok = computed(() => status.value === 'ok' && d.value !== null)
const rows = computed(() => parseItems(d.value?.items))
const PILL: Record<string, PillStatus> = { registered: 'neutral', listed: 'healthy', delisting: 'unreachable', delisted: 'neutral' }
const STATE_PILL: Record<string, PillStatus> = { TRADING: 'healthy', CLOSE_ONLY: 'unreachable', HALTED: 'unhealthy', MIXED: 'unreachable', NOT_LISTED: 'not_wired' }
const MODE_PILL: Record<string, PillStatus> = { OPEN: 'healthy', CLOSE_ONLY: 'unreachable', HALTED: 'unhealthy' }
const pill = (s: string): PillStatus => PILL[s] ?? 'neutral'
const itemLabel = (s: string) => (s in PILL ? t(`instruments.catalog.itemStatus.${s}`) : t('instruments.catalog.itemStatus.unknown'))
function publicState(symbol: string, itemStatus: string): 'present' | 'pending' | 'none' {
  if (props.publicStates === null) return 'none'
  if (props.publicStates.has(symbol)) return 'present'
  return itemStatus === 'listed' ? 'pending' : 'none'
}
// 交易状态只对「已上币且公共合约表有它」的行有意义。
const tradingState = (symbol: string, itemStatus: string): string | null => (itemStatus === 'listed' ? (props.publicStates?.get(symbol) ?? null) : null)
// 「实时交易状态」列：公共表只说交易模式、不含风控暂停，所以以状态读口的逐组暂停清单为准（该合约在清单里＝暂停）；
// 读不到（组读不到、清单溢出、没有合约号）才回退公共表，并标注来源。只在公共表说「交易中」时才叠加（其余状态本身就不是交易中）。
const liveState = (symbol: string, itemStatus: string): { state: string; fromPublic: boolean } | null => {
  const pub = tradingState(symbol, itemStatus)
  if (pub === null) return null
  if (pub !== 'TRADING') return { state: pub, fromPublic: false }
  const v = props.liveViews?.get(symbol)
  if (v === 'halted') return { state: 'HALTED', fromPublic: false }
  if (v === 'mixed') return { state: 'MIXED', fromPublic: false }
  return { state: pub, fromPublic: v !== 'running' }
}
// 「可以恢复」提示（只提示，从不挡按钮，用户 2026-11-25 Q4）：已上币、公共合约表里已有它、仍是暂停的（公共表说 HALTED，或状态读口说各风控组都暂停），且目录给出的采用事实里
// 每个订阅端都已采用当前 release（至少一个）。措辞是「以上各项均已就绪」，不说「已生效」；撮合成员的新增结果在「撮合」抽屉里看，不在这条判断里。
const resumeReady = (symbol: string, itemStatus: string): boolean => {
  if (itemStatus !== 'listed' || publicState(symbol, itemStatus) !== 'present') return false
  if (tradingState(symbol, itemStatus) !== 'HALTED' && !allHalted(symbol)) return false
  const facts = adoptionFacts(d.value?.adopted_by, d.value?.release_id)
  return facts.length > 0 && facts.every((f) => f.adopted)
}
const showActions = computed(() => props.canWrite || props.canStop || props.canResume)
// 目录库还没有任何 release（后端的降级名 'not bootstrapped'）：登记、上币都不可用，只有一次性的初始化。
const notBootstrapped = computed(() => status.value === 'unavailable' && d.value?.unavailable === 'not bootstrapped')
const writeUnsupported = computed(() => status.value === 'not_supported' || status.value === 'not_configured')
const dash = '—'
// 风控运行时暂停不在公共表里：公共表说「交易中」的合约可能已被风控组暂停。状态读口说它（在某些组）已暂停时，也给「继续交易」，不再给「暂停交易」（全部组都已暂停时）。
const riskHalted = (symbol: string): boolean => ['halted', 'mixed'].includes(props.haltViews?.get(symbol) ?? '')
const allHalted = (symbol: string): boolean => props.haltViews?.get(symbol) === 'halted'
const colLabel = (c: string): string => t(`instruments.catalog.columns.${c}`)
// 撮合记录：只读抽屉；合约号目录读口不给，由公共合约表带入（可能没有）。
const matcherFor = ref<{ symbol: string; instance: number | null } | null>(null)
// 展开了风险参数的行（一次一行）
const riskFor = ref<string | null>(null)
const COLUMNS = ['symbol', 'status', 'tradingMode', 'base', 'quote', 'matcherInstance', 'publicState', 'tradingState', 'matcher']
const columns = computed(() => [...COLUMNS, ...(showActions.value ? ['actions'] : [])])
</script>

<template>
  <Card
    pad="lg"
    data-testid="catalog-card"
    :data-status="status ?? (catalog.failed.value ? 'error' : 'loading')"
  >
    <div class="top">
      <div>
        <h2 class="h2">
          {{ t('instruments.catalog.title') }}
        </h2>
        <p class="desc">
          {{ t('instruments.catalog.desc') }}
        </p>
      </div>
      <div
        v-if="canWrite"
        class="act"
      >
        <Button
          variant="danger"
          data-testid="open-registerInstrument"
          @click="emit('register')"
        >
          {{ t('instruments.catalog.register') }}
        </Button>
        <span
          v-if="writeUnsupported"
          class="muted"
          data-testid="catalog-write-unsupported-hint"
        >{{ t('instruments.catalog.writeNotSupportedHint') }}</span>
      </div>
    </div>

    <p
      v-if="catalog.loading.value && d === null"
      class="muted"
      data-testid="catalog-loading"
    >
      {{ t('instruments.catalog.loading') }}
    </p>
    <Banner
      v-else-if="d === null"
      variant="warn"
      data-testid="catalog-error"
    >
      {{ t('instruments.catalog.readError') }}
      <Button
        data-testid="catalog-retry"
        @click="catalog.load()"
      >
        {{ t('instruments.catalog.retry') }}
      </Button>
    </Banner>
    <Banner
      v-else-if="notBootstrapped"
      variant="info"
      data-testid="catalog-not-bootstrapped"
    >
      {{ t('instruments.catalog.notBootstrapped') }}
      <Button
        v-if="canWrite"
        variant="danger"
        data-testid="open-bootstrapCatalog"
        @click="emit('bootstrap')"
      >
        {{ t('instruments.catalog.bootstrap') }}
      </Button>
    </Banner>
    <Banner
      v-else-if="!ok"
      :variant="status === 'not_supported' || status === 'not_configured' ? 'info' : 'warn'"
      :data-testid="`catalog-${status}`"
    >
      {{ t(`instruments.catalog.status.${status}`, { reason: d.unavailable ?? '' }) }}
    </Banner>

    <template v-if="ok && d">
      <dl
        class="grid"
        data-testid="catalog-release"
      >
        <div>
          <dt>{{ t('instruments.catalog.releaseId') }}</dt>
          <dd
            class="mono"
            data-testid="catalog-release-id"
          >
            {{ d.release_id ?? dash }}
          </dd>
        </div>
        <div>
          <dt>{{ t('instruments.catalog.contentHash') }}</dt>
          <dd
            class="mono"
            :title="d.content_hash ?? ''"
            data-testid="catalog-hash"
          >
            {{ d.content_hash ? hashPrefix(d.content_hash) : dash }}
          </dd>
        </div>
        <div>
          <dt>{{ t('instruments.catalog.publishedAt') }}</dt>
          <dd data-testid="catalog-published-at">
            {{ d.published_at ? formatInstant(d.published_at, locale) : dash }}
          </dd>
        </div>
      </dl>
      <p
        class="muted"
        data-testid="catalog-asof"
      >
        {{ t('instruments.catalog.asOf', { asOf: d.as_of ?? dash, source: d.source ?? dash }) }}
      </p>
      <Banner
        v-if="d.truncated === true"
        variant="warn"
        data-testid="catalog-truncated"
      >
        {{ t('instruments.catalog.truncated', { n: d.limit_max ?? String(rows.length) }) }}
      </Banner>
      <p
        v-if="rows.length === 0"
        class="muted"
        data-testid="catalog-empty"
      >
        {{ t('instruments.catalog.empty') }}
      </p>
      <div
        v-else
        class="scroll"
      >
        <table
          class="tbl"
          role="table"
          data-testid="catalog-table"
        >
          <thead
            class="hdr"
            role="rowgroup"
          >
            <tr role="row">
              <th
                v-for="c in columns"
                :key="c"
                role="columnheader"
                scope="col"
                :title="c === 'tradingMode' || c === 'tradingState' ? t('instruments.catalog.modeVsLive') : undefined"
                :data-testid="`catalog-col-${c}`"
              >
                {{ t(`instruments.catalog.columns.${c}`) }}
              </th>
            </tr>
          </thead>
          <tbody role="rowgroup">
            <template
              v-for="r in rows"
              :key="r.symbol"
            >
              <tr
                role="row"
                :data-testid="`catalog-row-${r.symbol}`"
              >
                <td
                  class="mono wide"
                  role="cell"
                  :data-label="colLabel('symbol')"
                >
                  <button
                    v-if="r.risk"
                    type="button"
                    class="exp"
                    :aria-expanded="riskFor === r.symbol"
                    :aria-label="t('instruments.catalog.risk.view.toggle', { symbol: r.symbol })"
                    :data-testid="`catalog-risk-toggle-${r.symbol}`"
                    @click="riskFor = riskFor === r.symbol ? null : r.symbol"
                  >
                    <span aria-hidden="true">{{ riskFor === r.symbol ? '▾' : '▸' }}</span>
                    <span>{{ r.symbol }}</span>
                  </button>
                  <template v-else>
                    {{ r.symbol }}
                  </template>
                </td>
                <td
                  role="cell"
                  :data-label="colLabel('status')"
                  :title="r.status"
                >
                  <StatusPill
                    :status="pill(r.status)"
                    :label="itemLabel(r.status)"
                  />
                </td>
                <td
                  role="cell"
                  :data-label="colLabel('tradingMode')"
                  :data-testid="`catalog-mode-${r.symbol}`"
                >
                  <StatusPill
                    v-if="r.tradingMode !== undefined"
                    :status="MODE_PILL[r.tradingMode] ?? 'neutral'"
                    :label="t(`instruments.catalog.tradingModes.${r.tradingMode}`)"
                  />
                  <template v-else>
                    {{ dash }}
                  </template>
                </td>
                <td
                  role="cell"
                  :data-label="colLabel('base')"
                >
                  {{ r.base ?? dash }}
                </td>
                <td
                  role="cell"
                  :data-label="colLabel('quote')"
                >
                  {{ r.quote ?? dash }}
                </td>
                <td
                  role="cell"
                  :data-label="colLabel('matcherInstance')"
                  :data-testid="`catalog-instance-${r.symbol}`"
                >
                  {{ r.matcherInstance ?? dash }}
                </td>
                <td
                  role="cell"
                  :data-label="colLabel('publicState')"
                  :data-testid="`catalog-public-${r.symbol}`"
                >
                  {{ publicStates === null ? t('instruments.catalog.publicUnknown') : t(`instruments.catalog.publicState.${publicState(r.symbol, r.status)}`) }}
                </td>
                <td
                  role="cell"
                  :data-label="colLabel('tradingState')"
                  :data-testid="`catalog-trading-${r.symbol}`"
                >
                  <template v-if="liveState(r.symbol, r.status) !== null">
                    <StatusPill
                      :status="STATE_PILL[liveState(r.symbol, r.status)?.state ?? ''] ?? 'neutral'"
                      :label="t(`instruments.catalog.tradingStates.${(liveState(r.symbol, r.status)?.state ?? '') in STATE_PILL ? liveState(r.symbol, r.status)?.state : 'unknown'}`)"
                    />
                    <small
                      v-if="liveState(r.symbol, r.status)?.fromPublic"
                      class="src-note"
                      :data-testid="`catalog-trading-src-${r.symbol}`"
                    >{{ t('instruments.catalog.tradingSourcePublic') }}</small>
                  </template>
                  <template v-else>
                    {{ dash }}
                  </template>
                </td>
                <td
                  role="cell"
                  :data-label="colLabel('matcher')"
                  :data-testid="`catalog-matcher-${r.symbol}`"
                >
                  <div
                    v-if="r.status !== 'registered'"
                    class="row-act"
                  >
                    <Button
                      :data-testid="`open-matcher-${r.symbol}`"
                      :aria-label="t('instruments.catalog.matcher.openAria', { symbol: r.symbol })"
                      @click="matcherFor = { symbol: r.symbol, instance: r.matcherInstance ?? null }"
                    >
                      {{ t('instruments.catalog.matcher.open') }}
                    </Button>
                    <Button
                      v-if="canResendMatcher && r.status === 'listed' && r.matcherInstance !== undefined"
                      :data-testid="`open-matcher-resend-${r.symbol}`"
                      :aria-label="t('instruments.catalog.matcher.resendAria', { symbol: r.symbol })"
                      @click="emit('resendMatcher', r.symbol)"
                    >
                      {{ t('danger.actions.addMatcherInstrument.entry') }}
                    </Button>
                  </div>
                  <template v-else>
                    {{ dash }}
                  </template>
                </td>
                <td
                  v-if="showActions"
                  class="wide"
                  role="cell"
                  :data-label="colLabel('actions')"
                >
                  <p
                    v-if="resumeReady(r.symbol, r.status)"
                    class="muted"
                    :data-testid="`catalog-resume-hint-${r.symbol}`"
                  >
                    {{ t('instruments.catalog.resumeReady') }}
                  </p>
                  <div class="row-act">
                    <Button
                      v-if="canWrite && r.status === 'registered'"
                      variant="danger"
                      :data-testid="`open-list-${r.symbol}`"
                      @click="emit('list', r.symbol)"
                    >
                      {{ t('instruments.catalog.list') }}
                    </Button>
                    <Button
                      v-if="canWrite && updatableState(r) !== 'hidden'"
                      :disabled="updatableState(r) === 'missing'"
                      :title="updatableState(r) === 'missing' ? t('instruments.catalog.update.missingFields') : undefined"
                      :data-testid="`open-update-${r.symbol}`"
                      @click="emit('update', r.symbol)"
                    >
                      {{ t('instruments.catalog.update.open') }}
                    </Button>
                    <Button
                      v-if="canEditRisk && riskEditable(r) !== 'hidden'"
                      :disabled="riskEditable(r) === 'missing'"
                      :title="riskEditable(r) === 'missing' ? t('instruments.catalog.risk.edit.missing') : undefined"
                      :data-testid="`open-risk-edit-${r.symbol}`"
                      @click="emit('editRisk', r.symbol)"
                    >
                      {{ t('instruments.catalog.risk.edit.entry') }}
                    </Button>
                    <Button
                      v-if="canWrite && r.status === 'listed'"
                      :data-testid="`open-delist-${r.symbol}`"
                      @click="emit('delist', r.symbol)"
                    >
                      {{ t('instruments.catalog.delist') }}
                    </Button>
                    <Button
                      v-if="canWrite && r.status === 'delisting'"
                      variant="danger"
                      :data-testid="`open-delist-done-${r.symbol}`"
                      :title="t('instruments.catalog.finalDelistUnsupported')"
                      @click="emit('delist', r.symbol, 'delisted')"
                    >
                      {{ t('instruments.catalog.delistDone') }}
                    </Button>
                    <Button
                      v-if="canStop && tradingState(r.symbol, r.status) === 'TRADING' && !allHalted(r.symbol)"
                      :data-testid="`open-halt-${r.symbol}`"
                      @click="emit('halt', r.symbol)"
                    >
                      {{ t('instruments.catalog.pause') }}
                    </Button>
                    <Button
                      v-if="canResume && (tradingState(r.symbol, r.status) === 'HALTED' || tradingState(r.symbol, r.status) === 'CLOSE_ONLY' || (r.status === 'listed' && riskHalted(r.symbol)))"
                      :data-testid="`open-resume-${r.symbol}`"
                      @click="emit('resume', r.symbol)"
                    >
                      {{ t('instruments.catalog.resume') }}
                    </Button>
                  </div>
                </td>
              </tr>
              <tr
                v-if="r.risk && riskFor === r.symbol"
                class="detail"
                role="row"
                :data-testid="`catalog-risk-${r.symbol}`"
              >
                <td
                  class="wide"
                  role="cell"
                  :colspan="columns.length"
                >
                  <RiskParamsView
                    :risk="r.risk"
                    :scale="r.quote === null ? null : (assetScales?.get(r.quote) ?? null)"
                    :asset="r.quote"
                    :title="t('instruments.catalog.risk.view.current')"
                    :testid="`catalog-risk-view-${r.symbol}`"
                  />
                </td>
              </tr>
            </template>
          </tbody>
        </table>
      </div>
    </template>
    <MatcherRecordDrawer
      :symbol="matcherFor?.symbol ?? null"
      :matcher-instance="matcherFor?.instance ?? null"
      :instrument-id="matcherFor === null ? null : (publicIds?.get(matcherFor.symbol) ?? null)"
      @close="matcherFor = null"
    />
  </Card>
</template>

<style scoped>
.src-note {
  display: block;
  color: var(--text-muted, inherit);
}
.top {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--sp-4);
}
.row-act {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2);
}
.act {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--sp-2);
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
.detail td {
  height: auto;
  padding: var(--sp-3) var(--sp-4);
  background: var(--surface-2);
}
.h2 {
  margin: 0 0 4px;
  font-size: 16px;
}
.desc {
  margin: 0 0 var(--sp-3);
  color: var(--text-2);
  font-size: 14px;
}
.muted {
  margin: 0 0 var(--sp-2);
  color: var(--text-2);
  font-size: 13px;
}
.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
  gap: var(--sp-3);
  margin: 0 0 var(--sp-3);
}
.grid dt {
  color: var(--muted);
  font-size: 12px;
}
.grid dd {
  margin: 2px 0 0;
  font-size: 14px;
}
.mono {
  font-family: var(--font-mono);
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
/* 手机宽度：每个合约一张卡片（字段按列自动换行，合约名与操作各占一整行），操作按钮折行、不靠横向滚动才够得着。 */
@media (max-width: 720px) {
  .scroll {
    overflow: visible;
  }
  .tbl,
  .tbl tbody {
    display: block;
    width: 100%;
  }
  /* 表头只对读屏可见：块级＋裁剪（表头行组上 overflow 不生效，必须先改成块级，否则绝对定位的内容会把整页撑宽）。 */
  .tbl .hdr {
    position: absolute;
    display: block;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
  }
  .tbl tr {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 120px), 1fr));
    gap: var(--sp-2) var(--sp-3);
    padding: var(--sp-2) var(--sp-3);
    margin: 0 0 var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--radius-md, 8px);
  }
  .tbl td {
    min-width: 0;
    padding: 0;
    height: auto;
    border: 0;
    overflow-wrap: anywhere;
  }
  .tbl td::before {
    content: attr(data-label);
    display: block;
    font-size: var(--fs-caption);
    color: var(--text-2);
  }
  .tbl td.wide {
    grid-column: 1 / -1;
  }
  /* 状态标签在窄卡片里允许换行，不把卡片撑出屏幕 */
  .tbl td :deep(.pill) {
    white-space: normal;
    max-width: 100%;
  }
}
</style>
