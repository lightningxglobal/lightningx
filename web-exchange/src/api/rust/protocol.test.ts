import { expect, it } from 'vitest'
import { cancelFrame, orderEvent, publicEvent } from './protocol'
import { symbolsFromWire } from '../fromWire'

const bytes = (hex: string) => Uint8Array.from(Buffer.from(hex, 'hex')).buffer
const [btc] = symbolsFromWire([
  {
    symbol: 'BTC_USDT',
    price_scale: 2,
    qty_scale: 6,
    min_qty: '0.000001',
    tick_size: '0.01',
    step_size: '0.000001',
    trading_state: 'TRADING',
  },
])
it('reads captured Rust depth and expires old cached books', () => {
  const b = bytes(
    '15ac4ed435a66206004254435f5553445401000100000000000000000000c05840000000000000f03f00000000000059400000000000000040',
  )
  const ts = new DataView(b).getBigUint64(1, true)
  expect(publicEvent(b, btc!, ts)).toMatchObject({
    kind: 'depth',
    delta: { bids: [{ price: 9900n, qty: 1000000n }], asks: [{ price: 10000n, qty: 2000000n }] },
  })
  expect(publicEvent(b, btc!, ts + 5000000n)).toBeNull()
  expect(publicEvent(b, btc!, ts - 5000000n)).toBeNull()
  expect(() => publicEvent(b.slice(0, -1), btc!, ts)).toThrow()
})
it('uses exact order ids and cumulative fills from the Rust order feed', () => {
  const b = bytes(
    '0601000000000000000300100000000000000000000000f03f000000000000594048b35f78a2010000010000000000000034376330623865336538333531393835',
  )
  new DataView(b).setBigUint64(1, 9007199254740993n, true)
  expect(orderEvent(b).marginMode).toBeUndefined()
  new Uint8Array(b).set([2, 1], 12)
  expect(orderEvent(b)).toMatchObject({
    marginMode: 'isolated',
    id: '9007199254740993',
    status: 'partially_filled',
    filled: 1,
    client: '47c0b8e3e8351985',
  })
  new Uint8Array(b).set([3, 1], 12)
  expect(() => orderEvent(b)).toThrow()
  new Uint8Array(b).set([1, 1], 12)
  expect(orderEvent(b).marginMode).toBe('cross')
  expect(cancelFrame('9007199254740993')).toBe('{"type":"batch_cancel","order_ids":[9007199254740993]}')
  expect(() => cancelFrame('1,2')).toThrow()
  expect(() => orderEvent(b.slice(0, -1))).toThrow()
})
