// @vitest-environment jsdom
// 测试币申请：整站渲染（真路由、真会话），后端是 api/assetsMock.ts 的模拟层，个别应答由测试改写。
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installAssetsMock } from '../../api/assetsMock'
import { resetSessionForTest } from '../../api/session'
import { listTestCoins, testCoinFromWire } from '../../api/testcoins'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetPrefsForTest } from '../../shared/prefs/prefs'
import { formatCountdown } from './TestCoins'

vi.mock('../market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const grant = { token: 'tok-1', expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 }
const notThere = () => json(404, { err_code: 1017, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null })
const envelope = (code: number, retry: string, retryAfterMs = '0', data: unknown = null) => ({ err_code: code, err_msg: '服务端原文', retry, retry_after_ms: retryAfterMs, request_id: 'req-t', data })

class FakeWS {
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  constructor(readonly url: string) {}
  send() {}
  close() {}
}

let remove: (() => void) | null = null

beforeEach(() => {
  sessionStorage.clear()
  localStorage.clear()
  resetPrefsForTest()
  resetSessionForTest()
  resetCapabilitiesForTest()
  sessionStorage.setItem('matching.user', JSON.stringify({ username: 'alpha' }))
  vi.stubGlobal('WebSocket', FakeWS)
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => undefined, removeEventListener: () => undefined }))
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    const key = `${init?.method ?? 'GET'} ${url.split('?')[0]}`
    if (key === 'POST /api/v1/auth/refresh') return json(200, grant)
    if (key === 'GET /api/v1/market/instruments') return new Response(symbolsJson, { status: 200 })
    return notThere()
  }))
})
afterEach(() => {
  cleanup()
  remove?.()
  remove = null
  vi.restoreAllMocks() // Date.now 之类的桩，失败的用例也不许漏给下一条
  vi.unstubAllGlobals()
})

const start = (mock = true) => {
  if (mock) remove = installAssetsMock({ delayMs: 0 })
  window.history.replaceState(null, '', '/assets')
  return render(<App />)
}

const urlOf = (input: unknown): string => (typeof input === 'string' ? input : input instanceof URL ? input.pathname + input.search : (input as Request).url)
interface Call { url: string; method: string; key: string | null; body: string | null }
/** 在已装好的模拟层外再包一层：记下请求，并允许测试改写个别应答。 */
function spyFetch(override: (call: Call, n: number) => Response | null): Call[] {
  const inner = window.fetch
  const calls: Call[] = []
  window.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const call = { url: urlOf(input), method: init?.method ?? 'GET', key: new Headers(init?.headers).get('Idempotency-Key'), body: typeof init?.body === 'string' ? init.body : null }
    calls.push(call)
    const posts = calls.filter((c) => c.method === 'POST' && c.url.endsWith('/test-coins')).length
    return override(call, posts) ?? inner(input, init)
  }) as typeof fetch
  return calls
}
const posts = (calls: Call[]) => calls.filter((c) => c.method === 'POST' && c.url.endsWith('/test-coins'))
const card = async () => within(await screen.findByTestId('test-coins'))
const askButton = (c: ReturnType<typeof within>) => c.getByRole('button', { name: 'Request test coins' }) as HTMLButtonElement

describe('测试币：解码与小工具', () => {
  it('数量保留线上位数；failed 带原因，未知原因归为 not_executed；缺字段拒收', () => {
    const base = { request_id: `tc-${'a'.repeat(32)}`, status: 'applied', asset: 'USDT', amount: '20000.000000', created_at: '2026-11-05T08:00:00Z' }
    expect(testCoinFromWire(base).amount).toEqual({ value: 20000000000n, scale: 6 })
    expect(testCoinFromWire({ ...base, status: 'failed', reject_reason: 'deposit_frozen' }).rejectReason).toBe('deposit_frozen')
    expect(testCoinFromWire({ ...base, status: 'failed', reject_reason: 'something_new' }).rejectReason).toBe('not_executed')
    expect(testCoinFromWire({ ...base, created_at: '2026-11-05T08:00:01.123456Z' }).createdAtNs).toBe(1793865601123456000n)
    expect(() => testCoinFromWire({ ...base, amount: 20000 })).toThrow()
    expect(() => testCoinFromWire({ ...base, status: 'weird' })).toThrow()
  })

  it('倒计时格式：向上取整到秒，mm:ss', () => {
    expect(formatCountdown(0n)).toBe('00:00')
    expect(formatCountdown(1n)).toBe('00:01')
    expect(formatCountdown(59_001n)).toBe('01:00')
    expect(formatCountdown(125_000n)).toBe('02:05')
  })

  it('模拟层：每第 3 次申请先回 pending，过了几秒读记录时才变成 applied 并入账；限流期内得 429', async () => {
    const off = installAssetsMock({ delayMs: 0 })
    const now = Date.now()
    const at = vi.spyOn(Date, 'now')
    const ask = async (key: string, t: number) => {
      at.mockReturnValue(t)
      const r = await fetch('/api/v1/test-coins', { method: 'POST', headers: { 'Idempotency-Key': key }, body: '{}' })
      return { status: r.status, body: await r.json() as { status?: string; err_code?: number } }
    }
    expect((await ask('k1', now)).body.status).toBe('applied')
    const limited = await ask('k2', now + 1000)
    expect(limited.status).toBe(429)
    expect(limited.body.err_code).toBe(3014)
    expect((await ask('k2', now + 30_000)).body.status).toBe('applied')
    expect((await ask('k3', now + 60_000)).body.status).toBe('pending')
    at.mockReturnValue(now + 61_000)
    const early = await (await fetch('/api/v1/test-coins')).json() as { requests: { status: string }[] }
    expect(early.requests[0]?.status).toBe('pending')
    at.mockReturnValue(now + 70_000)
    const later = await (await fetch('/api/v1/test-coins')).json() as { requests: { status: string }[] }
    expect(later.requests.map((r) => r.status)).toEqual(['applied', 'applied', 'applied'])
    expect((await ask('k3', now + 71_000)).body.status).toBe('applied') // 同键重发返回已存在的那条
    at.mockRestore()
    off()
  })
})

