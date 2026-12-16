// 首页的实时行情：展示合约目录中前几个合约的 24 小时统计。
// 数字都是定点数（不经过 number）；没有行情（本环境没有 24 小时统计、或暂时无法确认）时显示「—」并给一句平静的说明。
import type { ReactNode } from 'react'
import { Arrow, AssetMark } from './icons'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import type { Ticker24h } from '../../api/market'
import type { MarketStats } from '../../app/data/useTickerTable'
import { PATHS, tradePath } from '../../app/paths'
import { formatFixed } from '../../shared/format/fixed'
import { formatCompact, truncateScale } from '../../shared/format/number'
import { directionOf, Num, StateView, type DataState, type Direction } from '../../shared/ui'

export interface HomeRow {
  symbol: string
  stats: MarketStats
}

const tickerOf = (r: HomeRow): Ticker24h | null => (r.stats.ticker.status === 'ok' ? r.stats.ticker.value : null)

const nameOf = (symbol: string): string => symbol.replace('_', '/')

/** 最新价（定宽）、涨跌幅（两位小数向零截断，颜色跟着显示出来的数走）、成交量（缩写）。 */
function cells(r: HomeRow): { last: string | null; pct: string | null; dir: Direction | undefined; volume: string | null } {
  const tk = tickerOf(r)
  if (tk === null) return { last: null, pct: null, dir: undefined, volume: null }
  const pct = formatFixed(truncateScale(tk.changePct.value, tk.changePct.scale, 2), 2)
  return { last: formatFixed(tk.last.value, tk.last.scale), pct, dir: directionOf(pct), volume: formatCompact(tk.volume.value, tk.volume.scale) }
}

/** 一句说明：整个环境都没有 24 小时行情，或有的合约暂时无法确认。 */
function useNote(rows: readonly HomeRow[]): string | null {
  const { t } = useTranslation('home')
  if (rows.length > 0 && rows.every((r) => r.stats.ticker.status === 'off')) return t('market.offNote')
  if (rows.some((r) => r.stats.ticker.status === 'stale')) return t('market.staleNote')
  return null
}

/** 合约列表（合约表的前几个，不宣称热度）：点行进交易页；每行一个链接，链接名取自行内的合约、价格、涨跌与成交量。手机上同样是一行，只是隐去成交量那一列。 */
export function MarketList({ rows, state, children }: { children: ReactNode; rows: readonly HomeRow[]; state: DataState }) {
  const { t } = useTranslation('home')
  const note = useNote(rows)
  return (
    <section className="hm-section" aria-labelledby="hm-market-title">
      {rows.length > 0 && (
        <ul className="hm-market-strip" aria-label={t('live.summary')}>
          {rows.slice(0, 3).map((row) => {
            const c = cells(row)
            return (
              <li key={row.symbol}>
                <Link to={tradePath(row.symbol)}>
                  <strong><AssetMark symbol={row.symbol} />{nameOf(row.symbol)}</strong>
                  <Arrow />
                  <span className="hm-strip-quote">
                    <Num value={c.last} />
                    <Num value={c.pct} direction={c.dir} signed suffix="%" />
                  </span>
                </Link>
              </li>
            )
          })}
        </ul>
      )}
      <header className="hm-section-head">
        <div>
          <h2 id="hm-market-title">{t('live.title')}</h2>
          <p className="muted">{t('market.description')}</p>
        </div>
        <Link to={PATHS.markets} className="hm-more">{t('market.viewAll')} <Arrow /></Link>
      </header>
      <div className="hm-market-grid">
        <div className="hm-contracts">
          <StateView state={state.kind === 'ready' && rows.length === 0 ? { kind: 'empty', message: t('live.empty') } : state} skeletonRows={5}>
            {note !== null && <p className="muted hm-note">{note}</p>}
            <div className="hm-card">
              <div className="hm-row hm-row-head" aria-hidden="true">
                <span>{t('market.contract')}</span>
                <span className="r">{t('market.last')}</span>
                <span className="r">{t('market.change')}</span>
                <span className="r hm-col-volume">{t('market.volume')}</span>
              </div>
              <ul className="hm-rows" aria-label={t('market.list')}>
                {rows.map((r) => {
                  const c = cells(r)
                  return (
                    <li key={r.symbol}>
                      <Link to={tradePath(r.symbol)} className="hm-row">
                        <strong>{nameOf(r.symbol)}</strong>
                        <Num value={c.last} direction={c.dir} className="r" />
                        <Num value={c.pct} signed direction={c.dir} suffix="%" className="r" />
                        <Num value={c.volume} className="r hm-col-volume" />
                      </Link>
                    </li>
                  )
                })}
              </ul>
            </div>
          </StateView>
        </div>
        {children}
      </div>
    </section>
  )
}
