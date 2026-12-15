import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { WsFrame } from './types'
import { marketWsUrl, WsClient, wsUrl, type ConnectionStatus, type SocketLike } from './ws'

class FakeSocket implements SocketLike {
  static all: FakeSocket[] = []
  onopen: ((ev: unknown) => void) | null = null
  onmessage: ((ev: { data: unknown }) => void) | null = null
  onclose: ((ev: unknown) => void) | null = null
  onerror: ((ev: unknown) => void) | null = null
  sent: unknown[] = []
  closed = false
  constructor(readonly url: string) {
    FakeSocket.all.push(this)
  }
  send(data: string) { this.sent.push(JSON.parse(data)) }
  close() { this.closed = true }
  open() { this.onopen?.({}) }
  push(frame: unknown) { this.onmessage?.({ data: typeof frame === 'string' ? frame : JSON.stringify(frame) }) }
  drop() { this.onclose?.({}) }
}

const ev = (body: Record<string, unknown>) => ({ seq_no: '8', ts_ns: '1', symbol: 'BTC_USDT', ...body })
const delta = { book_delta: { bids: [{ price: '65125.50000', qty: '1.00000000' }], asks: [] } }

function make(extra: Partial<ConstructorParameters<typeof WsClient>[0]> = {}) {
  const frames: WsFrame[] = []
  const statuses: ConnectionStatus[] = []
  const opens: boolean[] = []
  const bad: string[] = []
  const client = new WsClient({
    url: () => 'ws://x/api/v1/ws',
    createSocket: (u) => new FakeSocket(u),
    onFrame: (f) => frames.push(f),
    onStatus: (s) => statuses.push(s),
    onOpen: ({ reconnect }) => opens.push(reconnect),
    onBadFrame: (e) => bad.push(e.message),
    ...extra,
  })
  return { client, frames, statuses, opens, bad }
}

beforeEach(() => {
  FakeSocket.all = []
  vi.useFakeTimers()
})
afterEach(() => vi.useRealTimers())

