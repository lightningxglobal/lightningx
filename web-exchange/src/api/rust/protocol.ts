import type { SymbolInfo, WsFrame, PriceLevel } from '../types'
import { parseWireDecimal } from '../../shared/format/fixed'

const decoder = new TextDecoder('utf-8', { fatal: true })
const text = (b: ArrayBuffer, start: number, n: number) => decoder.decode(new Uint8Array(b, start, n)).replace(/\0+$/, '')
export const symbolOf = (b: ArrayBuffer) =>
  text(b, ({ 20: 33, 21: 9, 22: 1, 23: 1 } as Record<number, number>)[new DataView(b).getUint8(0)] ?? 1, 8)
export const maxBookAgeUs = 2_000_000n

// Gateway prices and quantities are f64. Convert only display values to the instrument grid.
export function fixed(value: number, scale: number) {
  if (!Number.isFinite(value) || value < 0) throw new Error('Invalid market value')
  return parseWireDecimal(value.toFixed(scale))
}
export function publicEvent(b: ArrayBuffer, s: SymbolInfo, now: bigint): WsFrame | null {
  const v = new DataView(b)
  const symbol = symbolOf(b)
  if (symbol !== s.symbol) return null
  const price = (offset: number) => fixed(v.getFloat64(offset, true), s.priceScale)
  const qty = (offset: number) => fixed(v.getFloat64(offset, true), s.qtyScale)
  if (v.getUint8(0) === 20) {
    const side = v.getUint8(17)
    if (b.byteLength !== 49 || (side !== 1 && side !== 2)) throw new Error('Invalid trade')
    const trade = {
      tradeId: v.getBigUint64(41, true),
      price: price(1),
      qty: qty(9),
      takerSide: side === 1 ? ('SIDE_BUY' as const) : ('SIDE_SELL' as const),
    }
    return {
      kind: 'trade',
      symbol,
      trade,
      event: { symbol, seqNo: trade.tradeId, tsNs: v.getBigUint64(25, true) * 1000n, body: { case: 'trade', value: trade } },
    }
  }
  if (v.getUint8(0) !== 21) return null
  const stamp = v.getBigUint64(1, true)
  const bids = v.getUint16(17, true),
    asks = v.getUint16(19, true)
  if (b.byteLength !== 25 + 16 * (bids + asks)) throw new Error('Invalid depth')
  if (stamp < now - maxBookAgeUs || stamp > now + maxBookAgeUs) return null
  let offset = 25
  const levels = (count: number) => {
    const rows: PriceLevel[] = []
    for (let i = 0; i < count; i++, offset += 16) rows.push({ price: price(offset), qty: qty(offset + 8) })
    return rows
  }
  const delta = { bids: levels(bids), asks: levels(asks) }
  return {
    kind: 'depth',
    symbol,
    frameType: 'snapshot',
    depthSeq: stamp,
    prevDepthSeq: null,
    delta,
    event: { symbol, seqNo: stamp, tsNs: stamp * 1000n, body: { case: 'bookDelta', value: delta } },
  }
}

const statuses = ['', 'pending', 'open', 'partially_filled', 'filled', 'canceled', 'rejected', 'untriggered']
export function orderEvent(b: ArrayBuffer) {
  const v = new DataView(b)
  const n = v.getUint8(11)
  const status = statuses[v.getUint8(9)]
  const filled = v.getFloat64(17, true)
  if (v.getUint8(0) !== 6 || n > 32 || b.byteLength !== 49 + n || !status || !Number.isFinite(filled) || filled < 0)
    throw new Error('Invalid order update')
  const mode = v.getUint8(12)
  const version = v.getUint8(13)
  if (!(version === 0 && mode === 0) && !(version === 1 && (mode === 1 || mode === 2)))
    throw new Error('Invalid order margin mode')
  const marginMode: 'cross' | 'isolated' | undefined = mode === 1 ? 'cross' : mode === 2 ? 'isolated' : undefined
  return { marginMode, id: v.getBigUint64(1, true).toString(), client: text(b, 49, n), status, filled, reason: v.getUint8(10) }
}

// The gateway accepts JSON integers. Never round a 64-bit ID through a JS number.
export function cancelFrame(id: string) {
  if (!/^[1-9][0-9]{0,18}$/.test(id) || BigInt(id) > 9223372036854775807n) throw new Error('Invalid order ID')
  return '{"type":"batch_cancel","order_ids":[' + id + ']}'
}

export function batchResult(b: ArrayBuffer) {
  const v = new DataView(b)
  if (b.byteLength !== 49 || v.getUint16(17, true) !== 1) throw new Error('Expected one order result')
  return {
    batch: text(b, 1, 16),
    id: v.getBigUint64(33, true).toString(),
    rejected: v.getUint8(41) === 6,
    reason: v.getUint8(42),
  }
}
