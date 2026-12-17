import { it, expect, vi } from 'vitest'
import { connect, feed, Refused } from './private'
import { openRows } from './private'
vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))
it('includes orders missing from PG in cancel-all and refuses an overlapping cancellation before sending it', async () => {
  const sockets: Socket[] = []
  class Socket {
    static OPEN = 1
    readyState = 1
    send = vi.fn()
    close = vi.fn()
    onmessage!: (e: { data: ArrayBuffer }) => void
    constructor() {
      sockets.push(this)
    }
  }
  vi.stubGlobal('location', new URL('http://localhost/'))
  vi.stubGlobal('WebSocket', Socket)
  vi.stubGlobal('fetch', async () => Response.json({ items: [], total_pages: 0 }))
  const stop = connect('jwt', vi.fn())
  try {
    sockets[0]!.onmessage({ data: new Uint8Array([1]).buffer })
    const session = feed('jwt')
    session.live.begin()
    session.live.finish({
      clientOrderId: 'a',
      symbol: 'BTC_USDT',
      price: 10000n,
      qty: 1000000n,
      side: 'SIDE_SELL',
      type: 'ORDER_TYPE_LIMIT',
      tif: 'TIME_IN_FORCE_GTC',
      priceScale: 2,
      qtyScale: 6,
    }, 13n)
    session.live.apply({ marginMode: 'cross', id: '13', client: 'a', filled: 0, status: 'open', reason: 0 })
    expect(openRows('jwt', [])).toHaveLength(1)
    const sent = session.cancelAll('BTC_USDT')
    await vi.waitFor(() => expect(sockets[0]!.send).toHaveBeenCalledWith('{"type":"batch_cancel","order_ids":[13]}'))
    await expect(session.cancel(14n)).rejects.toBeInstanceOf(Refused)
    sockets[0]!.onmessage({ data: new Uint8Array([11, 1, 0, 0, 0]).buffer })
    expect(await sent).toMatchObject({ accepted: 1n, failed: 0n })
    const order = {
      clientOrderId: 'web-1234567890123456789012345678', symbol: 'BTC_USDT', side: 'SIDE_SELL',
      type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', price: null, qty: 1000000n,
      priceScale: 2, qtyScale: 6, reduceOnly: true, marginMode: 'isolated',
    } as const
    const close = session.place(order)
    const placed = expect(close).resolves.toMatchObject({ exchOrderId: 14n })
    const request = JSON.parse(sockets[0]!.send.mock.calls.at(-1)![0] as string)
    expect(request.orders[0]).toMatchObject({ margin_mode: 'isolated', reduce_only: true, side: 'sell' })
    const ack = new Uint8Array(49)
    ack[0] = 14
    ack.set(new TextEncoder().encode(request.batch_id), 1)
    ack[17] = 1
    ack[33] = 14
    sockets[0]!.onmessage({ data: ack.buffer })
    await placed
  } finally {
    stop()
    vi.unstubAllGlobals()
  }
})
