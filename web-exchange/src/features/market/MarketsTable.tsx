// 市场列表：合约、最新价、24 小时涨跌／成交量／成交额，标记价与资金费率（有数据才显示）。
// 搜索、点列头排序、涨跌色（涨跌同时带正负号）、点行进交易页；手机上每个合约折成一张卡片。
// 取不到的字段显示「—」；整个环境没有 24 小时行情时列表仍然能用（合约名、点进去交易），并给一条平静的提示。
import { useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, useNavigate } from 'react-router'
import type { Dec } from '../../api/market'
import type { SymbolInfo } from '../../api/types'
import { tradePath } from '../../app/paths'
import { formatFixed } from '../../shared/format/fixed'
import { formatAmount, formatCompact, formatReferencePrice, truncateScale } from '../../shared/format/number'
import { cx, directionOf, EmptyState, Icon, Num, Select, TextInput, Tooltip } from '../../shared/ui'
import { inAssetScale, quoteOf } from './symbolNames'
import { formatRate } from './TickerBar'
import type { MarketStats, Part } from './useMarketStats'

export interface MarketRow {
  sym: SymbolInfo
  stats: MarketStats
}

type SortKey = 'symbol' | 'last' | 'change' | 'volume' | 'turnover'
type SortDir = 'asc' | 'desc'

const okOf = <T,>(p: Part<T>): T | null => (p.status === 'ok' ? p.value : null)

/** 比较两个定点数（位数可以不同）：先对齐到同一位数。缺值永远排最后（不论升降序）。 */
export function cmpDec(a: Dec | null, b: Dec | null): number {
  if (a === null || b === null) return a === b ? 0 : a === null ? 1 : -1
  const scale = Math.max(a.scale, b.scale)
  const x = a.value * 10n ** BigInt(scale - a.scale)
  const y = b.value * 10n ** BigInt(scale - b.scale)
  return x < y ? -1 : x > y ? 1 : 0
}

function sortValue(r: MarketRow, key: SortKey): Dec | null {
  const t = okOf(r.stats.ticker)
  if (t === null) return null
  return key === 'last' ? t.last : key === 'change' ? t.changePct : key === 'volume' ? t.volume : t.quoteVolume
}

export function sortRows(rows: readonly MarketRow[], key: SortKey, dir: SortDir): MarketRow[] {
  const sign = dir === 'asc' ? 1 : -1
  return rows.slice().sort((a, b) => {
    if (key === 'symbol') return a.sym.symbol < b.sym.symbol ? -sign : a.sym.symbol > b.sym.symbol ? sign : 0
    const x = sortValue(a, key)
    const y = sortValue(b, key)
    if (x === null || y === null) return cmpDec(x, y) // 缺值排最后，不随方向翻转
    return cmpDec(x, y) * sign
  })
}

export function MarketMovers({ rows }: { rows: readonly MarketRow[] }) {
  const { t } = useTranslation('market')
  const groups = [
    { key: 'gainers', direction: 'up', sorted: sortRows(rows, 'change', 'desc') },
    { key: 'decliners', direction: 'down', sorted: sortRows(rows, 'change', 'asc') },
  ] as const
  return (
    <div className="mk-movers">
      {groups.map(({ key, direction, sorted }) => {
        const leaders = sorted.flatMap(({ sym, stats }) => {
          const ticker = okOf(stats.ticker)
          if (ticker === null) return []
          const { changePct, last } = ticker
          if (direction === 'up' ? changePct.value <= 0n : changePct.value >= 0n) return []
          const hundredths = truncateScale(changePct.value, changePct.scale, 2)
          const pct = hundredths === 0n ? formatAmount(changePct.value, changePct.scale) : formatFixed(hundredths, 2)
          return [{ symbol: sym.symbol, last: formatFixed(last.value, last.scale), pct }]
        }).slice(0, 3)
        if (leaders.length === 0) return null
        return (
          <section key={key} className="ui-card mk-mover-card" aria-labelledby={`mk-${key}`}>
            <h2 id={`mk-${key}`}>{t(`markets.${key}`)}</h2>
            <ul>
              {leaders.map(({ symbol, last, pct }) => (
                <li key={symbol}>
                  <Link to={tradePath(symbol)}>
                    <strong>{symbol.replace('_', '/')}</strong>
                    <Num value={last} />
                    <Num value={pct} signed direction={direction} suffix="%" />
                  </Link>
                </li>
              ))}
            </ul>
          </section>
        )
      })}
    </div>
  )
}