describe('按 (channel, type) 分发', () => {
  it('确认帧不会被当成数据帧分发（确认帧与数据帧共用 channel 字段）', () => {
    const { client, frames } = make()
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    s.push({ type: 'subscribed', channel: 'depth.BTC_USDT' })
    s.push({ type: 'subscribed', channel: 'trades.BTC_USDT' })
    s.push({ type: 'subscribed', channel: 'orders' })
    s.push({ type: 'subscribed', channel: 'fills' })
    expect(frames.map((f) => f.kind)).toEqual(['subscribed', 'subscribed', 'subscribed', 'subscribed'])
    expect(frames.some((f) => f.kind === 'depth' || f.kind === 'trade' || f.kind === 'order' || f.kind === 'fill')).toBe(false)
  })

  it('同一个 channel，type 不对就不当数据', () => {
    const { client, frames } = make()
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    s.push({ channel: 'depth.BTC_USDT', type: 'trade', depth_seq: '1', data: ev(delta) })
    s.push({ channel: 'orders', type: 'fill', data: {} })
    s.push({ channel: 'trades.BTC_USDT', type: 'snapshot', data: ev(delta) })
    expect(frames.map((f) => f.kind)).toEqual(['unknown', 'unknown', 'unknown'])
  })

  it('数据帧各自分发，快照与增量可区分', () => {
    const { client, frames } = make()
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    s.push({ channel: 'depth.BTC_USDT', type: 'snapshot', depth_seq: '4', data: ev(delta) })
    s.push({ channel: 'depth.BTC_USDT', type: 'delta', depth_seq: '9', prev_depth_seq: '4', data: ev(delta) }) // depth_seq 可以跳号
    s.push({
      channel: 'trades.BTC_USDT', type: 'trade',
      data: ev({ trade: { trade_id: '2', price: '65125.50000', qty: '0.20000000', taker_side: 'SIDE_SELL' } }),
    })
    s.push({ channel: 'fills', type: 'fill', data: { trade_id: '2', exch_order_id: '4', symbol: 'BTC_USDT', side: 'SIDE_SELL', price: '65125.50000', qty: '0.20000000', role: 'LIQUIDITY_TAKER', ts_ns: '1' } })
    s.push({
      channel: 'orders', type: 'event',
      data: ev({ order_updated: { exch_order_id: '4', account_id: '3', status: 'ORDER_STATUS_FILLED', filled_qty: '0.00000001', remaining_qty: '0.00000000', last_price: '0.00001', last_qty: '0.00000001', error: null } }),
    })
    s.push({ type: 'error', channel: 'bogus', err_code: 1004, err_msg: '未知频道', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null })
    expect(frames.map((f) => f.kind)).toEqual(['depth', 'depth', 'trade', 'fill', 'order', 'error'])
    const [snap, d] = frames
    expect(snap).toMatchObject({ kind: 'depth', symbol: 'BTC_USDT', frameType: 'snapshot', depthSeq: 4n })
    expect(d).toMatchObject({ kind: 'depth', frameType: 'delta', depthSeq: 9n, prevDepthSeq: 4n })
    expect(snap).toMatchObject({ prevDepthSeq: null })
    expect(frames[3]).toMatchObject({ kind: 'fill', fill: { tradeId: 2n, role: 'LIQUIDITY_TAKER' } })
    expect(frames[5]).toMatchObject({ kind: 'error', channel: 'bogus', envelope: { errCode: 1004 } })
  })

  it('解不开的帧：交给 onBadFrame，不分发、不掉线', () => {
    const { client, frames, bad, statuses } = make()
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    s.push('不是 JSON')
    s.push({ channel: 'depth.BTC_USDT', type: 'delta', depth_seq: '1.5', data: ev(delta) })
    s.push({ channel: 'depth.BTC_USDT', type: 'delta', depth_seq: '1', data: ev({ trade: {} }) })
    expect(frames).toEqual([])
    expect(bad).toHaveLength(3)
    expect(statuses).toEqual(['connecting', 'connected'])
  })
})

describe('订阅', () => {
  it('连上后发订阅；已连上时 setChannels 只发差量', () => {
    const { client } = make()
    client.setChannels(['depth.BTC_USDT', 'orders'])
    client.start()
    const s = FakeSocket.all[0]!
    expect(s.sent).toEqual([])
    s.open()
    expect(s.sent).toEqual([{ op: 'subscribe', channels: ['depth.BTC_USDT', 'orders'] }])
    client.setChannels(['depth.ETH_USDT', 'orders'])
    expect(s.sent.slice(1)).toEqual([
      { op: 'unsubscribe', channels: ['depth.BTC_USDT'] },
      { op: 'subscribe', channels: ['depth.ETH_USDT'] },
    ])
  })
})

describe('订阅的批量与上限', () => {
  const chans = (n: number, p = 'c') => Array.from({ length: n }, (_, i) => `${p}${i}`)
  const subs = (s: FakeSocket) => (s.sent as { op: string; channels: string[] }[]).filter((m) => m.op === 'subscribe')

  it('每条订阅消息最多 14 个频道：连上时、重连后重发都按 14 分批', () => {
    const { client } = make()
    client.setChannels(chans(30))
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    expect(subs(s).map((m) => m.channels.length)).toEqual([14, 14, 2])
    s.drop()
    vi.advanceTimersByTime(600)
    const s2 = FakeSocket.all[1]!
    s2.open()
    expect(subs(s2).map((m) => m.channels.length)).toEqual([14, 14, 2])
    expect(subs(s2).flatMap((m) => m.channels).sort()).toEqual(chans(30).sort())
  })

  it('已连上时增删频道：订阅与退订同样分批', () => {
    const { client } = make()
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    client.setChannels(chans(20))
    expect(subs(s).map((m) => m.channels.length)).toEqual([14, 6])
    client.setChannels([])
    const unsubs = (s.sent as { op: string; channels: string[] }[]).filter((m) => m.op === 'unsubscribe')
    expect(unsubs.map((m) => m.channels.length)).toEqual([14, 6])
  })

  it('每连接最多 64 个订阅：多出来的留着，腾出名额后才发', () => {
    const { client } = make()
    client.setChannels(chans(70))
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    expect(subs(s).flatMap((m) => m.channels)).toHaveLength(64)
    client.setChannels([...chans(70).slice(0, 60), ...chans(70).slice(64)]) // 退掉 4 个，剩下 66 个想要
    const all = subs(s).flatMap((m) => m.channels)
    expect(all).toHaveLength(64 + 4) // 腾出 4 个名额，补发了 4 个；还差 2 个想要的仍排着队
    expect(all.slice(64)).toEqual(['c64', 'c65', 'c66', 'c67'])
  })
})

