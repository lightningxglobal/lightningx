import { afterEach, describe, expect, it, vi } from 'vitest'
import { getOrderQuota, getTransferQuota, getTransferStatus, orderQuotaFromWire, transferQuotaFromWire, transferStatusFromWire } from './quota'
import { transfer } from './transfer'
import { adjustIsolatedMargin } from './trading'

interface Sent { method: string; url: string; headers: Record<string, string>; body: unknown }
function stubFetch(body: unknown, status = 200) {
  const sent: Sent[] = []
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    sent.push({ method: init?.method ?? 'GET', url, headers: (init?.headers ?? {}) as Record<string, string>, body: typeof init?.body === 'string' ? (JSON.parse(init.body) as unknown) : undefined })
    return new Response(JSON.stringify(body), { status })
  }))
  return sent
}
afterEach(() => vi.unstubAllGlobals())

// docs/api/openapi.yaml getOrderQuota 的 200 示例
const orderQuota = () => ({ tier: 1, windows: [{ window_ms: 10000, limit: 6, used: 4, remaining: 2, reset_ms: 6200 }, { window_ms: 60000, limit: 100, used: 4, remaining: 96, reset_ms: 36200 }] })
const capped = () => ({ account: '2147483649', asset: 'USDT', status: 'capped', limit: '1000.000000', used: '60.500000', remaining: '939.500000', reset_at: '2026-11-19T00:00:00.000000000Z', as_of_seq: '412807' })

describe('orderQuotaFromWire', () => {
  it('decodes the contract example, and an empty windows list means no tier limit (not zero)', () => {
    expect(orderQuotaFromWire(orderQuota())).toEqual({ tier: 1, windows: [{ windowMs: 10000, limit: 6, used: 4, remaining: 2, resetMs: 6200 }, { windowMs: 60000, limit: 100, used: 4, remaining: 96, resetMs: 36200 }] })
    expect(orderQuotaFromWire({ tier: 0, windows: [] })).toEqual({ tier: 0, windows: [] })
  })
  it('refuses a malformed answer instead of showing zeros: missing or non-array windows, negative, fractional or string counts', () => {
    expect(() => orderQuotaFromWire({ tier: 1 })).toThrow(/windows/)
    expect(() => orderQuotaFromWire({ tier: 1, windows: {} })).toThrow(/windows/)
    for (const bad of [-1, 1.5, '2', null]) expect(() => orderQuotaFromWire({ tier: 1, windows: [{ ...orderQuota().windows[0], remaining: bad }] })).toThrow(/remaining/)
    expect(() => orderQuotaFromWire({ windows: [] })).toThrow(/tier/)
  })
})

describe('transferQuotaFromWire', () => {
  it('capped: limit, used and remaining as exact fixed-point values, reset time and ledger sequence', () => {
    const q = transferQuotaFromWire(capped())
    expect(q).toMatchObject({ asset: 'USDT', status: 'capped', limit: { value: 1000000000n, scale: 6 }, used: { value: 60500000n, scale: 6 }, remaining: { value: 939500000n, scale: 6 }, asOfSeq: 412807n })
    expect(transferQuotaFromWire({ ...capped(), reset_at: '1970-01-02T00:00:00.000000000Z' }).resetAtNs).toBe(86_400_000_000_000n)
  })
  it('a value above 2^53 stays exact', () => {
    expect(transferQuotaFromWire({ ...capped(), limit: '9007199254740993', used: '0', remaining: '9007199254740993' }).limit?.value).toBe(9007199254740993n)
  })
  it('not_configured has only remaining (0); uncapped has no amounts', () => {
    expect(transferQuotaFromWire({ account: '1', asset: 'USDT', status: 'not_configured', remaining: '0.000000', reset_at: '2026-11-19T00:00:00Z', as_of_seq: '1' })).toMatchObject({ status: 'not_configured', limit: null, used: null, remaining: { value: 0n, scale: 6 } })
    expect(transferQuotaFromWire({ account: '1', asset: 'USDT', status: 'uncapped', reset_at: '2026-11-19T00:00:00Z', as_of_seq: '1' })).toMatchObject({ status: 'uncapped', limit: null, used: null, remaining: null })
  })
  it('an answer whose fields do not fit its status is not trusted', () => {
    const noRemaining: Record<string, unknown> = { ...capped() }
    delete noRemaining['remaining']
    expect(() => transferQuotaFromWire(noRemaining)).toThrow(/capped/)
    expect(() => transferQuotaFromWire({ ...capped(), status: 'uncapped' })).toThrow(/uncapped/)
    expect(() => transferQuotaFromWire({ ...capped(), status: 'not_configured' })).toThrow(/not_configured/)
    expect(() => transferQuotaFromWire({ ...capped(), status: 'weird' })).toThrow(/status/)
    expect(() => transferQuotaFromWire({ ...capped(), remaining: 939.5 })).toThrow()
  })
})

