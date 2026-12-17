import { rust } from '../../api/rust/http'
import { getPositions, type Position, type PositionsView } from '../../api/accountRead'
import { lookupOrderById } from '../../api/orders'
import { getRiskParams, type MarketOrderRules } from '../../api/riskParams'
import { placeOrder, type PlaceOrderInput } from '../../api/trading'
import type { OrderView, SymbolInfo } from '../../api/types'
import { CODE, codeOf, hasUnknownWriteOutcome, newIdempotencyKey } from '../../shared/errors/errors'
import { rescale } from './orderMath'

type Result =
  | { kind: 'changed' | 'unavailable' | 'notFlat' }
  | { kind: 'accepted' | 'reversed'; id: string }
  | { kind: 'closeIncomplete' | 'openIncomplete'; order: OrderView }
  | { kind: 'closeUnknown' | 'openUnknown'; id: string }
  | { kind: 'closeRejected' | 'openRejected'; error: unknown; clientId: string }

const CONFIRM_MS = 5500
const POLL_MS = 250

function pause(signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve()
    const done = () => {
      clearTimeout(timer)
      signal.removeEventListener('abort', done)
      resolve()
    }
    const timer = setTimeout(done, POLL_MS)
    signal.addEventListener('abort', done, { once: true })
  })
}

async function observe<T>(signal: AbortSignal, read: () => Promise<T | null>): Promise<T | null> {
  while (!signal.aborted) {
    const ready = await read().catch(() => null)
    if (ready !== null && !signal.aborted) return ready
    await pause(signal)
  }
  return null
}

const terminal = (order: OrderView) => order.status === 'ORDER_STATUS_FILLED' || order.status === 'ORDER_STATUS_CANCELED' || order.status === 'ORDER_STATUS_REJECTED'
const filled = (order: OrderView, qty: bigint) => order.status === 'ORDER_STATUS_FILLED' && order.qty === qty && order.filledQty === qty
const signedQty = (p: Position, sym: SymbolInfo) => rescale(p.net, sym.qtyScale)
const exactQty = (p: Position, sym: SymbolInfo) => rescale({ value: signedQty(p, sym), scale: sym.qtyScale }, p.net.scale) === p.net.value
const current = (v: PositionsView, base: PositionsView) => v.account === base.account && v.incarnation === base.incarnation
const tradable = (v: PositionsView, opens: boolean) => !v.stale && !v.liquidating && (!opens || !v.status.includes('no_trade'))

export async function runPositionAction({
  token, sym, position, view, reverse, marketRules, allowed, signal,
}: {
  token: string
  sym: SymbolInfo
  position: Position
  view: PositionsView
  reverse: boolean
  marketRules: MarketOrderRules | undefined
  allowed: () => boolean
  signal: AbortSignal
}): Promise<Result> {
  const preflight = AbortSignal.any([signal, AbortSignal.timeout(CONFIRM_MS)])
  const mode = position.mode
  if (rust && (reverse || (mode !== 'isolated' && mode !== 'cross'))) return { kind: 'unavailable' }
  const rules = rust ? undefined : marketRules ?? await getRiskParams(token, sym.symbol, preflight)
    .then((params) => params.items.find((i) => i.symbol === sym.symbol)?.marketOrder, () => undefined)
  const net = signedQty(position, sym)
  const qty = net < 0n ? -net : net
  if (!exactQty(position, sym) || qty === 0n) return { kind: 'unavailable' }
  if (rust) {
    if (sym.stepSize <= 0n || qty < sym.minQty || qty % sym.stepSize !== 0n) return { kind: 'unavailable' }
  } else if (!rules || rules.qtyStep.scale !== sym.qtyScale ||
      qty < rules.minQty.value || qty > rules.maxQty.value || qty % rules.qtyStep.value !== 0n) return { kind: 'unavailable' }

  const base = await getPositions(token, preflight).catch(() => null)
  const row = base?.positions.find((p) => p.symbol === sym.symbol && p.mode === mode)
  if (!base || !row || !current(base, view) || base.acctSeq < view.acctSeq || !tradable(base, reverse) ||
      row.instrumentId !== position.instrumentId || row.mode !== position.mode || !exactQty(row, sym) || signedQty(row, sym) !== net) return { kind: 'changed' }
  if (!allowed() || signal.aborted) return { kind: 'unavailable' }

  const orderInput = {
    ...(rust ? { marginMode: mode === 'isolated' ? 'isolated' as const : 'cross' as const } : {}),
    symbol: sym.symbol, side: net > 0n ? 'SIDE_SELL' : 'SIDE_BUY', type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC',
    price: null, qty, priceScale: sym.priceScale, qtyScale: sym.qtyScale,
  } as const
  const submit = async (input: PlaceOrderInput) => {
    const receipt = await placeOrder(token, input, AbortSignal.any([signal, AbortSignal.timeout(CONFIRM_MS)]))
    if (receipt.clientOrderId !== input.clientOrderId || receipt.exchOrderId <= 0n) throw new Error('Unexpected placement receipt')
    return receipt.exchOrderId
  }
  const settle = (id: bigint, clientId: string) => {
    const deadline = AbortSignal.any([signal, AbortSignal.timeout(CONFIRM_MS)])
    return observe(deadline, async () => {
      const order = await lookupOrderById(token, id, deadline)
      return order.exchOrderId === id && order.clientOrderId === clientId && order.symbol === sym.symbol && terminal(order) ? order : null
    })
  }
  const unknown = (e: unknown) => codeOf(e) === CODE.outcomeUnconfirmed || hasUnknownWriteOutcome(e)
  const key = newIdempotencyKey()
  const closeClientId = rust ? `web-${key.replaceAll('-', '').slice(0, 28)}` : `web-${key}`
  let closeId: bigint
  try {
    closeId = await submit({ ...orderInput, clientOrderId: closeClientId, reduceOnly: true })
  } catch (error) {
    return unknown(error) ? { kind: 'closeUnknown', id: closeClientId } : { kind: 'closeRejected', error, clientId: closeClientId }
  }
  if (!reverse) return { kind: 'accepted', id: closeId.toString() }

  const close = await settle(closeId, closeClientId)
  if (close === null) return { kind: 'closeUnknown', id: closeId.toString() }
  if (!filled(close, qty)) return { kind: 'closeIncomplete', order: close }

  const deadline = AbortSignal.any([signal, AbortSignal.timeout(CONFIRM_MS)])
  const flat = await observe(deadline, async () => {
    if (!allowed()) return false
    const v = await getPositions(token, deadline)
    if (!current(v, base)) return false
    if (!tradable(v, true) || v.acctSeq <= base.acctSeq) return null
    const positionNow = v.positions.find((p) => p.symbol === sym.symbol)
    if (!positionNow || positionNow.net.value === 0n) return true
    return (positionNow.net.value > 0n) === (net > 0n) ? null : false
  })
  if (flat !== true || !allowed() || signal.aborted) return { kind: 'notFlat' }

  const openClientId = `web-${newIdempotencyKey()}`
  let openId: bigint
  try {
    openId = await submit({ ...orderInput, clientOrderId: openClientId, reduceOnly: false })
  } catch (error) {
    return unknown(error) ? { kind: 'openUnknown', id: openClientId } : { kind: 'openRejected', error, clientId: openClientId }
  }
  const opened = await settle(openId, openClientId)
  if (opened === null) return { kind: 'openUnknown', id: openId.toString() }
  return filled(opened, qty) ? { kind: 'reversed', id: openId.toString() } : { kind: 'openIncomplete', order: opened }
}