describe('连接状态与重连', () => {
  it('连接中 -> 已连接 -> 断开重连中 -> 已连接；重连后重新订阅，onOpen 标明是重连', () => {
    const { client, statuses, opens } = make()
    client.setChannels(['orders'])
    client.start()
    FakeSocket.all[0]!.open()
    FakeSocket.all[0]!.drop()
    expect(statuses).toEqual(['connecting', 'connected', 'reconnecting'])
    vi.advanceTimersByTime(500)
    expect(FakeSocket.all).toHaveLength(2)
    FakeSocket.all[1]!.open()
    expect(statuses.at(-1)).toBe('connected')
    expect(FakeSocket.all[1]!.sent).toEqual([{ op: 'subscribe', channels: ['orders'] }])
    expect(opens).toEqual([false, true])
  })

  it('指数退避，有上限；连上后退避归零', () => {
    const { client } = make({ initialDelayMs: 100, maxDelayMs: 500 })
    client.start()
    const delays: number[] = []
    for (let i = 0; i < 5; i++) {
      const before = FakeSocket.all.length
      FakeSocket.all[before - 1]!.drop()
      let waited = 0
      while (FakeSocket.all.length === before) {
        vi.advanceTimersByTime(50)
        waited += 50
      }
      delays.push(waited)
    }
    expect(delays).toEqual([100, 200, 400, 500, 500])
    FakeSocket.all.at(-1)!.open()
    const before = FakeSocket.all.length
    FakeSocket.all.at(-1)!.drop()
    vi.advanceTimersByTime(100)
    expect(FakeSocket.all).toHaveLength(before + 1)
  })

  it('stop 之后不再重连、不再分发', () => {
    const { client, frames } = make()
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    client.stop()
    expect(s.closed).toBe(true)
    s.push({ type: 'subscribed', channel: 'orders' })
    s.drop()
    vi.advanceTimersByTime(60_000)
    expect(FakeSocket.all).toHaveLength(1)
    expect(frames).toEqual([])
  })
})

describe('wsUrl', () => {
  it('URL 不带 token；https 用 wss；相对当前 host', () => {
    expect(wsUrl({ protocol: 'http:', host: 'localhost:5174' }, 'a b')).toBe('ws://localhost:5174/api/v1/ws')
    expect(wsUrl({ protocol: 'https:', host: 'x.io' }, null)).toBe('wss://x.io/api/v1/ws')
    expect(marketWsUrl({ protocol: 'https:', host: 'x.io' })).toBe('wss://x.io/api/v1/market/ws')
    expect(marketWsUrl({ protocol: 'http:', host: 'localhost:5174' })).toBe('ws://localhost:5174/api/v1/market/ws')
  })
})

describe('握手失败通知（E29）', () => {
  it('没连上就关：通知一次且照常排重连；连上之后再断不算握手失败；stop 之后不通知', () => {
    let failed = 0
    const { client } = make({ onHandshakeFailed: () => { failed++ } })
    client.start()
    FakeSocket.all[0]!.drop()
    expect(failed).toBe(1)
    vi.advanceTimersByTime(500)
    expect(FakeSocket.all).toHaveLength(2)
    const s = FakeSocket.all[1]!
    s.open()
    s.drop()
    expect(failed).toBe(1)
    vi.advanceTimersByTime(500)
    const t = FakeSocket.all[2]!
    const onclose = t.onclose
    client.stop()
    onclose?.({})
    expect(failed).toBe(1)
  })
})

