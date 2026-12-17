<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { formatClock } from '../../shared/format/time.ts'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Card, Skeleton } from '../../shared/ui/index.ts'
import { buildRows, summarizeRows } from '../market/marketModel.ts'
import { marketProblem, useInstrumentsSource, useTickerSource } from '../market/useMarketSources.ts'
import { formatDecimal } from './decimal.ts'

// 24 小时成交额：按计价币分栏，不跨币相加。数据来自与市场统计页共用的 ticker 数据源（独立于 state）。
// 没有可信数据时不显示数字，只显示具名状态，绝不拿 0 冒充。
const { t, locale } = useI18n()
const ticker = useTickerSource()
const instruments = useInstrumentsSource()

type View = 'loading' | 'error' | 'noQuote' | 'empty' | 'ok'

const tickers = ticker.data
const rows = computed(() => (tickers.value ? buildRows(tickers.value, instruments.data.value) : []))
const summary = computed(() => summarizeRows(rows.value))
const problem = computed(() => marketProblem(ticker.lastError.value))
const stale = computed(() => tickers.value !== null && ticker.lastError.value !== null)
const missing = computed(() => summary.value.total - summary.value.active)

const view = computed<View>(() => {
  if (tickers.value === null) return ticker.lastError.value !== null ? 'error' : 'loading'
  if (tickers.value.length === 0) return 'empty'
  if (instruments.data.value === null) return instruments.lastError.value !== null ? 'noQuote' : 'loading'
  if (summary.value.byQuote.length === 0) return summary.value.active === 0 ? 'empty' : 'noQuote'
  return 'ok'
})

const reason = computed(() => {
  const e = ticker.lastError.value
  if (!e) return ''
  if (problem.value === 'not_deployed') return t('overview.volumeNotDeployed')
  if (problem.value === 'rate_limited') return t('overview.volumeRateLimited')
  if (problem.value === 'gateway_unavailable') return t('market.gatewayUnavailableReason')
  return refreshErrorText(t, e)
})
const staleText = computed(() => {
  const at = ticker.lastSuccessAt.value
  return t('overview.volumeStale', { time: at === null ? '—' : formatClock(at, locale.value), reason: reason.value })
})

interface Col {
  quote: string
  int: string
  frac: string
}
const cols = computed<Col[]>(() =>
  summary.value.byQuote.map((q) => {
    const text = q.total === null ? null : formatDecimal(q.total, q.scale)
    if (text === null) return { quote: q.quote, int: '—', frac: '' }
    const dot = text.indexOf('.')
    return dot < 0 ? { quote: q.quote, int: text, frac: '' } : { quote: q.quote, int: text.slice(0, dot), frac: text.slice(dot) }
  }),
)
// 数很长（含小数共超过 18 个字符，窄屏单栏放不下）时整行改用 24/32；其余用 40/48。
// 缩了仍放不下的，样式里在栏内横向省略（完整值在 title）。数字内永不折行。
const compact = computed(() => cols.value.some((c) => c.int.length + c.frac.length > 18))
</script>

