import type { BookDelta, MatchEvent, PriceLevel } from './types'

/** 盘口：价 -> 量。 */
export interface Book {
  bids: Map<bigint, bigint>
  asks: Map<bigint, bigint>
}

export function emptyBook(): Book {
  return { bids: new Map(), asks: new Map() }
}

function applySide(side: Map<bigint, bigint>, levels: PriceLevel[]): void {
  for (const { price, qty } of levels) {
    // qty 是该价位的新绝对量（不是增量）；"0" 表示该档被清空
    if (qty === 0n) side.delete(price)
    else side.set(price, qty)
  }
}

export function applyBookDelta(book: Book, delta: BookDelta): Book {
  const next: Book = { bids: new Map(book.bids), asks: new Map(book.asks) }
  applySide(next.bids, delta.bids)
  applySide(next.asks, delta.asks)
  return next
}

/** 在底图上按 seq_no 顺序叠加某合约的 book_delta；同一个 seq_no 只应用一次（book_delta.json 与事件流里是同一条）。 */
export function buildBook(base: Book, events: MatchEvent[], symbol: string): Book {
  const deltas = events
    .filter((e) => e.symbol === symbol && e.body.case === 'bookDelta')
    .sort((a, b) => (a.seqNo < b.seqNo ? -1 : a.seqNo > b.seqNo ? 1 : 0))
  let book = base
  let last: bigint | null = null
  for (const e of deltas) {
    if (e.body.case !== 'bookDelta' || e.seqNo === last) continue
    last = e.seqNo
    book = applyBookDelta(book, e.body.value)
  }
  return book
}

export interface Ladder {
  /** 卖盘，价格从高到低（最优卖价在最后，贴近价差行）。 */
  asks: PriceLevel[]
  /** 买盘，价格从高到低（最优买价在最前）。 */
  bids: PriceLevel[]
  maxQty: bigint
}

export function toLadder(book: Book, depth: number): Ladder {
  const side = (m: Map<bigint, bigint>): PriceLevel[] =>
    [...m].map(([price, qty]) => ({ price, qty })).sort((a, b) => (a.price < b.price ? 1 : a.price > b.price ? -1 : 0))
  const bids = side(book.bids).slice(0, depth)
  const asks = side(book.asks).slice(-depth)
  let maxQty = 0n
  for (const l of [...bids, ...asks]) if (l.qty > maxQty) maxQty = l.qty
  return { asks, bids, maxQty }
}

/** 深度条宽度，单位基点（0..10000），纯 bigint 运算。 */
export function depthBasisPoints(qty: bigint, maxQty: bigint): bigint {
  return maxQty === 0n ? 0n : (qty * 10000n) / maxQty
}

export interface AggLevel {
  price: bigint
  qty: bigint
  /** 从最优价累计到本档的量（深度条按它画）。 */
  total: bigint
}

export interface AggLadder {
  /** 卖盘，价格从高到低（最优卖价在最后，贴近价差行）。 */
  asks: AggLevel[]
  /** 买盘，价格从高到低（最优买价在最前）。 */
  bids: AggLevel[]
  /** 两侧累计量的最大值。 */
  maxTotal: bigint
}

/**
 * 按价位步长聚合后的盘口：买盘向下取整、卖盘向上取整到步长的整数倍（所以聚合后买一永远低于卖一），同价位的量相加；
 * 每侧取离价差最近的 depth 档并算累计量。step 是最小变动价位的整数倍（1n = 不聚合）。全程 bigint。
 */
export function toAggregatedLadder(book: Book, step: bigint, depth: number): AggLadder {
  const group = (m: Map<bigint, bigint>, up: boolean): Map<bigint, bigint> => {
    const out = new Map<bigint, bigint>()
    for (const [price, qty] of m) {
      const rem = price % step
      const p = rem === 0n ? price : up ? price + (step - rem) : price - rem
      out.set(p, (out.get(p) ?? 0n) + qty)
    }
    return out
  }
  const sorted = (m: Map<bigint, bigint>, ascending: boolean) => [...m].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0) * (ascending ? 1 : -1))
  const cum = (rows: [bigint, bigint][]): AggLevel[] => {
    let total = 0n
    return rows.slice(0, depth).map(([price, qty]) => ({ price, qty, total: (total += qty) }))
  }
  const bids = cum(sorted(group(book.bids, false), false))
  const asksNearFirst = cum(sorted(group(book.asks, true), true))
  const maxTotal = [...bids, ...asksNearFirst].reduce((m, l) => (l.total > m ? l.total : m), 0n)
  return { asks: asksNearFirst.reverse(), bids, maxTotal }
}