/** assetScale：资产代码在币种目录里的小数位（目录没到或没有这个币返回 null）：成交额按计价币的位数显示。 */
export function MarketsTable({ rows, assetScale }: { rows: readonly MarketRow[]; assetScale?: (code: string) => number | null }) {
  const { t } = useTranslation('market')
  const { t: tc } = useTranslation()
  const navigate = useNavigate()
  const [query, setQuery] = useState('')
  const [sort, setSort] = useState<{ key: SortKey; dir: SortDir }>({ key: 'symbol', dir: 'asc' })
  const dash = tc('state.dash')

  const shown = useMemo(() => {
    const q = query.trim().toUpperCase()
    return sortRows(rows.filter((r) => q === '' || r.sym.symbol.includes(q) || r.sym.symbol.replace('_', '/').includes(q)), sort.key, sort.dir)
  }, [rows, query, sort])

  const hasMark = rows.some((r) => r.stats.mark.status === 'ok')
  const hasFunding = rows.some((r) => r.stats.funding.status === 'ok')
  const allOff = rows.length > 0 && rows.every((r) => r.stats.ticker.status === 'off')
  const someStale = rows.some((r) => r.stats.ticker.status === 'stale')
  const note = allOff ? t('markets.offNote') : someStale ? t('markets.staleNote') : null

  const labels: Record<SortKey, string> = { symbol: t('markets.symbol'), last: t('markets.last'), change: t('markets.change'), volume: t('markets.volume'), turnover: t('markets.turnover') }
  const toggle = (key: SortKey) => setSort((s) => (s.key === key ? { key, dir: s.dir === 'asc' ? 'desc' : 'asc' } : { key, dir: key === 'symbol' ? 'asc' : 'desc' }))
  const ariaSort = (key: SortKey) => (sort.key === key ? (sort.dir === 'asc' ? 'ascending' : 'descending') : 'none')
  const Th = ({ k, right = true }: { k: SortKey; right?: boolean }) => (
    <th scope="col" className={cx(right && 'r')} aria-sort={ariaSort(k)}>
      <button type="button" className="mk-sort" onClick={() => toggle(k)} aria-label={t('markets.sortBy', { column: labels[k] })}>
        {labels[k]}
        {sort.key === k && <span aria-hidden="true">{sort.dir === 'asc' ? ' ▲' : ' ▼'}</span>}
      </button>
    </th>
  )

  return (
    <div className="mk">
      <div className="ui-filters mk-filters">
        <TextInput label={t('markets.search')} placeholder={t('markets.searchPlaceholder')} value={query} onChange={(e) => setQuery(e.target.value)} />
        {/* 手机上表头是卡片、没有可点的列头：用下拉选排序 */}
        <div className="mk-sortsel">
          <Select<SortKey>
            label={t('markets.sortBy', { column: '' }).trim()}
            value={sort.key}
            onChange={(k) => setSort({ key: k, dir: k === 'symbol' ? 'asc' : 'desc' })}
            options={(Object.keys(labels) as SortKey[]).map((k) => ({ value: k, label: labels[k] }))}
          />
        </div>
        {note !== null && (
          <Tooltip content={note}>
            <button type="button" className="tk-note" aria-label={note}><Icon name="info" /></button>
          </Tooltip>
        )}
      </div>
      <table className="ui-table mk-table" aria-label={t('markets.list')}>
        <thead>
          <tr>
            <Th k="symbol" right={false} />
            <Th k="last" />
            <Th k="change" />
            <Th k="volume" />
            <Th k="turnover" />
            {hasMark && <th scope="col" className="r">{t('markets.mark')}</th>}
            {hasFunding && <th scope="col" className="r">{t('markets.funding')}</th>}
          </tr>
        </thead>
        <tbody>
          {shown.map((r) => {
            const tk = okOf(r.stats.ticker)
            const mark = okOf(r.stats.mark)
            const f = okOf(r.stats.funding)
            const pct = tk === null ? null : formatFixed(truncateScale(tk.changePct.value, tk.changePct.scale, 2), 2)
            const dir = pct === null ? undefined : directionOf(pct) // 颜色跟着显示出来的涨跌幅走（截断成 0.00 就不着色）
            return (
              <tr key={r.sym.symbol} className="mk-row" onClick={() => void navigate(tradePath(r.sym.symbol))}>
                <td data-label={labels.symbol} className="mk-symbol">
                  <Link to={tradePath(r.sym.symbol)} aria-label={t('markets.open', { symbol: r.sym.symbol.replace('_', '/') })} onClick={(e) => e.stopPropagation()}>
                    {r.sym.symbol.replace('_', '/')}
                  </Link>
                </td>
                <td data-label={labels.last} className="r num">
                  <Num value={tk === null ? null : formatFixed(tk.last.value, tk.last.scale)} direction={dir} />
                </td>
                <td data-label={labels.change} className="r num">
                  <Num value={pct} signed direction={dir} suffix="%" />
                </td>
                <td data-label={labels.volume} className="r num">
                  {tk === null ? dash : <Tooltip content={formatAmount(tk.volume.value, tk.volume.scale)}><span tabIndex={0}>{formatCompact(tk.volume.value, tk.volume.scale)}</span></Tooltip>}
                </td>
                <td data-label={labels.turnover} className="r num">
                  {tk === null ? dash : (() => {
                    if (tk.quoteVolume === null) return dash
                    const q = inAssetScale(tk.quoteVolume, assetScale?.(quoteOf(r.sym)))
                    return <Tooltip content={formatAmount(q.value, q.scale)}><span tabIndex={0}>{formatCompact(q.value, q.scale)}</span></Tooltip>
                  })()}
                </td>
                {hasMark && <td data-label={t('markets.mark')} className="r num">{mark === null ? dash : formatReferencePrice(mark.mark, r.sym.priceScale)}</td>}
                {hasFunding && <td data-label={t('markets.funding')} className="r num">{f?.settled == null ? dash : formatRate(f.settled)}</td>}
              </tr>
            )
          })}
        </tbody>
      </table>
      {shown.length === 0 && <EmptyState>{t('markets.noMatch')}</EmptyState>}
    </div>
  )
}