describe('private login frame', () => {
  it('waits for the matching login ACK before becoming connected and subscribing', () => {
    const { client, statuses, opens } = make({ loginToken: () => 'secret' } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.setChannels(['orders'])
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    expect(s.sent).toHaveLength(1)
    expect(s.sent[0]).toMatchObject({ op: 'login', token: 'secret' })
    expect(statuses).toEqual(['connecting'])
    expect(opens).toEqual([])
    const login = s.sent[0] as { req_id: string }
    expect(login.req_id.length).toBeGreaterThan(0)
    s.push({ type: 'ack', op: 'login', req_id: 'wrong', data: { account: '1', expires_at: '2030-01-01T00:00:00Z' } })
    expect(statuses).toEqual(['connecting'])
    s.push({ type: 'ack', op: 'login', req_id: login.req_id, data: { account: '1', expires_at: '2030-01-01T00:00:00Z' } })
    expect(statuses).toEqual(['connecting', 'connected'])
    expect(opens).toEqual([false])
    expect(s.sent[1]).toEqual({ op: 'subscribe', channels: ['orders'] })
  })

  it('reconnects with the latest token and reports reconnect only after authentication', () => {
    let token = 'first'
    const { client, opens } = make({ loginToken: () => token } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.start()
    const first = FakeSocket.all[0]!
    first.open()
    expect(first.sent[0]).toMatchObject({ op: 'login', token: 'first' })
    const id = (first.sent[0] as { req_id: string }).req_id
    first.push({ type: 'ack', op: 'login', req_id: id, data: { account: '1', expires_at: '2030-01-01T00:00:00Z' } })
    first.drop()
    token = 'second'
    vi.advanceTimersByTime(500)
    const second = FakeSocket.all[1]!
    second.open()
    expect(second.sent[0]).toMatchObject({ op: 'login', token: 'second' })
    expect(opens).toEqual([false])
    const secondId = (second.sent[0] as { req_id: string }).req_id
    second.push({ type: 'ack', op: 'login', req_id: secondId, data: { account: '1', expires_at: '2030-01-01T00:00:00Z' } })
    expect(opens).toEqual([false, true])
  })

  it('stops reconnecting and reports a matching login error once', () => {
    let failures = 0
    const { client } = make({ loginToken: () => 'bad', onLoginFailed: () => { failures++ } } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    expect(s.sent[0]).toMatchObject({ op: 'login', token: 'bad' })
    const id = (s.sent[0] as { req_id: string }).req_id
    s.push({ type: 'error', op: 'login', req_id: id, err_code: 2009 })
    s.drop()
    vi.advanceTimersByTime(60_000)
    expect(failures).toBe(1)
    expect(s.closed).toBe(true)
    expect(FakeSocket.all).toHaveLength(1)
  })

  it('waits for an asynchronous token (refreshed first) before sending the login frame', async () => {
    let release: (t: string | null) => void = () => {}
    const { client } = make({ loginToken: () => new Promise<string | null>((r) => { release = r }) } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    expect(s.sent).toEqual([])
    release('fresh')
    await Promise.resolve()
    expect(s.sent[0]).toMatchObject({ op: 'login', token: 'fresh' })
  })

  it('reports a login failure when the asynchronous token resolves to null', async () => {
    let failures = 0
    const { client } = make({ loginToken: () => Promise.resolve(null), onLoginFailed: () => { failures++ } } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.start()
    FakeSocket.all[0]!.open()
    await Promise.resolve()
    await Promise.resolve()
    expect(failures).toBe(1)
    vi.advanceTimersByTime(60_000)
    expect(FakeSocket.all).toHaveLength(1)
  })

  it('treats a token that cannot be obtained right now as a lost connection: reconnects later, never a login failure', async () => {
    let failures = 0
    let attempts = 0
    const { client, statuses } = make({
      loginToken: () => (++attempts === 1 ? Promise.reject(new Error('refresh unavailable')) : 'second'),
      onLoginFailed: () => { failures++ },
    } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.start()
    const first = FakeSocket.all[0]!
    first.open()
    await Promise.resolve()
    await Promise.resolve()
    expect(failures).toBe(0)
    expect(statuses.at(-1)).toBe('reconnecting')
    expect(first.closed).toBe(true)
    vi.advanceTimersByTime(500)
    const second = FakeSocket.all[1]!
    second.open()
    expect(second.sent[0]).toMatchObject({ op: 'login', token: 'second' })
  })

  it('does not put credentials in the WebSocket URL', () => {
    expect(wsUrl({ protocol: 'http:', host: 'localhost:5174' }, 'a b')).toBe('ws://localhost:5174/api/v1/ws')
  })
})

describe('private login frame boundaries', () => {
  it('does not accept an empty account or expiry as a login acknowledgement', () => {
    const { client, statuses } = make({ loginToken: () => 'token' } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    for (const data of [{ account: '', expires_at: '2030-01-01T00:00:00Z' }, { account: '1', expires_at: '' }]) {
      s.push({ type: 'ack', op: 'login', req_id: 'login', data })
    }
    expect(statuses).toEqual(['connecting'])
  })

  it('ignores a delayed acknowledgement from an old socket', () => {
    const { client, statuses } = make({ loginToken: () => 'token' } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.start()
    const old = FakeSocket.all[0]!
    old.open()
    const oldMessage = old.onmessage!
    old.drop()
    vi.advanceTimersByTime(500)
    const current = FakeSocket.all[1]!
    current.open()
    oldMessage({ data: JSON.stringify({ type: 'ack', op: 'login', req_id: 'login', data: { account: '1', expires_at: '2030-01-01T00:00:00Z' } }) })
    expect(statuses).toEqual(['connecting', 'reconnecting'])
    current.push({ type: 'ack', op: 'login', req_id: 'login', data: { account: '1', expires_at: '2030-01-01T00:00:00Z' } })
    expect(statuses.at(-1)).toBe('connected')
  })

  it('stops and reports loss without sending an empty token', () => {
    let failures = 0
    const { client } = make({ loginToken: () => '', onLoginFailed: () => { failures++ } } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
    client.start()
    const s = FakeSocket.all[0]!
    s.open()
    expect(s.sent).toEqual([])
    expect(s.closed).toBe(true)
    expect(failures).toBe(1)
  })
})

it.each(['invalid', '2026-11-02T23:59:59Z', '2026-11-03T00:00:00Z', '2030-01-01T01:00:00', '2030-02-30T00:00:00Z', '2030-01-01T24:00:00Z', '2030-01-01T00:60:00Z', '2030-01-01T00:00:60Z', '2030-01-01T00:00:00+24:00', '2030-13-01T00:00:00Z'])('rejects malformed or expired login expiry %s', (expires_at) => {
  vi.setSystemTime(new Date('2026-11-03T00:00:00Z'))
  const { client, statuses } = make({ loginToken: () => 'token' } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
  client.start()
  const s = FakeSocket.all.at(-1)!
  s.open()
  s.push({ type: 'ack', op: 'login', req_id: 'login', data: { account: '1', expires_at } })
  expect(statuses).toEqual(['connecting'])
  client.stop()
})

it('accepts a future RFC3339 expiry with an explicit offset', () => {
  vi.setSystemTime(new Date('2026-11-03T00:00:00Z'))
  const { client, statuses } = make({ loginToken: () => 'token' } as unknown as Partial<ConstructorParameters<typeof WsClient>[0]>)
  client.start()
  const s = FakeSocket.all[0]!
  s.open()
  s.push({ type: 'ack', op: 'login', req_id: 'login', data: { account: '1', expires_at: '2026-11-03T12:00:01+12:00' } })
  expect(statuses).toEqual(['connecting', 'connected'])
  client.stop()
})
