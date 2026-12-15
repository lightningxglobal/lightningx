import type { PlaceOrderInput } from '../trading'
import type { OrderView } from '../types'
import type { orderEvent } from './protocol'
import { fixed } from './protocol'

type Event = ReturnType<typeof orderEvent>
export class LiveOrders {
  private drafts = new Map<string, PlaceOrderInput>()
  private live = new Map<bigint, OrderView>()
  private terminal = new Set<bigint>()
  draft(input: PlaceOrderInput) {
    this.drafts.set(input.clientOrderId, input)
  }
  discard(client: string) {
    this.drafts.delete(client)
  }
  apply(e: Event) {
    const id = BigInt(e.id)
    const draft = this.drafts.get(e.client)
    if (['canceled', 'filled', 'rejected'].includes(e.status)) {
      this.discard(e.client)
      this.live.delete(id)
      if (id > 0n) this.terminal.add(id)
      return
    }
    if (!draft || this.terminal.has(id)) return
    const filled = fixed(e.filled, draft.qtyScale)
    if ((this.live.get(id)?.filledQty ?? 0n) > filled) return
    this.live.set(id, {
      exchOrderId: id,
      clientOrderId: e.client,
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
      if (!pg || pg.filledQty < o.filledQty) merged.set(id, pg ? { ...o, tsNs: pg.tsNs } : o)
    }
    return Array.from(merged.values())
  }
}