<template>
  <RouterLink
    to="/market"
    class="link"
    :title="t('overview.volumeEntry')"
    :data-view="view"
    :data-stale="stale ? 'true' : 'false'"
    data-testid="kpi-volume"
  >
    <Card
      class="kpi"
      pad="lg"
    >
      <div class="lab">
        {{ t('overview.volumeTitle') }}
        <span class="approx">{{ t('overview.volumeApprox') }}</span>
      </div>

      <Skeleton
        v-if="view === 'loading'"
        :label="t('overview.volumeLoading')"
        height="40px"
        width="60%"
      />

      <template v-else-if="view === 'error'">
        <div
          class="state"
          data-testid="volume-state"
        >
          {{
            problem === 'not_deployed' ? t('overview.volumeNotDeployed') : problem === 'rate_limited' ? t('overview.volumeRateLimited') : t('overview.volumeError')
          }}
        </div>
        <div class="sub">
          {{ problem === 'not_deployed' ? t('overview.volumeNotDeployedBody') : problem === 'rate_limited' ? t('overview.volumeRateLimitedBody') : reason }}
        </div>
      </template>

      <template v-else-if="view === 'noQuote'">
        <div
          class="state"
          data-testid="volume-state"
        >
          {{ t('overview.volumeNoQuote') }}
        </div>
        <div class="sub">
          {{ t('overview.volumeNoQuoteBody') }}
        </div>
      </template>

      <template v-else-if="view === 'empty'">
        <div
          class="state"
          data-testid="volume-state"
        >
          {{ t('overview.volumeEmpty') }}
        </div>
        <div class="sub">
          {{ missing > 0 ? t('overview.volumeMissing', { n: missing }) : t('overview.volumeEmptyBody') }}
        </div>
      </template>

      <template v-else>
        <div
          class="cols"
          :class="{ 'stale-text': stale, compact }"
          :aria-hidden="stale ? 'true' : undefined"
          data-testid="volume-cols"
        >
          <div
            v-for="c in cols"
            :key="c.quote"
            class="col"
            :data-testid="`volume-${c.quote}`"
          >
            <span class="quote">{{ c.quote }}</span>
            <span
              class="big"
              :title="c.int + c.frac"
              data-testid="volume-num"
            ><span class="num-int">{{ c.int }}</span><small
              v-if="c.frac"
              class="num-frac"
            >{{ c.frac }}</small></span>
          </div>
        </div>
        <div class="sub">
          <span
            v-if="missing > 0"
            data-testid="volume-missing"
          >{{ t('overview.volumeMissing', { n: missing }) }}</span>
          <span
            v-if="summary.noQuote > 0"
            data-testid="volume-noquote"
          >{{ t('overview.volumeUnknownQuote', { n: summary.noQuote }) }}</span>
          <span
            v-if="stale"
            class="stale"
            data-testid="volume-stale"
          >{{ staleText }}</span>
        </div>
      </template>
    </Card>
  </RouterLink>
</template>

<style scoped>
.link {
  display: block;
  color: inherit;
  text-decoration: none;
  border-radius: var(--radius-lg);
}
.link:focus-visible {
  outline: var(--focus-ring-width) solid var(--primary);
  outline-offset: var(--focus-ring-offset);
}
.link:hover .kpi {
  border-color: var(--border-strong);
}
.kpi {
  display: flex;
  flex-direction: column;
  gap: var(--sp-1);
  height: 100%;
  min-height: 164px;
  box-sizing: border-box;
}
.lab {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  font-size: var(--fs-table);
  color: var(--text-2);
}
.approx {
  padding: 0 8px;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--text-2);
  background: var(--surface-2);
  border-radius: var(--radius-pill);
}
.cols {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2) var(--sp-6);
  margin-top: 6px;
}
.col {
  display: flex;
  flex-direction: column;
  min-width: 0;
  max-width: 100%;
}
.quote {
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--muted);
}
.big {
  font-size: var(--fs-hero);
  line-height: var(--lh-hero);
  font-weight: var(--fw-semibold);
  letter-spacing: -0.02em;
  font-variant-numeric: tabular-nums;
  /* 数字内绝不折行：先靠 compact 缩字号，仍放不下就栏内省略（完整值在 title / aria-label）。栏与栏之间可换行。 */
  display: block;
  min-width: 0;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.num-int,
.num-frac {
  white-space: nowrap;
}
.compact .big {
  font-size: 24px;
  line-height: 32px;
}
.compact .big small {
  font-size: 16px;
}
.big small {
  font-size: 20px;
  line-height: 1; /* 小号小数不撑高行盒，保证数字始终是单行高度 */
  font-weight: var(--fw-medium);
  letter-spacing: 0;
  color: var(--muted);
}
.state {
  margin-top: 6px;
  font-size: var(--fs-metric);
  line-height: var(--lh-metric);
  font-weight: var(--fw-semibold);
}
.sub {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-1) var(--sp-3);
  margin-top: auto;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--muted);
}
.stale-text {
  opacity: 0.55;
  filter: grayscale(1);
}
.stale {
  color: var(--bad);
}
</style>
