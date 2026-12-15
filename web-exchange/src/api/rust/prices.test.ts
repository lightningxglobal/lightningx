import { expect, it, vi } from 'vitest'
import { dispatchMarket } from './market'
import { marketFrameFromWire } from '../market'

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
