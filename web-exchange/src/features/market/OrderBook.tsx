// 盘口：卖盘在上、买盘在下，中间是最新价与价差；每档三列（价格、数量、累计量），深度条按累计量画。
// 点价格把它带入下单区（经交易页上下文的 pickPrice，两个包不互相引用）。聚合步长由外面的 BookSlot 选好并聚合好再传进来。
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { depthBasisPoints, type AggLadder, type AggLevel } from '../../api/book'
import { formatBasisPoints, formatFixed } from '../../shared/format/fixed'
import type { SymbolInfo } from '../../api/types'
import { baseOf, quoteOf } from './symbolNames'
import { cx } from '../../shared/ui'

function Row({ level, side, maxTotal, sym, onPick }: { level: AggLevel; side: 'ask' | 'bid'; maxTotal: bigint; sym: SymbolInfo; onPick: (price: bigint) => void }) {
  const width = formatBasisPoints(depthBasisPoints(level.total, maxTotal))
  return (
    <button type="button" className={`book-row ${side}`} onClick={() => onPick(level.price)}>
      <span className="depth" style={{ width }} />
      <span className="px">{formatFixed(level.price, sym.priceScale)}</span>
      <span className="qty">{formatFixed(level.qty, sym.qtyScale)}</span>
      <span className="tot">{formatFixed(level.total, sym.qtyScale)}</span>
    </button>
  )
}

export function OrderBook({ ladder, sym, lastPrice, onPick }: { ladder: AggLadder; sym: SymbolInfo; lastPrice: bigint | null; onPick: (price: bigint) => void }) {
  const { t } = useTranslation('market')
  const { t: tc } = useTranslation()
  const bestAsk = ladder.asks.at(-1)
  const bestBid = ladder.bids[0]
  const spread = bestAsk && bestBid ? bestAsk.price - bestBid.price : null
  // 最新价相对上一次的方向：只给颜色与箭头，不影响别的
  const prev = useRef<bigint | null>(null)
  const [dir, setDir] = useState<'up' | 'down' | 'flat'>('flat')
  useEffect(() => {
    if (lastPrice === null) return
    if (prev.current !== null && lastPrice !== prev.current) setDir(lastPrice > prev.current ? 'up' : 'down')
    prev.current = lastPrice
  }, [lastPrice])
  const empty = ladder.asks.length === 0 && ladder.bids.length === 0
  return (
    <section className="panel book" aria-label={t('book.title')}>
      <div className="book-cols">
        <span>{t('book.price', { quote: quoteOf(sym) })}</span>
        <span>{t('book.qty')}</span>
        <span title={t('book.totalHint')}>{t('book.total', { base: baseOf(sym) })}</span>
      </div>
      {empty && <p className="empty">{t('book.empty')}</p>}
      <div className="book-side" role="group" aria-label={t('book.asks')}>
        {ladder.asks.map((l) => <Row key={l.price} level={l} side="ask" maxTotal={ladder.maxTotal} sym={sym} onPick={onPick} />)}
      </div>
      <div className="book-mid">
        <strong className={cx('num', dir === 'up' && 'up', dir === 'down' && 'down')}>
          {lastPrice === null ? tc('state.dash') : formatFixed(lastPrice, sym.priceScale)}
          {lastPrice !== null && dir !== 'flat' && <span className="tk-arrow" aria-hidden="true">{dir === 'up' ? '▲' : '▼'}</span>}
        </strong>
        <span className="muted num">{t('book.spread', { value: spread === null ? tc('state.dash') : formatFixed(spread, sym.priceScale) })}</span>
      </div>
      <div className="book-side" role="group" aria-label={t('book.bids')}>
        {ladder.bids.map((l) => <Row key={l.price} level={l} side="bid" maxTotal={ladder.maxTotal} sym={sym} onPick={onPick} />)}
      </div>
    </section>
  )
}