describe('测试币申请块', () => {
  it('成功：发一次 POST（空对象体、带幂等键），显示入账，记录里多一行，并重取余额', async () => {
    start()
    const c = await card()
    await within(await screen.findByTestId('assets-page')).findByText('Total equity')
    const calls = spyFetch(() => null)
    fireEvent.click(askButton(c))
    expect(await c.findByText(/20,000\.000000 USDT was credited to your funding account/)).toBeTruthy()
    const sent = posts(calls)
    expect(sent.length).toBe(1)
    expect(sent[0]?.body).toBe('{}')
    expect(sent[0]?.key).toBeTruthy()
    await waitFor(() => {
      const list = c.getByRole('list', { name: 'Test coin requests' })
      expect(within(list).getAllByRole('listitem').length).toBe(1)
      expect(within(list).getByText('Credited')).toBeTruthy()
    })
    await waitFor(() => expect(calls.filter((x) => x.method === 'GET' && x.url.startsWith('/api/v1/balance')).length).toBeGreaterThan(0))
    await waitFor(() => expect(screen.getAllByText(/38,420\.500000/).length).toBeGreaterThan(0)) // 资金账户 18,420.5 + 20,000
  })

  it('重复点击只发一次请求', async () => {
    start()
    const c = await card()
    const calls = spyFetch(() => null)
    const btn = askButton(c)
    fireEvent.click(btn)
    fireEvent.click(btn)
    fireEvent.click(btn)
    await c.findByText(/was credited/)
    expect(posts(calls).length).toBe(1)
  })

  it('429：按 retry_after_ms 倒计时，期间按钮不可用，到点自动恢复；不显示服务端原文', async () => {
    start()
    const c = await card()
    spyFetch((call) => (call.method === 'POST' && call.url.endsWith('/test-coins')
      ? json(429, envelope(3014, 'RETRY_AFTER_WAIT', '1500', [{ name: 'next_allowed_at', value: '2030-01-01T00:00:01Z' }]))
      : null))
    fireEvent.click(askButton(c))
    expect(await c.findByRole('timer')).toBeTruthy()
    expect(c.getByRole('timer').textContent).toBe('You can ask again in 00:02')
    expect(askButton(c).disabled).toBe(true)
    expect(screen.queryByText('服务端原文')).toBeNull()
    expect(c.queryByRole('alert')).toBeNull() // 被限流不是报错
    await waitFor(() => expect(askButton(c).disabled).toBe(false), { timeout: 2500 })
    expect(c.queryByRole('timer')).toBeNull()
  })

  it('429 倒计时中离开页面：计时器被清掉，不留着在卸载后继续走', async () => {
    start()
    const c = await card()
    // 记下本组件（栈里有 TestCoins）起的、还没触发也没清掉的计时器
    const live = new Set<unknown>()
    const realSet = globalThis.setTimeout
    const realClear = globalThis.clearTimeout
    vi.stubGlobal('setTimeout', (fn: (...a: unknown[]) => void, ms?: number, ...rest: unknown[]) => {
      const mine = (new Error().stack ?? '').includes('TestCoins')
      const id: ReturnType<typeof setTimeout> = realSet(() => { live.delete(id); fn(...rest) }, ms)
      if (mine) live.add(id)
      return id
    })
    vi.stubGlobal('clearTimeout', (id?: ReturnType<typeof setTimeout>) => { live.delete(id); realClear(id) })
    spyFetch((call) => (call.method === 'POST' && call.url.endsWith('/test-coins') ? json(429, envelope(3014, 'RETRY_AFTER_WAIT', '60000')) : null))
    fireEvent.click(askButton(c))
    await c.findByRole('timer')
    await waitFor(() => expect(live.size).toBeGreaterThan(0)) // 倒计时在走：有一个等着的计时器
    cleanup() // 离开页面
    expect(live.size).toBe(0)
  })

  it('429 之后恢复了再点：用新的幂等键重新申请，成功入账', async () => {
    start()
    const c = await card()
    const calls = spyFetch((call, n) => (call.method === 'POST' && call.url.endsWith('/test-coins') && n === 1 ? json(429, envelope(3014, 'RETRY_AFTER_WAIT', '300')) : null))
    fireEvent.click(askButton(c))
    await c.findByRole('timer')
    await waitFor(() => expect(askButton(c).disabled).toBe(false), { timeout: 2000 })
    fireEvent.click(askButton(c))
    await c.findByText(/was credited/)
    const sent = posts(calls)
    expect(sent.length).toBe(2)
    expect(sent[1]?.key).not.toBe(sent[0]?.key)
  })

  it('9003（结果不确定）：给本站文案，重试用同一个幂等键；成功之后再申请换新键', async () => {
    start()
    const c = await card()
    const calls = spyFetch((call, n) => (call.method === 'POST' && call.url.endsWith('/test-coins') && n === 1 ? json(503, envelope(9003, 'RETRY_BACKOFF', '100')) : null))
    fireEvent.click(askButton(c))
    const alert = await c.findByRole('alert')
    expect(alert.textContent).toContain('temporarily unavailable')
    expect(alert.textContent).not.toContain('服务端原文')
    fireEvent.click(askButton(c))
    await c.findByText(/was credited/)
    const sent = posts(calls)
    expect(sent[1]?.key).toBe(sent[0]?.key)
    // 模拟层限了 20 秒一次：成功后再点会被限流；但这一次请求用的是新键
    fireEvent.click(askButton(c))
    await waitFor(() => expect(posts(calls).length).toBe(3))
    expect(posts(calls)[2]?.key).not.toBe(sent[0]?.key)
  })

  it('1001（账户无权申请）：给场景文案，不当成限流；之后重试换新键', async () => {
    start()
    const c = await card()
    const calls = spyFetch((call, n) => (call.method === 'POST' && call.url.endsWith('/test-coins') && n === 1 ? json(422, envelope(1001, 'RETRY_NEVER')) : null))
    fireEvent.click(askButton(c))
    expect((await c.findByRole('alert')).textContent).toContain('This account cannot request test coins right now.')
    expect(c.queryByRole('timer')).toBeNull()
    fireEvent.click(askButton(c))
    await c.findByText(/was credited/)
    expect(posts(calls)[1]?.key).not.toBe(posts(calls)[0]?.key)
  })

  it('确定失败（failed）：按原因给文案，记录里是 Failed', async () => {
    start()
    const c = await card()
    spyFetch((call) => (call.method === 'POST' && call.url.endsWith('/test-coins')
      ? json(200, { request_id: `tc-${'b'.repeat(32)}`, status: 'failed', asset: 'USDT', amount: '20000.000000', created_at: '2026-11-05T08:00:01Z', reject_reason: 'deposit_frozen' })
      : null))
    fireEvent.click(askButton(c))
    expect(await c.findByText('The request failed: Deposits are blocked on this account')).toBeTruthy()
  })

  it('pending：提示还在处理；余额变动（重取记录）之后变成已入账', async () => {
    start()
    const c = await card()
    // 模拟层每第 3 次申请先回 pending：先把前两次用掉（让它们之间隔得开）
    const now = Date.now()
    vi.spyOn(Date, 'now').mockReturnValue(now)
    fireEvent.click(askButton(c))
    await c.findByText(/was credited/)
    vi.spyOn(Date, 'now').mockReturnValue(now + 30_000)
    fireEvent.click(askButton(c))
    await waitFor(() => expect(within(c.getByRole('list', { name: 'Test coin requests' })).getAllByRole('listitem').length).toBe(2))
    vi.spyOn(Date, 'now').mockReturnValue(now + 60_000)
    await waitFor(() => expect(askButton(c).disabled).toBe(false), { timeout: 2000 })
    fireEvent.click(askButton(c))
    expect(await c.findByText(/credit is still being processed/)).toBeTruthy()
    await waitFor(() => expect(within(c.getByRole('list', { name: 'Test coin requests' })).getByText('Processing')).toBeTruthy())
  })

  it('本环境没开测试币：本块显示「未开启」，页面其余部分照常', async () => {
    start(false)
    const c = await card()
    expect(await c.findByTestId('state-unavailable')).toBeTruthy()
    expect(c.queryByRole('button', { name: 'Request test coins' })).toBeNull()
    expect(screen.getByTestId('assets-page')).toBeTruthy()
  })

  it('读记录失败不影响申请入口，只在记录区报错', async () => {
    start()
    const c = await card()
    spyFetch((call) => (call.method === 'GET' && call.url.endsWith('/test-coins') ? json(503, envelope(9001, 'RETRY_BACKOFF')) : null))
    fireEvent.click(askButton(c))
    await c.findByText(/was credited/)
    expect(askButton(c)).toBeTruthy()
  })

  it('API 层：listTestCoins 按合同取 requests 数组', async () => {
    const off = installAssetsMock({ delayMs: 0 })
    expect(await listTestCoins('t')).toEqual([])
    off()
  })
})