describe('transferStatusFromWire', () => {
  const base = { request_id: 't-1', valid_until: '2026-11-01T00:10:00Z', status_url: '/api/v1/transfer/status?request_id=t-1' }
  it('decodes each status with its optional fields', () => {
    expect(transferStatusFromWire({ status: 'pending', ...base, poll_after_ms: 2000 })).toMatchObject({ status: 'pending', requestId: 't-1', pollAfterMs: 2000, errCode: null })
    expect(transferStatusFromWire({ status: 'completed', ...base })).toMatchObject({ status: 'completed', pollAfterMs: null })
    expect(transferStatusFromWire({ status: 'not_executed', ...base, err_code: 3001, err_msg: 'x' })).toMatchObject({ status: 'not_executed', errCode: 3001 })
    for (const s of ['withdrawn', 'closed']) expect(transferStatusFromWire({ status: s, ...base }).status).toBe(s)
  })
  it('refuses unknown statuses and missing required fields', () => {
    expect(() => transferStatusFromWire({ status: 'maybe', ...base })).toThrow(/status/)
    expect(() => transferStatusFromWire({ status: 'pending', request_id: 't' })).toThrow(/status_url/)
    expect(() => transferStatusFromWire({ status: 'pending', status_url: 'x' })).toThrow(/request_id/)
  })
})

describe('the reads', () => {
  it('send the paths and parameters the contract defines (asset and request_id encoded)', async () => {
    const sent = stubFetch(orderQuota())
    await getOrderQuota('tok')
    expect(sent[0]).toMatchObject({ method: 'GET', url: '/api/v1/order-quota' })
    const s2 = stubFetch(capped())
    await getTransferQuota('tok', 'US DT')
    expect(s2[0]?.url).toBe('/api/v1/transfer-quota?asset=US%20DT')
    const s3 = stubFetch({ status: 'pending', request_id: 'a/b', status_url: 'x' })
    await getTransferStatus('tok', 'a/b')
    expect(s3[0]?.url).toBe('/api/v1/transfer/status?request_id=a%2Fb')
  })
})

describe('adjustIsolatedMargin', () => {
  it('sends a signed decimal string and the idempotency key, and decodes the answer', async () => {
    const sent = stubFetch({ sequence: '12', duplicate: false, acct_seq: '15' })
    const r = await adjustIsolatedMargin('tok', 'BTC_USDT', '-5.25', 'key-1')
    expect(sent[0]).toMatchObject({ method: 'POST', url: '/api/v1/isolated-margin', body: { symbol: 'BTC_USDT', amount: '-5.25' } })
    expect(sent[0]?.headers).toHaveProperty('Idempotency-Key', 'key-1')
    expect(r).toEqual({ duplicate: false, acctSeq: 15n })
  })
  it('refuses an answer without duplicate or acct_seq', async () => {
    stubFetch({ sequence: '12', acct_seq: '15' })
    await expect(adjustIsolatedMargin('t', 'BTC_USDT', '1', 'k')).rejects.toThrow(/duplicate/)
    stubFetch({ sequence: '12', duplicate: false })
    await expect(adjustIsolatedMargin('t', 'BTC_USDT', '1', 'k')).rejects.toThrow()
  })
})

describe('transfer answers', () => {
  it('a UserCommandResponse is a plain result; a TransferStatus (funds sender deployed) carries the status and no acct_seq', async () => {
    stubFetch({ sequence: '9', duplicate: false, acct_seq: '12' })
    expect(await transfer('t', 'in', 'USDT', '1', 'k')).toEqual({ duplicate: false, acctSeq: 12n, status: null })
    stubFetch({ status: 'pending', request_id: 'k', status_url: '/api/v1/transfer/status?request_id=k', poll_after_ms: 2000 }, 202)
    const r = await transfer('t', 'in', 'USDT', '1', 'k')
    expect(r.acctSeq).toBeNull()
    expect(r.status).toMatchObject({ status: 'pending', pollAfterMs: 2000 })
    stubFetch({ status: 'completed', request_id: 'k', status_url: 'x' })
    expect((await transfer('t', 'out', 'USDT', '1', 'k')).status?.status).toBe('completed')
  })
})
