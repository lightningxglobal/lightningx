import type { PlaceOrderInput } from '../trading'
import type { OrderView } from '../types'
import type { orderEvent } from './protocol'
import { fixed } from './protocol'

type Event = ReturnType<typeof orderEvent>
export class LiveOrders {
  private drafts = new Map<bigint, PlaceOrderInput>()
  private live = new Map<bigint, OrderView>()
  private terminal = new Set<bigint>()
  private early = new Map<bigint, Event>()
  private inFlight = 0

  // A private update can arrive before the batch ACK identifies our order.
  begin() {
    this.inFlight++
  }
  finish(input: PlaceOrderInput, id?: bigint) {
    if (id !== undefined && !this.terminal.has(id)) {
      this.drafts.set(id, input)
      const update = this.early.get(id)
      this.early.delete(id)
      if (update) this.apply(update)
    }
    if (--this.inFlight === 0) this.early.clear()
  }
  apply(e: Event) {
    const id = BigInt(e.id)
    const draft = this.drafts.get(id)
    if (['canceled', 'filled', 'rejected'].includes(e.status)) {
      this.drafts.delete(id)
      this.early.delete(id)
      this.live.delete(id)
      if (id > 0n) this.terminal.add(id)
      return
    }
    if (this.terminal.has(id)) return
    if (!draft) {
      if (this.inFlight && id > 0n && (this.early.get(id)?.filled ?? 0) <= e.filled) this.early.set(id, e)
      return
    }
    const filled = fixed(e.filled, draft.qtyScale)
    if ((this.live.get(id)?.filledQty ?? 0n) > filled) return
    this.live.set(id, {
      exchOrderId: id,
      clientOrderId: e.client,
      marginMode: e.marginMode,
      symbol: draft.symbol,
      side: draft.side,
      type: draft.type,
      tif: draft.tif,
      price: draft.price ?? 0n,
      qty: draft.qty,
      filledQty: filled,
      remainingQty: draft.qty - filled,
      status:
        e.status === 'pending' ? 'ORDER_STATUS_ACCEPTED' : filled > 0n ? 'ORDER_STATUS_PARTIALLY_FILLED' : 'ORDER_STATUS_NEW',
      errCode: 0,
      errMsg: '',
      tsNs: 0n,
    })
  }
  merge(rows: OrderView[], symbol?: string) {
    const merged = new Map(rows.filter((r) => !this.terminal.has(r.exchOrderId)).map((r) => [r.exchOrderId, r]))
    for (const [id, o] of this.live) {
      if (symbol && symbol !== o.symbol) continue
      const pg = merged.get(id)
      if (!pg || pg.filledQty < o.filledQty) merged.set(id, pg ? { ...o, marginMode: pg.marginMode ?? o.marginMode, tsNs: pg.tsNs } : o)
    }
    return Array.from(merged.values())
  }
}
