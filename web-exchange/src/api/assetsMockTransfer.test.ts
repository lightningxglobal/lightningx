// @vitest-environment jsdom
// 资产模拟层的划入额度与「确认中」的划入（模拟资金发送方）。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installAssetsMock } from './assetsMock'
import { balanceFromWire } from './accountRead'
import { transferQuotaFromWire, transferStatusFromWire } from './quota'

let off: () => void
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 599 })))
  off = installAssetsMock({ delayMs: 0, nowNs: 1_793_000_000_000_000_000n })
})
afterEach(() => { off(); vi.unstubAllGlobals(); vi.useRealTimers() })

const call = async (method: string, path: string, body?: unknown, headers: Record<string, string> = {}) => {
  const init: RequestInit = { method, headers: { ...headers } }
  if (body !== undefined) init.body = JSON.stringify(body)
  const r = await fetch(path, init)
  return { status: r.status, body: (await r.json()) as Record<string, unknown> }
}
const quota = async (asset: string) => (await call('GET', `/api/v1/transfer-quota?asset=${asset}`)).body
const fundingAvail = async (asset: string) => balanceFromWire((await call('GET', '/api/v1/balance')).body).balances.find((b) => b.asset === asset && b.bucket === 'funding_available')?.amount.value
const into = (asset: string, amount: string, key: string) => call('POST', '/api/v1/transfer', { asset, amount }, { 'Idempotency-Key': key })

describe('assets mock: transfer quota', () => {
  it('capped assets report limit, use and what is left (decoded by the real decoder); a transfer moves the use', async () => {
    const q0 = transferQuotaFromWire(await quota('USDT'))
    expect(q0).toMatchObject({ status: 'capped', limit: { value: 60000_000000n, scale: 6 }, used: { value: 0n }, remaining: { value: 60000_000000n } })
    expect((await into('USDT', '100.5', 'k1')).status).toBe(200)
    expect(transferQuotaFromWire(await quota('USDT'))).toMatchObject({ used: { value: 100500000n }, remaining: { value: 60000_000000n - 100500000n } })
  })
  it('an asset with no configured limit is not_configured (remaining 0, no limit/used); unknown asset and missing asset are 1001', async () => {
    const q = transferQuotaFromWire(await quota('DOGE'))
    expect(q).toMatchObject({ status: 'not_configured', limit: null, used: null, remaining: { value: 0n } })
    expect((await call('GET', '/api/v1/transfer-quota?asset=NOPE')).body['err_code']).toBe(1001)
    expect((await call('GET', '/api/v1/transfer-quota')).body['err_code']).toBe(1001)
  })
})

describe('assets mock: pending transfers (funds sender)', () => {
  it('a large move in answers 202 pending and holds the funds back; the status read settles it after the delay and only then credits', async () => {
    const before = await fundingAvail('USDT')
    const r = await into('USDT', '6000', 'big-1')
    expect(r.status).toBe(202)
    expect(transferStatusFromWire(r.body)).toMatchObject({ status: 'pending', requestId: 'big-1', pollAfterMs: 1000 })
    expect(await fundingAvail('USDT')).toBe(before)
    expect(transferStatusFromWire((await call('GET', '/api/v1/transfer/status?request_id=big-1')).body).status).toBe('pending')
    vi.setSystemTime(Date.now() + 4000)
    const done = await call('GET', '/api/v1/transfer/status?request_id=big-1')
    expect(transferStatusFromWire(done.body).status).toBe('completed')
    expect(await fundingAvail('USDT')).toBe((before ?? 0n) - 6000_000000n)
    expect(await fundingAvail('USDT')).toBe((before ?? 0n) - 6000_000000n) // 再读不会再扣一次
  })
  it('the same key again returns the same status instead of a second transfer', async () => {
    const before = await fundingAvail('USDT')
    await into('USDT', '6000', 'big-2')
    expect((await into('USDT', '6000', 'big-2')).status).toBe(202)
    vi.setSystemTime(Date.now() + 4000)
    expect((await into('USDT', '6000', 'big-2')).status).toBe(200)
    expect(await fundingAvail('USDT')).toBe((before ?? 0n) - 6000_000000n)
  })
  it('USDC (100 and up) ends not_executed with 3001 and no funds moved; a number nobody accepted is 404/1017; a missing request_id is 1001', async () => {
    const before = await fundingAvail('USDC')
    await into('USDC', '300', 'usdc-1')
    vi.setSystemTime(Date.now() + 4000)
    const s = transferStatusFromWire((await call('GET', '/api/v1/transfer/status?request_id=usdc-1')).body)
    expect(s).toMatchObject({ status: 'not_executed', errCode: 3001 })
    expect(await fundingAvail('USDC')).toBe(before)
    expect((await call('GET', '/api/v1/transfer/status?request_id=never')).status).toBe(404)
    expect((await call('GET', '/api/v1/transfer/status')).body['err_code']).toBe(1001)
  })
  it('small moves and moves out stay immediate (the classic answer)', async () => {
    const r = await into('USDT', '100', 'small-1')
    expect(r).toMatchObject({ status: 200, body: { duplicate: false } })
    expect((await call('POST', '/api/v1/transfer-out', { asset: 'USDT', amount: '10' }, { 'Idempotency-Key': 'out-1' })).status).toBe(200)
  })
})
