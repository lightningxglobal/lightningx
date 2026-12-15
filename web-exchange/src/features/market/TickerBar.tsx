// 行情条（交易页顶部一格）：合约切换、最新价、24 小时涨跌高低量、标记价、指数价、资金费率与结算倒计时。
// 纯展示：数据由 TickerSlot 取好传进来。取不到的显示「—」，并用一个小图标说明原因（不是整条报错，7.4）。
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import type { Dec, FetchFundingHistory, Ticker24h } from '../../api/market'
import type { SymbolInfo, TopOfBook } from '../../api/types'
import { formatFixed } from '../../shared/format/fixed'
import { formatAmount, formatCompact, formatPercent, formatReferencePrice, truncateScale } from '../../shared/format/number'
import { cx, directionOf, Icon, Num, Tooltip, type Direction } from '../../shared/ui'
import { FundingHistoryDialog } from './FundingHistoryDialog'
import { inAssetScale } from './symbolNames'
import type { MarketStats, Part } from './useMarketStats'

const okValue = <T,>(p: Part<T>): T | null => (p.status === 'ok' ? p.value : null)
const dec = (d: Dec | null): string | null => (d === null ? null : formatFixed(d.value, d.scale))

function weightedAverage(ticker: Ticker24h | null, priceScale: number): string | null {
  if (ticker === null || ticker.quoteVolume === null || ticker.volume.value <= 0n || ticker.quoteVolume.value < 0n) return null
  const { volume, quoteVolume } = ticker
  const shift = priceScale + volume.scale - quoteVolume.scale
  const numerator = truncateScale(quoteVolume.value, 0, Math.max(shift, 0))
  const denominator = truncateScale(volume.value, 0, Math.max(-shift, 0))
  return formatFixed(numerator / denominator, priceScale)
}

/** 资金费率四舍五入到百万分之一，换成百分比显示四位小数。 */
export function formatRate(d: Dec): string {
  const half = 10n ** BigInt(Math.max(0, d.scale - 6)) / 2n
  return formatPercent(d.value + (d.value < 0n ? -half : half), d.scale, 4)
}

/** 离结算还有多久：HH:MM:SS（超过 99 小时也照写）。已到点显示 00:00:00。 */
export function formatCountdown(remainingMs: bigint): string {
  const s = remainingMs <= 0n ? 0n : remainingMs / 1000n
  const p = (n: bigint) => n.toString().padStart(2, '0')
  return `${p(s / 3600n)}:${p((s / 60n) % 60n)}:${p(s % 60n)}`
}

/** 结算倒计时：用本地时钟按目标时刻每秒递减（不是轮询，不发请求）。 */
const localNowMs = (): bigint => BigInt(Date.now())

export function Countdown({ targetNs, nowMs = localNowMs }: { targetNs: bigint; nowMs?: () => bigint }) {
  const remaining = () => targetNs / 1_000_000n - nowMs()
  const [text, setText] = useState(() => formatCountdown(remaining()))
  useEffect(() => {
    const tick = () => setText(formatCountdown(targetNs / 1_000_000n - nowMs()))
    tick()
    const id = setInterval(tick, 1000)
    return () => clearInterval(id)
  }, [targetNs, nowMs])
  return <span className="num">{text}</span>
}

function Stat({ label, children, pri }: { label: string; children: React.ReactNode; pri?: 1 }) {
  return (
    <div className="tk-stat" data-pri={pri}>
      <span className="tk-label">{label}</span>
      <span className="tk-val">{children}</span>
    </div>
  )
}

export interface TickerBarProps {
  sym: SymbolInfo
  symbols: readonly SymbolInfo[]
  onSelect: (symbol: string) => void
  /** 推送／成交里的最新价；24 小时行情没有时用它。 */
  livePrice: bigint | null
  tob: TopOfBook | null
  stats: MarketStats
  /** 上一 UTC 日的有效收盘价，使用合约价格精度。 */
  previousClose?: bigint | null
  /** 取资金费率历史的函数；不给就没有「历史」入口。 */
  fundingHistory?: FetchFundingHistory
  /** 计价币在币种目录里的小数位（目录没到或没有这个币为 null／不给）：成交额按它显示。 */
  quoteScale?: number | null
}

