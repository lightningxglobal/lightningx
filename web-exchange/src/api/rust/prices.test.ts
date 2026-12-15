import { expect, it, vi } from 'vitest'
import { dispatchMarket } from './market'
import { marketFrameFromWire } from '../market'

vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))

it('decodes a price pair without rounding via JS number and clears expired prices', () => {
  const b = new ArrayBuffer(33)
  const v = new DataView(b)
  v.setUint8(0, 25)
  new Uint8Array(b, 1, 16).set(new TextEncoder().encode('BTC_USDT'))
  const onRaw = vi.fn()
  const send = () => dispatchMarket(b, { onFrame: vi.fn(), onStatus: vi.fn(), onRaw, url: () => '' })
  v.setBigInt64(17, 9007199254740993n, true)
  v.setBigInt64(25, 9007199255000000n, true)
  send()
  expect(onRaw.mock.calls.map(([f]) => marketFrameFromWire(f))).toMatchObject([
    { kind: 'index', symbol: 'BTC_USDT', value: { value: 9007199254740993n, scale: 8 } },
    { kind: 'mark', symbol: 'BTC_USDT', value: { mark: { value: 9007199255000000n, scale: 8 } } },
  ])
  v.setBigInt64(17, 0n, true)
  v.setBigInt64(25, 0n, true)
  onRaw.mockClear()
  send()
  expect(onRaw.mock.calls.map(([f]) => marketFrameFromWire(f))).toMatchObject([{value:null},{value:null}])
})

it('streams partial funding, preserving zero and negative rates and missing predictions', () => {
  const b = new ArrayBuffer(65)
  const v = new DataView(b)
  v.setUint8(0, 26)
  new Uint8Array(b, 1, 16).set(new TextEncoder().encode('BTC_USDT'))
  v.setBigInt64(25, -21n, true)
  v.setBigInt64(33, 1234n, true)
  v.setBigInt64(41, 123n, true)
  v.setUint32(57, 3600, true)
  v.setUint32(61, 8, true)
  const onRaw = vi.fn()
  const send = () => dispatchMarket(b, { onFrame: vi.fn(), onStatus: vi.fn(), onRaw, url: () => '' })
  send()
  expect(marketFrameFromWire(onRaw.mock.calls[0]?.[0])).toMatchObject({
    kind: 'funding', symbol: 'BTC_USDT', value: {
      settled: { value: -21n, scale: 9 }, predicted: { value: 0n, scale: 9 },
      nextSettlementNs: 1234000000n, settledAtNs: 123000000n, partial: true,
    },
  })
  v.setBigInt64(17, -(1n << 63n), true)
  send()
  expect(marketFrameFromWire(onRaw.mock.calls[1]?.[0])).toMatchObject({ value: { predicted: null } })
})

it('keeps 24h turnover consistent across REST and live ticker updates', async () => {
  const { catalog, tickers } = await import('./market')
  const symbol = 'BTC_USDT'
  const instrument = {
    symbol, instrument_id: 1, price_scale: 2, qty_scale: 3, lifecycle: 'LISTED', trading_mode: 'OPEN',
    rules: { tick_size: '0.01', limit_min_qty: '0.001', limit_qty_step: '0.001' },
  }
  const tick = { symbol, last: 140, change: 40, high: 140, low: 100, volume: 4, quote_volume: 520.12345 }
  vi.stubGlobal('fetch', vi.fn()
    .mockResolvedValueOnce(Response.json({ instruments: [instrument] }))
    .mockResolvedValueOnce(Response.json([tick])))
  try {
    await catalog()
    const [row] = await tickers()
    expect(row?.ticker?.quoteVolume).toEqual({ value: 52012345n, scale: 5 })
    const b = new ArrayBuffer(57)
    const v = new DataView(b)
    v.setUint8(0, 22)
    new Uint8Array(b, 1, 8).set(new TextEncoder().encode(symbol))
    const fields = [140, 40, 140, 100, 4, 520.12345]
    fields.forEach((x, i) => v.setFloat64(9 + i * 8, x, true))
    const onRaw = vi.fn()
    dispatchMarket(b, { onFrame: vi.fn(), onStatus: vi.fn(), onRaw, url: () => '' })
    expect(onRaw).toHaveBeenCalledWith({ channel: 'ticker.BTC_USDT', rustTicker: row?.ticker })
  } finally {
    vi.unstubAllGlobals()
  }
})
