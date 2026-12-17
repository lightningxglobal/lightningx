import { LiveOrders } from './live'
import type { OrderView } from '../types'
export class Refused extends Error {}
export function openRows(token: string, rows: OrderView[], symbol?: string) {
  return active?.token === token ? active.live.merge(rows, symbol) : rows
}
import { currentToken } from '../session'
import { formatFixed } from '../../shared/format/fixed'
import type { PlaceOrderInput } from '../trading'
import { batchResult, orderEvent, cancelFrame } from './protocol'
import { orders } from './views'

type Pending = { resolve: (id: bigint) => void; reject: (e: Error) => void }
let active: PrivateFeed | undefined
const listeners = new Set<() => void>()
function notify() {
  for (const f of listeners) f()
}
export function onChange(f: () => void) {
  listeners.add(f)
  return () => {
    listeners.delete(f)
  }
}
export function connected() {
  return !!active?.ready
}
export function feed(token: string) {
  if (!active?.ready || active.token !== token) throw new Error('Private stream disconnected')
  return active
}
export function connect(token: string, lost: () => void) {
  const client = new PrivateFeed(token, lost)
  active = client
  client.open()
  return () => {
    if (active === client) active = undefined
    client.stop()
  }
}
class PrivateFeed {
  live = new LiveOrders()
  ready = false
  private socket?: WebSocket
  private retry?: ReturnType<typeof setTimeout>
  private pending = new Map<string, Pending>()
  private cancels: Pending[] = []
  constructor(
    readonly token: string,
    private lost: () => void,
  ) {}
  open() {
    const url = new URL('/api/pri/v1/ws', location.href)
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:'
    const s = new WebSocket(url)
    this.socket = s
    s.binaryType = 'arraybuffer'
    s.onopen = () => s.send(JSON.stringify({ type: 'auth', token: currentToken(this.token) }))
    s.onmessage = ({ data: b }: { data: ArrayBuffer }) => {
      if (active !== this || s !== this.socket) return
      try {
        const v = new DataView(b)
        switch (v.getUint8(0)) {
          case 1:
            this.ready = true
            notify()
            break
          case 2:
            this.lost()
            break
          case 14: {
            const result = batchResult(b)
            const p = this.pending.get(result.batch)
            if (!p) return
            this.pending.delete(result.batch)
            if (result.rejected || result.id === '0') p.reject(new Refused('Order rejected: ' + result.reason))
            else p.resolve(BigInt(result.id))
            notify()
            break
          }
          case 11: {
            const n = v.getUint32(1, true)
            this.cancels.shift()?.resolve(BigInt(n))
            notify()
            break
          }
          case 6:
            this.live.apply(orderEvent(b))
            notify()
            break
          case 16:
          case 17:
          case 18:
          case 8:
          case 9:
            notify()
            break
          case 4:
          case 13:
            s.close()
            break
        }
      } catch {
        s.close()
      }
    }
    s.onclose = () => {
      if (active !== this) return
      this.reset()
      this.retry = setTimeout(() => this.open(), 1000)
    }
  }
  reset() {
    this.live = new LiveOrders()
    this.ready = false
    for (const p of [...this.pending.values(), ...this.cancels]) p.reject(new Error('Unknown result. Check order history.'))
    this.pending.clear()
    this.cancels = []
    notify()
  }
  stop() {
    clearTimeout(this.retry)
    this.socket?.close()
    this.reset()
  }
  private send(text: string, key?: string) {
    const s = this.socket
    return new Promise<bigint>((resolve, reject) => {
      if (!s || !this.ready || s.readyState !== WebSocket.OPEN) throw new Error('Disconnected')
      if (!key && this.cancels.length) throw new Refused('Cancellation pending')
      s.send(text)
      // Cancellation reports have no request ID. On timeout discard this connection before another ACK can be associated.
      const timeout = setTimeout(() => {
        this.reset()
        s.close()
      }, 10000)
      const p: Pending = {
        resolve: (id) => {
          clearTimeout(timeout)
          resolve(id)
        },
        reject: (e) => {
          clearTimeout(timeout)
          reject(e)
        },
      }
      if (key) this.pending.set(key, p)
      else this.cancels.push(p)
    })
  }
  async place(o: PlaceOrderInput) {
    if (!o.marginMode || o.clientOrderId.length > 32) throw new Error('Unsupported order')
    const batch = crypto.randomUUID().replaceAll('-', '').slice(0, 16)
    const live = this.live
    live.begin()
    const id = await this.send(
      JSON.stringify({
        type: 'place_orders',
        batch_id: batch,
        orders: [
          {
            client_order_id: o.clientOrderId,
            symbol: o.symbol,
            margin_mode: o.marginMode,
            reduce_only: o.reduceOnly === true,
            side: o.side === 'SIDE_BUY' ? 'buy' : 'sell',
            price: o.price === null ? undefined : formatFixed(o.price, o.priceScale),
            qty: formatFixed(o.qty, o.qtyScale),
            order_type: o.type === 'ORDER_TYPE_LIMIT' ? 'limit' : 'market',
            time_in_force: o.tif.slice(14).toLowerCase(),
          },
        ],
      }),
      batch,
    ).catch((e: unknown) => {
      live.finish(o)
      throw e
    })
    live.finish(o, id)
    return { exchOrderId: id, clientOrderId: o.clientOrderId }
  }
  async cancel(id: bigint) {
    const n = await this.send(cancelFrame(id.toString()))
    if (n !== 1n) throw new Refused('Cancellation rejected')
    return { exchOrderId: id, clientOrderId: '' }
  }
  async cancelAll(symbol: string) {
    const { rows: projected, next } = await orders(this.token, { symbol, status: 'open' }, 200, undefined, null, true)
    const rows = this.live.merge(projected, symbol)
    let accepted = 0n
    for (let i = 0; i < rows.length; i += 40) {
      const ids = rows.slice(i, i + 40).map((o) => o.exchOrderId.toString())
      accepted += await this.send('{"type":"batch_cancel","order_ids":[' + ids.join(',') + ']}')
    }
    return {
      accepted,
      skipped: 0n,
      failed: BigInt(rows.length) - accepted,
      unconfirmed: [],
      more: next !== null,
      firstErrorCode: null,
    }
  }
}