export function TickerBar({ sym, symbols, onSelect, livePrice, tob, stats, previousClose = null, fundingHistory, quoteScale }: TickerBarProps) {
  const { t } = useTranslation('market')
  const { t: tc } = useTranslation()
  const dash = tc('state.dash')
  const [historyOpen, setHistoryOpen] = useState(false)
  const [base = '', quote = ''] = sym.symbol.split('_')
  const tk = okValue(stats.ticker)
  const vwap = weightedAverage(tk, sym.priceScale)
  const mark = okValue(stats.mark)
  const index = okValue(stats.index)
  const funding = okValue(stats.funding)
  const settledRate = funding?.settled == null ? null : formatRate(funding.settled)
  const predictedRate = funding?.predicted == null ? null : formatRate(funding.predicted)
  const historyLabel = t('ticker.fundingHistoryAria', { symbol: sym.symbol.replace('_', '/') })
  const historyButton = fundingHistory === undefined ? null : (
    <button
      type="button"
      className={cx('tk-hist', settledRate !== null && 'tk-hist-rate')}
      aria-label={settledRate === null ? historyLabel : `${historyLabel} ${settledRate}`}
      onClick={() => setHistoryOpen(true)}
    >
      {settledRate ?? t('ticker.fundingHistory')}
    </button>
  )

  const lastDec: Dec | null = tk !== null ? tk.last : livePrice !== null && livePrice !== 0n ? { value: livePrice, scale: sym.priceScale } : null
  // 与上一次不同的最新价才改箭头：涨 ▲、跌 ▼，没变化保持上一个方向
  const prev = useRef<bigint | null>(null)
  const [tick, setTick] = useState<Direction>('flat')
  const lastValue = lastDec?.value ?? null
  // 换合约：上一个合约的价格不能拿来比较
  useEffect(() => {
    prev.current = null
    setTick('flat')
  }, [sym.symbol])
  useEffect(() => {
    if (lastValue === null) return
    if (prev.current !== null && lastValue !== prev.current) setTick(lastValue > prev.current ? 'up' : 'down')
    prev.current = lastValue
  }, [lastValue])

  const changeScale = Math.max(lastDec?.scale ?? 0, sym.priceScale)
  const close = previousClose === null ? null : truncateScale(previousClose, sym.priceScale, changeScale)
  const daily = lastDec === null || close === null || close <= 0n ? null : {
    close,
    change: truncateScale(lastDec.value, lastDec.scale, changeScale) - close,
  }
  const change = daily === null ? null : formatFixed(daily.change, changeScale)
  const dir: Direction = daily === null ? tick : directionOf(daily.change.toString())
  const show = (v: bigint | undefined) => (v === undefined || v === 0n ? dash : formatFixed(v, sym.priceScale))

  const note = stats.ticker.status === 'off' ? t('ticker.offNote') : [stats.ticker, stats.mark, stats.index, stats.funding].some((p) => p.status === 'stale') ? t('ticker.staleNote') : null

  return (
    <div className="ticker-bar" data-testid="ticker-bar">
      <nav className="symbols" aria-label={tc('tradePage.symbolList')}>
        {symbols.map((s) => (
          <button key={s.symbol} type="button" className={s.symbol === sym.symbol ? 'on' : ''} onClick={() => onSelect(s.symbol)}>
            {s.symbol.replace('_', '/')}
          </button>
        ))}
      </nav>
      <div className="ticker">
        <span className="muted tk-label">{t('ticker.last')}</span>
        <strong className={cx('num', 'tk-last', dir === 'up' && 'up', dir === 'down' && 'down')}>{lastDec === null ? dash : dec(lastDec)}</strong>
        {tick !== 'flat' && lastDec !== null && (
          <span className={cx('tk-arrow', tick === 'up' ? 'up' : 'down')} aria-label={t(tick === 'up' ? 'ticker.tickUp' : 'ticker.tickDown')} role="img">
            {tick === 'up' ? '▲' : '▼'}
          </span>
        )}
        <span className="tk-chg">
          <span className="tk-label">{t('ticker.dailyChange')}</span>
          <Num value={change} direction={dir} signed className="tk-chg-abs" />
          {daily !== null && <Num value={formatFixed(daily.change * 10_000n / daily.close, 2)} direction={dir} signed suffix="%" className="tk-chg-pct" />}
        </span>
        <span className="tob num" aria-label={t('ticker.tob')}>
          {t('ticker.tobLine', { bid: show(tob?.bidPrice), ask: show(tob?.askPrice) })}
        </span>
      </div>
      <div className="tk-stats" role="group" aria-label={t('ticker.stats')}>
        <Stat label={t('ticker.high')} pri={1}><Num value={tk === null ? null : dec(tk.high)} /></Stat>
        <Stat label={t('ticker.low')} pri={1}><Num value={tk === null ? null : dec(tk.low)} /></Stat>
        <Stat label={t('ticker.volume', { base })} pri={1}>
          {tk === null ? <Num value={null} /> : (
            <Tooltip content={formatAmount(tk.volume.value, tk.volume.scale)}>
              <span className="num" tabIndex={0}>{formatCompact(tk.volume.value, tk.volume.scale)}</span>
            </Tooltip>
          )}
        </Stat>
        <Stat label={t('ticker.quoteVolume', { quote })}>
          {tk === null ? <Num value={null} /> : (() => {
            if (tk.quoteVolume === null) return <Num value={null} />
            const q = inAssetScale(tk.quoteVolume, quoteScale)
            return (
              <Tooltip content={formatAmount(q.value, q.scale)}>
                <span className="num" tabIndex={0}>{formatCompact(q.value, q.scale)}</span>
              </Tooltip>
            )
          })()}
        </Stat>
        <Stat label={t('ticker.mark')}><Num value={mark === null ? null : formatReferencePrice(mark.mark, sym.priceScale)} /></Stat>
        <Stat label={t('ticker.index')}><Num value={index === null ? null : formatReferencePrice(index, sym.priceScale)} /></Stat>
        <Stat label={funding?.partial ? t('ticker.partialFunding', { label: t('ticker.funding') }) : t('ticker.funding')}>
          {historyButton !== null && settledRate !== null ? (
            <span className="num">{historyButton}{` / ${predictedRate ?? dash}`}</span>
          ) : (
            <>
              {historyButton}
              <Num value={settledRate === null && predictedRate === null ? null : t('ticker.fundingValue', { settled: settledRate ?? dash, predicted: predictedRate ?? dash })} />
            </>
          )}
        </Stat>
        <Stat label={t('ticker.countdown')}>
          {funding?.nextSettlementNs == null ? <Num value={null} /> : <Countdown targetNs={funding.nextSettlementNs} />}
        </Stat>
        <Stat label={t('ticker.vwap', { quote })}>
          {vwap === null ? <Num value={null} /> : (
            <Tooltip content={t('ticker.vwapHint')}>
              <span className="num" tabIndex={0}>{`≈${vwap}`}</span>
            </Tooltip>
          )}
        </Stat>
      </div>
      {fundingHistory !== undefined && <FundingHistoryDialog settledAtNs={funding?.settledAtNs} symbol={sym.symbol} open={historyOpen} onOpenChange={setHistoryOpen} fetchPage={fundingHistory} />}
      {note !== null && (
        <div className="tk-notes">
          {note !== null && (
            <Tooltip content={note}>
              <button type="button" className="tk-note" aria-label={note}><Icon name="info" /></button>
            </Tooltip>
          )}
        </div>
      )}
    </div>
  )
}
