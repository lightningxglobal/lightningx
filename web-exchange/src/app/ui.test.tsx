// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetPrefsForTest, setPref } from '../shared/prefs/prefs'
import { App } from './App'

// lightweight-charts 需要真 canvas，jsdom 没有；K 线的聚合与精度由其他单测覆盖
vi.mock('../features/market/Chart', () => ({
  Chart: ({ priceScale, candles }: { priceScale: number; tickSize: bigint; candles: unknown[] }) => (
    <div data-testid="chart" data-scale={priceScale} data-count={candles.length} />
  ),
}))

// ---- 假服务端：REST 用 fetch 桩，WS 用替身 ----
const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')

class FakeWS {
  static all: FakeWS[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  sent: { op: string; channels?: string[]; req_id?: string; token?: string }[] = []
  constructor(readonly url: string) { FakeWS.all.push(this) }
  send(d: string) { this.sent.push(JSON.parse(d) as { op: string; channels?: string[]; req_id?: string; token?: string }) }
  close() { /* 测试里不需要 */ }
  open() {
    this.onopen?.({})
    const login = this.sent.at(-1)
    if (login?.op === 'login' && login.req_id && login.token) {
      this.push({ type: 'ack', op: 'login', req_id: login.req_id, data: { account: '5', expires_at: '2030-01-01T00:00:00Z' } })
    }
  }
  push(f: unknown) { this.onmessage?.({ data: JSON.stringify(f) }) }
  drop() { this.onclose?.({}) }
}

// Market data and private channels use two connections (MDS plan M3). Live
// routes test frames to the right one; open/drop act on both.
const isPrivate = (f: unknown) => {
  const ch = (f as { channel?: unknown }).channel
  return ch === 'orders' || ch === 'fills'
}
class Live {
  constructor(readonly market: FakeWS, readonly priv: FakeWS) {}
  open() { this.market.open(); this.priv.open() }
  push(f: unknown) { (isPrivate(f) ? this.priv : this.market).push(f) }
  drop() { this.market.drop(); this.priv.drop() }
}
const sockets = () => {
  const market = FakeWS.all.find((w) => w.url.includes('/api/v1/market/ws'))
  const priv = FakeWS.all.find((w) => !w.url.includes('/api/v1/market/ws'))
  return { market, priv }
}

interface Call { method: string; url: string; headers: Record<string, string>; body: unknown }
let calls: Call[]
let handlers: Record<string, (c: Call) => Response | Promise<Response>>

const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const env = (code: number, msg: string, retry = 'RETRY_NEVER') => ({ err_code: code, err_msg: msg, retry, retry_after_ms: '0', request_id: 'req-t', data: null })
const depthFrame = (symbol: string, seq: string, bids: [string, string][], asks: [string, string][] = []) => ({
  channel: `depth.${symbol}`, type: 'snapshot', depth_seq: seq,
  data: { seq_no: '8', ts_ns: '1791378193971207000', symbol, book_delta: { bids: bids.map(([price, qty]) => ({ price, qty })), asks: asks.map(([price, qty]) => ({ price, qty })) } },
})
const order = (id: string, status: string, extra: Record<string, unknown> = {}) => ({
  exch_order_id: id, client_order_id: `c${id}`, symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC',
  price: '65000.00000', qty: '1.00000000', filled_qty: '0.00000000', remaining_qty: '1.00000000', status, err_code: 0, err_msg: '', ts_ns: '1791378410146652000', ...extra,
})

const grant = (token: string) => ({ token, expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 })
const USER_KEY = 'matching.user'
// 页面上一次留下的非凭据信息（用户名），加上服务端认这个 cookie：刷新换回 token。
function seedSession(token = 'tok-1') {
  sessionStorage.setItem(USER_KEY, JSON.stringify({ username: 'alpha' }))
  handlers['POST /api/v1/auth/refresh'] = () => json(200, grant(token))
}

function defaultHandlers(): Record<string, (c: Call) => Response> {
  return {
    'GET /api/v1/market/instruments': () => new Response(symbolsJson, { status: 200 }),
    'GET /api/v1/market/depth?symbol=BTC_USDT': () => json(200, depthFrame('BTC_USDT', '3', [['65125.50000', '1.00000000']], [['65130.00000', '2.50000000']])),
    'GET /api/v1/market/depth?symbol=ETH_USDT': () => json(200, depthFrame('ETH_USDT', '0', [])),
    // 行情条打底的最新价只取最后一根（limit=1）；K 线图自己取一整页（不带 limit）
    'GET /api/v1/market/klines?symbol=BTC_USDT&interval=1m&limit=1': () => json(200, [{ open_time_ns: '1791378180000000000', open: '65124.50000', high: '65124.50000', low: '65124.50000', close: '65124.50000', volume: '0.20000000', quote_volume: '13024.900000', trade_count: '1' }]),
    'GET /api/v1/market/klines?symbol=BTC_USDT&interval=1m': () => json(200, [{ open_time_ns: '1791378180000000000', open: '65124.50000', high: '65124.50000', low: '65124.50000', close: '65124.50000', volume: '0.20000000', quote_volume: '13024.900000', trade_count: '1' }]),
    'GET /api/v1/market/klines?symbol=ETH_USDT&interval=1m&limit=1': () => json(200, []),
    'GET /api/v1/market/klines?symbol=ETH_USDT&interval=1m': () => json(200, []),
    'GET /api/v1/orders': () => json(200, [order('3', 'ORDER_STATUS_NEW')]),
    'GET /api/v1/fills': () => json(200, []),
    // 单进程 matchd 没有账户读口：交易包的余额、仓位、风险参数读取得 404/1017，按「本环境未开启」降级
    'GET /api/v1/balance': () => json(404, env(1017, '接口不存在')),
    'GET /api/v1/positions': () => json(404, env(1017, '接口不存在')),
    'GET /api/v1/risk-params': () => json(404, env(1017, '接口不存在')),
    'GET /api/v1/order-quota': () => json(404, env(1017, '接口不存在')), // 单进程后端没有下单额度读口：额度行不显示
    'POST /api/v1/auth/login': () => json(200, grant('tok-1')),
    'POST /api/v1/auth/refresh': () => json(401, env(2009, '未登录或会话已失效')), // 没有 cookie
    'POST /api/v1/auth/register': () => json(200, { account_id: '5', username: 'newbie' }),
    'POST /api/v1/auth/logout': () => json(200, {}),
  }
}

beforeEach(() => {
  calls = []
  FakeWS.all = []
  handlers = defaultHandlers()
  sessionStorage.clear()
  localStorage.clear()
  resetPrefsForTest()
  // 入口地址：登录页，登录（或用 cookie 恢复会话）后回到 BTC_USDT 的交易页
  window.history.replaceState(null, '', '/login?next=%2Ftrade%2FBTC_USDT')
  vi.stubGlobal('WebSocket', FakeWS)
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    const c: Call = {
      method: init?.method ?? 'GET', url,
      headers: (init?.headers ?? {}) as Record<string, string>,
      body: typeof init?.body === 'string' ? (JSON.parse(init.body) as unknown) : undefined,
    }
    calls.push(c)
    const h = handlers[`${c.method} ${url}`] ?? handlers[`${c.method} ${url.split('?')[0]}`]
    if (!h) return json(500, env(9999, `测试里没有为 ${c.method} ${url} 设置响应`))
    return h(c)
  }))
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

// 按**路径**比，不含查询串：列表请求现在带 ?limit=…，而这些断言问的是「有没有发这个请求」。
// 交易包的当前委托查询（?status=open&symbol=…）：与旧的整表查询（?limit=500）区分开
const openOrderCalls = () => calls.filter((c) => c.method === 'GET' && c.url.startsWith('/api/v1/orders?status=open'))
const callsTo = (m: string, u: string) => calls.filter((c) => c.method === m && (c.url.split('?')[0] ?? '') === u)

async function loggedIn() {
  seedSession('tok-1')
  render(<App />)
  await screen.findByText('Order book')
  await waitFor(() => expect(FakeWS.all).toHaveLength(2))
  const ws = new Live(sockets().market!, sockets().priv!)
  await act(() => ws.open())
  // 初始盘口来自订阅后服务端推的快照（REST 深度只用于断档重同步）
  await act(() => ws.push(depthFrame('BTC_USDT', '3', [['65125.50000', '1.00000000']], [['65130.00000', '2.50000000']])))
  return ws
}
// 退出在顶栏的账户菜单里：用键盘打开菜单，再点「Log out」
const logoutUi = async () => {
  fireEvent.keyDown(screen.getByRole('button', { name: 'Account menu' }), { key: 'Enter' })
  fireEvent.click(await screen.findByRole('menuitem', { name: 'Log out' }))
}
// 增量帧默认 prev_depth_seq = depth_seq - 1；跳号的场景显式给 prev。
const deltaFrame = (seq: string, bids: [string, string][], asks: [string, string][] = [], prev: string = String(BigInt(seq) - 1n)) => ({ ...depthFrame('BTC_USDT', seq, bids, asks), type: 'delta', prev_depth_seq: prev })
const act = async (fn: () => void) => {
  const { act } = await import('@testing-library/react')
  await act(async () => fn())
}

describe('登录', () => {
  it('校验与服务端规则一致，错误显示在字段旁，不发请求', () => {
    render(<App />)
    fireEvent.click(screen.getByRole('button', { name: 'Log in' }))
    expect(screen.getByText('Enter your username')).toBeTruthy()
    expect(screen.getByText('Enter your password')).toBeTruthy()
    fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'ab' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: '1234567' } })
    expect(screen.getByText('Username must be 3–32 letters, digits or underscores')).toBeTruthy()
    expect(screen.getByText('Password must be 8–128 characters')).toBeTruthy()
    expect(calls.filter((c) => !c.url.endsWith('/auth/refresh'))).toEqual([]) // 只有页面加载时那次静默刷新
  })

  it('服务端拒绝时显示信封里的码与文案，留在登录页', async () => {
    handlers['POST /api/v1/auth/login'] = () => json(401, env(2010, '用户名或密码错误'))
    render(<App />)
    fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'alpha' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password1' } })
    fireEvent.click(screen.getByRole('button', { name: 'Log in' }))
    // 本站文案；服务端原文（简体）只在「详情」里，不直接显示
    const alert = await screen.findByRole('alert')
    expect(alert.textContent).toMatch(/^Login failed/)
    expect(alert.textContent).not.toContain('用户名或密码错误')
    expect(sessionStorage.getItem(USER_KEY)).toBeNull()
  })

  it('成功：令牌只在内存（存储里只有用户名），进入交易页，WS 登录帧带 token', async () => {
    render(<App />)
    fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'alpha' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password1' } })
    fireEvent.click(screen.getByRole('button', { name: 'Log in' }))
    await screen.findByText('Order book')
    expect(JSON.parse(sessionStorage.getItem(USER_KEY) ?? '{}')).toEqual({ username: 'alpha', logoutPending: false })
    expect(JSON.stringify({ ...sessionStorage })).not.toContain('tok-1')
    expect(Object.keys(localStorage).filter((k) => !k.startsWith('matching.pref.'))).toEqual([]) // localStorage 里只许有偏好，不许有别的
    expect(callsTo('POST', '/api/v1/auth/login')[0]?.body).toEqual({ username: 'alpha', password: 'password1' })
    await waitFor(() => expect(sockets().priv?.url).toBe('ws://localhost:3000/api/v1/ws'))
    expect(sockets().market?.url).toBe('ws://localhost:3000/api/v1/market/ws') // market data carries no token
  })

  it('注册：先 register 再 login', async () => {
    render(<App />)
    fireEvent.click(screen.getByRole('button', { name: 'Sign up' }))
    fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'newbie' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password1' } })
    fireEvent.change(screen.getByLabelText(/^Email/), { target: { value: 'newbie@example.com' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    // 注册成功后直接去验证邮箱（回跳地址保留）
    await screen.findByRole('heading', { level: 1, name: 'Verify email' })
    expect(calls.filter((c) => c.url.startsWith('/api/v1/auth') && !c.url.endsWith('/refresh')).map((c) => c.url)).toEqual(['/api/v1/auth/register', '/api/v1/auth/login'])
  })

  it('注册：邮箱必填，不填在字段旁提示且不发请求；手机号选填，不填时请求体不含它；登录页不显示', async () => {
    render(<App />)
    expect(screen.queryByLabelText(/^Email/)).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Sign up' }))
    expect((screen.getByLabelText(/^Email \(required\)/) as HTMLInputElement).required).toBe(true)
    fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'newbie' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password1' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    expect(await screen.findByText('Enter your email')).toBeTruthy()
    expect(callsTo('POST', '/api/v1/auth/register')).toHaveLength(0)
    fireEvent.change(screen.getByLabelText(/^Email/), { target: { value: 'newbie@example.com' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    // 注册成功后直接去验证邮箱（回跳地址保留）
    await screen.findByRole('heading', { level: 1, name: 'Verify email' })
    expect(callsTo('POST', '/api/v1/auth/register')[0]?.body).toEqual({ username: 'newbie', password: 'password1', email: 'newbie@example.com' })
  })

  it('注册：填了邮箱与手机号就随请求发出；格式错在字段旁提示且不发请求', async () => {
    render(<App />)
    fireEvent.click(screen.getByRole('button', { name: 'Sign up' }))
    fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'newbie' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password1' } })
    fireEvent.change(screen.getByLabelText(/^Email/), { target: { value: 'not-an-email' } })
    fireEvent.change(screen.getByLabelText(/^Mobile number/), { target: { value: '13800138000' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    expect(await screen.findByText('That email address is not valid')).toBeTruthy()
    expect(screen.getByText(/^Mobile number must be in international format/)).toBeTruthy()
    expect(callsTo('POST', '/api/v1/auth/register')).toHaveLength(0)
    fireEvent.change(screen.getByLabelText(/^Email/), { target: { value: 'Newbie@Example.com' } })
    fireEvent.change(screen.getByLabelText(/^Mobile number/), { target: { value: '+86 138 0013 8000' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    // 注册成功后直接去验证邮箱（回跳地址保留）
    await screen.findByRole('heading', { level: 1, name: 'Verify email' })
    expect(callsTo('POST', '/api/v1/auth/register')[0]?.body).toEqual({ username: 'newbie', password: 'password1', email: 'Newbie@Example.com', phone: '+86 138 0013 8000' })
  })

  it('注册结果未知后原凭据重试复用键，修改凭据后更换键', async () => {
    handlers['POST /api/v1/auth/register'] = () => json(503, env(9001, '稍后重试'))
    render(<App />)
    fireEvent.click(screen.getByRole('button', { name: 'Sign up' }))
    fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'newbie' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password1' } })
    fireEvent.change(screen.getByLabelText(/^Email/), { target: { value: 'newbie@example.com' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    await screen.findByRole('alert')
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    await waitFor(() => expect(callsTo('POST', '/api/v1/auth/register')).toHaveLength(2))
    await screen.findByRole('alert')
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password2' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    await waitFor(() => expect(callsTo('POST', '/api/v1/auth/register')).toHaveLength(3))
    const keys = callsTo('POST', '/api/v1/auth/register').map((call) => call.headers['Idempotency-Key'])
    expect(keys[0]).toMatch(/^[0-9a-f-]{36}$/)
    expect(keys[1]).toBe(keys[0])
    expect(keys[2]).not.toBe(keys[0])
  })

  it('注册成功但登录失败后重试仍复用同一注册键', async () => {
    let loginAttempts = 0
    handlers['POST /api/v1/auth/login'] = () => ++loginAttempts === 1
      ? json(503, env(9001, '稍后重试'))
      : json(200, grant('tok-1'))
    render(<App />)
    fireEvent.click(screen.getByRole('button', { name: 'Sign up' }))
    fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'newbie' } })
    fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password1' } })
    fireEvent.change(screen.getByLabelText(/^Email/), { target: { value: 'newbie@example.com' } })
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    await screen.findByRole('alert')
    fireEvent.click(screen.getByRole('button', { name: 'Create account' }))
    // 注册成功后直接去验证邮箱（回跳地址保留）
    await screen.findByRole('heading', { level: 1, name: 'Verify email' })
    const registrations = callsTo('POST', '/api/v1/auth/register')
    expect(registrations).toHaveLength(2)
    expect(registrations[0]?.headers['Idempotency-Key']).toBeTruthy()
    expect(registrations[1]?.headers['Idempotency-Key']).toBe(registrations[0]?.headers['Idempotency-Key'])
  })

  it('刷新页面：先用 cookie 换令牌再进交易页（不读存储里的令牌）；业务请求仍 2009（刷新后重放也不认）就回登录页并清掉用户名', async () => {
    handlers['GET /api/v1/orders'] = () => json(401, env(2009, '未登录或会话已失效'))
    seedSession('old')
    render(<App />)
    await screen.findByText('Order book')
    await waitFor(() => expect(FakeWS.all).toHaveLength(2))
    await act(() => new Live(sockets().market!, sockets().priv!).open())
    await screen.findByRole('button', { name: 'Log in' })
    expect(sessionStorage.getItem(USER_KEY)).toBeNull()
    expect(callsTo('POST', '/api/v1/auth/refresh').length).toBeGreaterThanOrEqual(2) // 页面加载一次，2009 后再一次
  })

  it('业务请求得 403/2015（权限范围不足）：留在交易页并提示，不再刷新、不回登录页、不清用户名', async () => {
    handlers['GET /api/v1/orders'] = () => json(403, env(2015, '当前账户没有此操作的权限'))
    seedSession('old')
    render(<App />)
    await screen.findByText('Order book')
    await waitFor(() => expect(FakeWS.all).toHaveLength(2))
    await act(() => new Live(sockets().market!, sockets().priv!).open())
    await screen.findByText(/not permitted to do this/) // 当前委托读取失败：本站文案，不是服务端原文
    expect(screen.queryByText(/当前账户没有此操作的权限/)).toBeNull()
    expect(screen.queryByRole('button', { name: 'Log in' })).toBeNull()
    expect(sessionStorage.getItem(USER_KEY)).not.toBeNull()
    expect(callsTo('POST', '/api/v1/auth/refresh')).toHaveLength(1) // 只有页面加载那一次
  })

  it('页面加载先刷新，之后的请求带刷新换来的令牌；存储里没有令牌', async () => {
    seedSession('from-cookie')
    render(<App />)
    await screen.findByText('Order book')
    expect(callsTo('POST', '/api/v1/auth/refresh')).toHaveLength(1)
    expect(calls[0]?.url).toBe('/api/v1/auth/refresh')
    await waitFor(() => expect(callsTo('GET', '/api/v1/orders').length).toBeGreaterThan(0))
    expect(callsTo('GET', '/api/v1/orders')[0]?.headers).toHaveProperty('Authorization', 'Bearer from-cookie')
    expect(JSON.stringify({ ...sessionStorage })).not.toContain('from-cookie')
  })

  it('新标签页（存储里没有用户名）共用 cookie：直接进交易页，不必重新登录', async () => {
    handlers['POST /api/v1/auth/refresh'] = () => json(200, grant('tok-1'))
    render(<App />)
    await screen.findByText('Order book')
    expect(screen.queryByRole('button', { name: 'Log in' })).toBeNull()
  })

  it('刷新得 9003（暂时无法确认）：显示恢复中并退避重试，不回登录页；好了就进交易页', async () => {
    seedSession()
    let n = 0
    handlers['POST /api/v1/auth/refresh'] = () => ++n === 1 ? json(503, env(9003, '稍后重试', 'RETRY_BACKOFF')) : json(200, grant('tok-1'))
    render(<App />)
    expect(await screen.findByTestId('restoring')).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Log in' })).toBeNull()
    expect(await screen.findByText('Order book', undefined, { timeout: 4000 })).toBeTruthy()
    expect(n).toBe(2)
  })
})

describe('连接状态横幅', () => {
  it('连接中 -> 已连接 -> 断开，重连中…', async () => {
    seedSession('tok-1')
    render(<App />)
    await screen.findByText('Order book')
    await waitFor(() => expect(FakeWS.all).toHaveLength(2))
    expect(screen.getByTestId('conn-status').textContent).toBe('Connecting')
    const { market, priv } = sockets()
    await act(() => market!.open())
    expect(screen.getByTestId('conn-status').textContent).toBe('Connecting') // until both connections are up
    await act(() => priv!.open())
    expect(screen.getByTestId('conn-status').textContent).toBe('Connected')
    await act(() => market!.drop())
    expect(screen.getByTestId('conn-status').textContent).toBe('Disconnected, reconnecting…')
  })

  it('界面上不再有「演示数据」「未接后端」之类的说法', async () => {
    await loggedIn()
    expect(screen.queryByText(/demo data/i)).toBeNull()
    expect(screen.queryByText(/no backend|sample data|not started/i)).toBeNull()
  })
})

describe('活数据与合约精度', () => {
  it('订阅五个频道（行情三个走公共连接，委托与成交走私有连接）；盘口/最新价/委托来自接口；切合约后价格跟着精度变', async () => {
    const ws = await loggedIn()
    // 行情条另订四个行情统计频道
    expect(ws.market.sent[0]).toEqual({ op: 'subscribe', channels: ['ticker.BTC_USDT', 'mark.BTC_USDT', 'index.BTC_USDT', 'funding.BTC_USDT', 'kline.BTC_USDT.1m', 'trades.BTC_USDT', 'depth.BTC_USDT', 'tob.BTC_USDT'] })
    expect(ws.priv.sent[0]).toEqual({ op: 'login', req_id: 'login', token: 'tok-1' })
    expect(ws.priv.sent[1]).toEqual({ op: 'subscribe', channels: ['orders', 'fills', 'platform'] })
    await screen.findAllByText('65125.50000')
    expect(screen.getAllByText('65124.50000').length).toBeGreaterThan(0) // K 线收盘 -> 最新价
    expect(screen.getByTestId('chart').getAttribute('data-scale')).toBe('5')
    expect(screen.getByTestId('chart').getAttribute('data-count')).toBe('1')
    // 委托来自 GET /api/v1/orders，带 Bearer
    await screen.findByText('Open')
    expect(callsTo('GET', '/api/v1/orders')[0]?.headers).toHaveProperty('Authorization', 'Bearer tok-1')

    fireEvent.click(screen.getByRole('button', { name: 'ETH/USDT' }))
    await act(() => ws.push(depthFrame('ETH_USDT', '1', [['3250.5000', '0.400000']])))
    await screen.findByText('3250.5000')
    expect(screen.queryByText('65125.50000')).toBeNull()
    expect(screen.getByTestId('chart').getAttribute('data-scale')).toBe('4')
    // 行情条、K 线各自随合约重建，它们的频道单独退订、重订；盘口等三个频道照旧换。只看每种操作覆盖的频道，不管分成几条消息
    const rest = ws.market.sent.slice(1) as { op: string; channels: string[] }[]
    const chans = (op: string) => rest.filter((m) => m.op === op).flatMap((m) => m.channels).sort()
    const of = (sym: string) => ['ticker', 'mark', 'index', 'funding', 'depth', 'trades', 'tob'].map((k) => `${k}.${sym}`).concat(`kline.${sym}.1m`).sort()
    expect(chans('unsubscribe')).toEqual(of('BTC_USDT'))
    expect(chans('subscribe')).toEqual(of('ETH_USDT'))
    expect(ws.priv.sent).toHaveLength(2) // 换合约时私有流的订阅不动（交易数据层在按合约重建的那一层外面）
  })

  it('公共行情网关没有的统计频道得 1004：行情条自己降级，页面没有错误条，也不显示服务端原文', async () => {
    const ws = await loggedIn()
    const unknown = (channel: string) => ({ type: 'error', channel, err_code: 1004, err_msg: '未知頻道：' + channel + '（可用：depth.{symbol}）', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-x', data: null })
    await act(() => ws.push(unknown('ticker.BTC_USDT')))
    await act(() => ws.push(unknown('mark.BTC_USDT')))
    expect(screen.queryByRole('alert')).toBeNull()
    expect(document.body.textContent).not.toContain('未知頻道')
    expect(screen.getByRole('button', { name: '24-hour statistics are not available in this environment' })).toBeTruthy()
    // 别的真实错误仍然显示，但是本站文案加错误码，不是服务端原文
    await act(() => ws.push({ ...unknown('depth.BTC_USDT'), err_code: 9001 }))
    const bar = screen.getByRole('alert').textContent ?? ''
    expect(bar).toContain('9001')
    expect(bar).not.toContain('未知')
  })

  it('私有流上账户、仓位、平台状态频道得 1004（这个部署没有）：静默降级，页面没有 alert；别的错误仍显示', async () => {
    const ws = await loggedIn()
    const unknown = (channel: string, code = 1004) => ({ type: 'error', channel, err_code: code, err_msg: '未知頻道：' + channel, retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-x', data: null })
    for (const ch of ['account', 'positions', 'platform']) await act(() => ws.priv.push(unknown(ch)))
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.queryByText('Live connection error')).toBeNull()
    expect(document.body.textContent).not.toContain('未知頻道')
    // 同一个频道上不是 1004 的错误是真错误：本站文案加错误码与频道
    await act(() => ws.priv.push(unknown('positions', 9001)))
    expect((await screen.findAllByText('Live connection error')).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/9001 · positions/).length).toBeGreaterThan(0)
    expect(document.body.textContent).not.toContain('未知頻道')
  })

  it('真盘口空就显示空，真 K 线为空就说没有', async () => {
    const ws = await loggedIn()
    fireEvent.click(screen.getByRole('button', { name: 'ETH/USDT' }))
    await act(() => ws.push(depthFrame('ETH_USDT', '0', [])))
    await screen.findByText('The order book is empty')
    expect(screen.getByText('This contract has no trades yet, so there are no candles.')).toBeTruthy()
    expect(screen.getByTestId('chart').getAttribute('data-count')).toBe('0')
  })

  it('WS 增量：绝对量覆盖、qty "0" 清空；连续增量不触发任何 REST 深度请求', async () => {
    const ws = await loggedIn()
    await screen.findAllByText('65125.50000')
    await act(() => ws.push(deltaFrame('4', [['65125.50000', '0.80000000']], [['65130.00000', '0.00000000']])))
    await screen.findAllByText('0.80000000') // 最优档的「数量」与「累计」同值，两列都显示
    expect(screen.queryByText('65130.00000')).toBeNull()
    for (let i = 5; i < 40; i++) await act(() => ws.push(deltaFrame(String(i), [['6512550000', String(80000000 + i)]])))
    await screen.findAllByText('0.80000039')
    expect(calls.filter((c) => c.url.startsWith('/api/v1/market/depth'))).toEqual([])
  })

  it('繁忙盘口：跳号后拉快照期间到达的增量被缓冲重放，只发一次 /api/v1/market/depth，盘口不丢档', async () => {
    let release: (r: Response) => void = () => undefined
    handlers['GET /api/v1/market/depth?symbol=BTC_USDT'] = () => { throw new Error('用 deferred 版本') }
    const pending = new Promise<Response>((r) => { release = r })
    const orig = globalThis.fetch
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) =>
      url.startsWith('/api/v1/market/depth') ? (calls.push({ method: 'GET', url, headers: {}, body: undefined }), pending) : (orig as typeof fetch)(url, init)))
    const ws = await loggedIn()
    await screen.findAllByText('65125.50000')
    // 漏了 4：5 到达时断档 -> 发起唯一一次拉取
    await act(() => ws.push(deltaFrame('5', [['65125.50000', '0.50000000']])))
    // 拉取在飞：6、7、8 到达（新增 3 个买档），并且又来了断档的 12（缺 9..11）
    await act(() => ws.push(deltaFrame('6', [['65120.00000', '0.10000000']])))
    await act(() => ws.push(deltaFrame('7', [['65110.00000', '0.20000000']])))
    await act(() => ws.push(deltaFrame('8', [['65100.00000', '0.30000000']])))
    expect(calls.filter((c) => c.url.startsWith('/api/v1/market/depth'))).toHaveLength(1)
    // 快照 S=5 落地：5 的结果已含在快照里；6、7、8 重放
    release(json(200, depthFrame('BTC_USDT', '5', [['65125.50000', '0.50000000']])))
    await screen.findByText('65110.00000')
    expect(screen.getByText('65120.00000')).toBeTruthy()
    expect(screen.getByText('65100.00000')).toBeTruthy()
    expect(screen.getAllByText('0.50000000').length).toBeGreaterThan(0)
    await act(() => ws.push(deltaFrame('9', [['65090.00000', '0.40000000']])))
    await screen.findByText('65090.00000')
    expect(calls.filter((c) => c.url.startsWith('/api/v1/market/depth'))).toHaveLength(1)
  })

  it('确认帧不会冲掉盘口', async () => {
    const ws = await loggedIn()
    await screen.findAllByText('65125.50000')
    await act(() => ws.push({ type: 'subscribed', channel: 'depth.BTC_USDT' }))
    expect(screen.getAllByText('65125.50000').length).toBeGreaterThan(0)
  })

  it('成交帧更新最新价；fills/orders 帧触发重拉列表', async () => {
    const ws = await loggedIn()
    await screen.findByText('Open')
    const n = openOrderCalls().length
    handlers['GET /api/v1/orders'] = () => json(200, [order('3', 'ORDER_STATUS_FILLED', { filled_qty: '1.00000000', remaining_qty: '0.00000000' })])
    handlers['GET /api/v1/fills'] = () => json(200, [{ trade_id: '2', exch_order_id: '3', symbol: 'BTC_USDT', side: 'SIDE_BUY', price: '65125.50000', qty: '1.00000000', role: 'LIQUIDITY_MAKER', ts_ns: '1791378410730759000' }])
    await act(() => ws.push({ channel: 'trades.BTC_USDT', type: 'trade', data: { seq_no: '12', ts_ns: '1', symbol: 'BTC_USDT', trade: { trade_id: '2', price: '65127.77000', qty: '0.00000001', taker_side: 'SIDE_SELL' } } }))
    expect((await screen.findAllByText('65127.77000')).length).toBeGreaterThan(0)
    await act(() => ws.push({ channel: 'fills', type: 'fill', data: { trade_id: '2', exch_order_id: '3', symbol: 'BTC_USDT', side: 'SIDE_BUY', price: '65125.50000', qty: '1.00000000', role: 'LIQUIDITY_MAKER', ts_ns: '1' } }))
    await screen.findByText('Filled', { selector: '.ui-tag' })
    expect(openOrderCalls().length).toBeGreaterThan(n)
    fireEvent.mouseDown(screen.getByRole('tab', { name: /Trades/ }), { button: 0 })
    expect(await screen.findByText('Maker')).toBeTruthy()
  })

  it('重连后整体重拉（补断线期间漏掉的）', async () => {
    const ws = await loggedIn()
    await screen.findByText('Open')
    const n = openOrderCalls().length
    await act(() => ws.priv.drop())
    await waitFor(() => expect(FakeWS.all).toHaveLength(3), { timeout: 3000 })
    await act(() => FakeWS.all[2]?.open())
    await waitFor(() => expect(openOrderCalls().length).toBeGreaterThan(n))
    expect(FakeWS.all[2]?.sent[0]).toEqual({ op: 'login', req_id: 'login', token: 'tok-1' })
    expect(FakeWS.all[2]?.sent[1]).toEqual({ op: 'subscribe', channels: ['orders', 'fills', 'platform'] })
  })
})

describe('下单', () => {
  beforeEach(() => setPref('confirmOrder', false))
  const form = () => screen.getByTestId('order-form')
  const fill = (price: string, qty: string) => {
    const f = within(form())
    if (price !== '') fireEvent.change(f.getByLabelText('Price (USDT)'), { target: { value: price } })
    fireEvent.change(f.getByLabelText('Quantity'), { target: { value: qty } })
    return f
  }

  it('前端先按合约 tick/step 校验，不通过就不发请求', async () => {
    await loggedIn()
    const f = fill('65123.455', '1')
    fireEvent.click(f.getByRole('button', { name: /^Buy BTC$/ }))
    expect(f.getByText(/Price can have at most 2 decimals|Price must be a multiple of/)).toBeTruthy()
    expect(callsTo('POST', '/api/v1/orders')).toEqual([])
  })

  it('通过后 POST /api/v1/orders：十进制字符串、枚举名、新的幂等键；成功显示受理提示', async () => {
    handlers['POST /api/v1/orders'] = () => json(202, { exch_order_id: '7', client_order_id: 'web-7' })
    await loggedIn()
    const f = fill('65125.5', '1.2')
    fireEvent.click(f.getByRole('button', { name: /^Buy BTC$/ }))
    expect(await screen.findByText('Order accepted')).toBeTruthy()
    const [c] = callsTo('POST', '/api/v1/orders')
    expect(c?.headers).toHaveProperty('Authorization', 'Bearer tok-1')
    expect(c?.body).toMatchObject({
      symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC',
      price: '65125.50000', qty: '1.20000000',
    })
    expect(c?.body).not.toHaveProperty('reduce_only')
    expect((c?.body as { client_order_id: string }).client_order_id).toMatch(/^web-/)
  })

  it('默认下单前确认：弹窗写明方向、数量与价格，确认后才发请求', async () => {
    setPref('confirmOrder', true)
    handlers['POST /api/v1/orders'] = () => json(202, { exch_order_id: '7', client_order_id: 'web-7' })
    await loggedIn()
    const f = fill('65125.5', '1.2')
    fireEvent.click(f.getByRole('button', { name: /^Buy BTC$/ }))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog.textContent).toContain('Buy 1.20000000 BTC @ 65125.50000 USDT')
    expect(callsTo('POST', '/api/v1/orders')).toEqual([])
    fireEvent.click(within(dialog).getByRole('button', { name: 'Place order' }))
    await waitFor(() => expect(callsTo('POST', '/api/v1/orders')).toHaveLength(1))
  })

  it('被拒：显示本站按错误码给的文案（服务端原文只在详情里）；RETRY_NEVER 不给重试按钮', async () => {
    handlers['POST /api/v1/orders'] = () => json(422, env(1013, '价格不符最小变动价位', 'RETRY_NEVER'))
    await loggedIn()
    const f = fill('65125.5', '1')
    fireEvent.click(f.getByRole('button', { name: /^Buy BTC$/ }))
    expect(await f.findByText(/does not match the minimum price increment/)).toBeTruthy()
    expect(f.queryByText(/价格不符最小变动价位/)).toBeNull()
    expect(f.queryByRole('button', { name: 'Retry' })).toBeNull()
  })

  it('RETRY_AFTER_OWN_ACTION 也不给重试；RETRY_AFTER_WAIT 给，但不自动重试，点了才再发一次且用同一个 client_order_id', async () => {
    handlers['POST /api/v1/orders'] = () => json(409, env(6002, '同一幂等键配了不同的请求体', 'RETRY_AFTER_OWN_ACTION'))
    await loggedIn()
    let f = fill('65125.5', '1')
    fireEvent.click(f.getByRole('button', { name: /^Buy BTC$/ }))
    await f.findByText(/conflicts with an earlier one/)
    expect(f.queryByRole('button', { name: 'Retry' })).toBeNull()

    handlers['POST /api/v1/orders'] = () => json(429, env(3014, '太频繁', 'RETRY_AFTER_WAIT'))
    f = fill('65125.5', '1.1')
    fireEvent.click(f.getByRole('button', { name: /^Buy BTC$/ }))
    const retry = await f.findByRole('button', { name: 'Retry' })
    const n = callsTo('POST', '/api/v1/orders').length
    await new Promise((r) => setTimeout(r, 300))
    expect(callsTo('POST', '/api/v1/orders').length).toBe(n)
    fireEvent.click(retry)
    await waitFor(() => expect(callsTo('POST', '/api/v1/orders').length).toBe(n + 1))
    const ids = callsTo('POST', '/api/v1/orders').slice(-2).map((c) => (c.body as { client_order_id: string }).client_order_id)
    expect(ids[0]).toBe(ids[1])
  })

  it('下单后无论成败都重拉委托（被拒的单服务端也会记一行）', async () => {
    handlers['POST /api/v1/orders'] = () => json(429, env(3014, '太频繁', 'RETRY_AFTER_WAIT'))
    await loggedIn()
    await screen.findByText('Open')
    const n = openOrderCalls().length
    const f = fill('65125.5', '1')
    fireEvent.click(f.getByRole('button', { name: /^Buy BTC$/ }))
    await waitFor(() => expect(openOrderCalls().length).toBeGreaterThan(n))
  })

  it('没有市价单入口；只减仓会随请求发出', async () => {
    handlers['POST /api/v1/orders'] = () => json(202, { exch_order_id: '8', client_order_id: 'web-8' })
    await loggedIn()
    const f = within(form())
    expect(f.queryByText('Market')).toBeNull()
    expect(f.getAllByRole('combobox')).toHaveLength(1) // 只有有效方式
    fireEvent.click(f.getByRole('checkbox', { name: 'Reduce-only' }))
    fill('65125.5', '0.5')
    fireEvent.click(f.getByRole('button', { name: /^Buy BTC$/ }))
    // 只减仓单始终确认
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Place order' }))
    await waitFor(() => expect(callsTo('POST', '/api/v1/orders')).toHaveLength(1))
    expect(callsTo('POST', '/api/v1/orders')[0]?.body).toMatchObject({ type: 'ORDER_TYPE_LIMIT', reduce_only: true, qty: '0.50000000' })
  })
})

describe('委托列表与撤单', () => {
  it('被拒的行（历史委托页签）显示本站文案；已结束的单没有撤单按钮', async () => {
    handlers['GET /api/v1/orders'] = () => json(200, [
      order('5', 'ORDER_STATUS_REJECTED', { err_code: 4011, err_msg: '市价单遇到空的对手盘', remaining_qty: '0.00000000' }),
      order('3', 'ORDER_STATUS_NEW'),
    ])
    await loggedIn()
    fireEvent.mouseDown(screen.getByRole('tab', { name: /Order history/ }), { button: 0 })
    await screen.findByText(/no orders on the other side of the order book/)
    expect(screen.queryByText(/市价单遇到空的对手盘/)).toBeNull()
    expect(screen.getAllByRole('row').slice(1).every((r) => within(r).queryByRole('button', { name: 'Cancel' }) === null)).toBe(true)
  })

  it('撤单后用原委托号读取终态，并刷新当前委托', async () => {
    handlers['DELETE /api/v1/order?order_id=3'] = () => json(202, { exch_order_id: '3', client_order_id: 'web-3' })
    handlers['GET /api/v1/order?order_id=3'] = () => json(200, order('3', 'ORDER_STATUS_CANCELED'))
    await loggedIn()
    const row = (await screen.findByText('Open')).closest('tr') as HTMLElement
    const n = openOrderCalls().length
    fireEvent.click(within(row).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(callsTo('DELETE', '/api/v1/order')).toHaveLength(1))
    expect(callsTo('DELETE', '/api/v1/order')[0]?.url).toBe('/api/v1/order?order_id=3')
    expect(callsTo('DELETE', '/api/v1/order')[0]?.headers).toHaveProperty('Authorization', 'Bearer tok-1')
    expect(await screen.findByText('Cancel request accepted')).toBeTruthy()
    await waitFor(() => expect(openOrderCalls().length).toBeGreaterThan(n))
    fireEvent.click(screen.getByRole('button', { name: 'Check status of order 3' }))
    expect(await screen.findByText('Order 3: Cancelled')).toBeTruthy()
    expect(callsTo('GET', '/api/v1/order')).toMatchObject([{ url: '/api/v1/order?order_id=3', headers: { Authorization: 'Bearer tok-1' } }])
    expect(callsTo('DELETE', '/api/v1/order')).toHaveLength(1)
  })

  it('撤单明确失败时给出本站文案', async () => {
    handlers['DELETE /api/v1/order?order_id=3'] = () => json(404, env(1017, '委托不存在'))
    await loggedIn()
    const row = (await screen.findByText('Open')).closest('tr') as HTMLElement
    fireEvent.click(within(row).getByRole('button', { name: 'Cancel' }))
    expect(await screen.findByText('Could not cancel order 3')).toBeTruthy()
  })

  it('换合约后丢弃旧撤单请求的迟到受理回执', async () => {
    let complete: (response: Response) => void = () => undefined
    handlers['DELETE /api/v1/order?order_id=3'] = () => new Promise((resolve) => { complete = resolve })
    handlers['GET /api/v1/orders?status=open&symbol=ETH_USDT&limit=500'] = () => json(200, [])
    await loggedIn()
    const row = (await screen.findByText('Open')).closest('tr') as HTMLElement
    fireEvent.click(within(row).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(callsTo('DELETE', '/api/v1/order')).toHaveLength(1))
    fireEvent.click(screen.getByRole('button', { name: 'ETH/USDT' }))
    await waitFor(() => expect(openOrderCalls().some((c) => c.url.includes('ETH_USDT'))).toBe(true))
    const orderReads = openOrderCalls().length
    await act(async () => { complete(json(202, { exch_order_id: '3', client_order_id: 'web-3' })) })
    expect(screen.queryByText('Cancel request accepted')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Check status of order 3' })).toBeNull()
    expect(openOrderCalls()).toHaveLength(orderReads)
  })

  it('全部撤单始终确认，确认后按合约 DELETE /api/v1/orders?symbol=', async () => {
    handlers['DELETE /api/v1/orders?symbol=BTC_USDT'] = () => json(200, { accepted: '1', skipped: '0', failed: '0', more: false })
    await loggedIn()
    await screen.findByText('Open')
    fireEvent.click(screen.getByRole('button', { name: 'Cancel all' }))
    const dialog = await screen.findByRole('alertdialog')
    expect(callsTo('DELETE', '/api/v1/orders')).toEqual([])
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel all' }))
    await waitFor(() => expect(callsTo('DELETE', '/api/v1/orders')).toHaveLength(1))
    expect(await screen.findByText('Cancel requests accepted: 1')).toBeTruthy()
  })

  it('列表请求显式带上合约与一页的条数，不靠服务端默认值', async () => {
    await loggedIn()
    await waitFor(() => expect(openOrderCalls().length).toBeGreaterThan(0))
    expect(openOrderCalls()[0]?.url).toEqual('/api/v1/orders?status=open&symbol=BTC_USDT&limit=500')
  })

  it('一页满了就说出来，不让徽标上的数字看起来像总数', async () => {
    // 这是分页带来的后果：做市账户有几十万张单，徽标显示 500 而客户以为那就是全部。
    handlers['GET /api/v1/orders'] = () => json(200, Array.from({ length: 500 }, (_, i) => order(String(i + 1), 'ORDER_STATUS_NEW')))
    await loggedIn()
    expect(await screen.findByText(/Latest 500 only/)).toBeTruthy()
    expect(screen.getByRole('tab', { name: /Open orders/ }).textContent).toContain('500+')
  })

  it('一页没满就不提示', async () => {
    await loggedIn()
    await screen.findByText('Open')
    expect(screen.queryByText(/Latest \d+ only/)).toBeNull()
  })

  it('退出：服务端确认（200）后才清状态回登录页', async () => {
    await loggedIn()
    await logoutUi()
    await screen.findByRole('button', { name: 'Log in' })
    expect(sessionStorage.getItem(USER_KEY)).toBeNull()
    expect(callsTo('POST', '/api/v1/auth/logout')[0]?.headers).toHaveProperty('Authorization', 'Bearer tok-1')
  })

  it('退出得 9001：不清状态、不回登录页，保留令牌重试直到 200；期间不刷新令牌', async () => {
    await loggedIn()
    const refreshes = callsTo('POST', '/api/v1/auth/refresh').length
    let n = 0
    handlers['POST /api/v1/auth/logout'] = () => ++n < 3 ? json(503, env(9001, '稍后重试', 'RETRY_BACKOFF')) : json(200, {})
    await logoutUi()
    expect(await screen.findByTestId('leaving')).toBeTruthy()
    expect(JSON.parse(sessionStorage.getItem(USER_KEY) ?? '{}')).toEqual({ username: 'alpha', logoutPending: true })
    await screen.findByRole('button', { name: 'Log in' }, { timeout: 6000 })
    expect(n).toBe(3)
    expect(callsTo('POST', '/api/v1/auth/logout').every((c) => c.headers['Authorization'] === 'Bearer tok-1')).toBe(true)
    expect(callsTo('POST', '/api/v1/auth/refresh')).toHaveLength(refreshes)
    expect(sessionStorage.getItem(USER_KEY)).toBeNull()
  })

  it('上一次注销没确认就刷新了页面：不刷新令牌，凭 cookie 接着注销，成功后回登录页', async () => {
    sessionStorage.setItem(USER_KEY, JSON.stringify({ username: 'alpha', logoutPending: true }))
    render(<App />)
    await screen.findByRole('button', { name: 'Log in' })
    expect(callsTo('POST', '/api/v1/auth/refresh')).toHaveLength(0)
    expect(callsTo('POST', '/api/v1/auth/logout')).toHaveLength(1)
    expect(callsTo('POST', '/api/v1/auth/logout')[0]?.headers).not.toHaveProperty('Authorization')
  })
})

describe('拒绝委托的未知指纹展示', () => {
 it('零值指纹显示三处破折号，方向不使用买卖颜色', async () => {
  handlers['GET /api/v1/orders'] = () => json(200, [order('9', 'ORDER_STATUS_REJECTED', { side: 'SIDE_UNSPECIFIED', type: 'ORDER_TYPE_UNSPECIFIED', tif: 'TIME_IN_FORCE_UNSPECIFIED', remaining_qty: '0.00000000', err_code: 1001 })])
  await loggedIn()
  fireEvent.mouseDown(screen.getByRole('tab', { name: /Order history/ }), { button: 0 })
  const tag = await screen.findByText('Rejected', { selector: '.ui-tag' })
  const row = tag.closest('tr')!
  expect(within(row).getAllByText('—').length).toBeGreaterThanOrEqual(2) // 方向、有效方式
  expect(within(row).queryByText('Buy')).toBeNull()
  expect(within(row).queryByText('Sell')).toBeNull()
 })
})


describe('asynchronous report visibility', () => {
  const tob = (symbol: string, seq: string, bid = '6512345000', ask = '0') => ({ channel: `tob.${symbol}`, type: 'tob', data: {
    symbol, bid_price: bid, bid_qty: bid === '0' ? '0' : '100000000', ask_price: ask, ask_qty: ask === '0' ? '0' : '200000000', depth_seq: seq, ts_ns: '1760000000000001000',
  } })
  it('renders both sides, updates later frames and clears/isolates TOB when switching symbols', async () => {
    const ws = await loggedIn()
    expect(screen.getByLabelText('Best bid and ask').textContent).toBe('Bid — · Ask —')
    await act(() => ws.push(tob('BTC_USDT', '9007199254740993')))
    expect(screen.getByLabelText('Best bid and ask').textContent).toBe('Bid 65123.45000 · Ask —')
    await act(() => ws.push({ channel: 'tob.BTC_USDT', type: 'subscribed' }))
    expect(screen.getByLabelText('Best bid and ask').textContent).toContain('65123.45000')
    await act(() => ws.push(tob('BTC_USDT', '9007199254740994', '0', '6513000000')))
    expect(screen.getByLabelText('Best bid and ask').textContent).toBe('Bid — · Ask 65130.00000')
    fireEvent.click(screen.getByRole('button', { name: 'ETH/USDT' }))
    expect(screen.getByLabelText('Best bid and ask').textContent).toBe('Bid — · Ask —')
    await act(() => ws.push(tob('BTC_USDT', '9007199254740995')))
    expect(screen.getByLabelText('Best bid and ask').textContent).toBe('Bid — · Ask —')
    await act(() => ws.push(tob('ETH_USDT', '1', '32505000', '32510000')))
    expect(screen.getByLabelText('Best bid and ask').textContent).toBe('Bid 3250.5000 · Ask 3251.0000')
  })
  // 旧的「列表整表查询」（?limit=500）不再有人发：委托与成交归交易包，一个委托事件只引起它自己的一次重拉
  const legacyListCalls = () => calls.filter((c) => c.method === 'GET' && /^\/api\/v1\/(orders|fills)\?limit=/.test(c.url))
  it('a send failure is a toast in site copy with the code; the server text and ids are not pasted in; the list is re-read once', async () => {
    const ws = await loggedIn()
    await screen.findByText('Open')
    const n = openOrderCalls().length
    await act(() => ws.push({ channel: 'orders', type: 'send_failed', data: {
      ...env(9003, 'Send failed', 'RETRY_BACKOFF'), retry_after_ms: '1234', request_id: 'request-send', exch_order_id: '9007199254740993', client_order_id: 'client-failed',
    } }))
    expect((await screen.findAllByText('Order did not reach matching')).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/temporarily unavailable.* \(9003\)/).length).toBeGreaterThan(0)
    expect(document.body.textContent).not.toContain('Send failed')
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.getByText('Open')).toBeTruthy()
    expect(screen.queryByText('9007199254740993', { selector: 'td' })).toBeNull()
    await waitFor(() => expect(openOrderCalls().length).toBe(n + 1))
    expect(legacyListCalls()).toEqual([])
    expect(callsTo('POST', '/api/v1/orders')).toEqual([])
  })
  it.each(['cancel_rejected', 'order_updated'])('%s: a toast in site copy right away, no server text, and the row changes only when the re-read says so', async (body) => {
    const ws = await loggedIn()
    await screen.findByText('Open')
    const n = openOrderCalls().length
    const error = { ...env(4006, 'Cancellation reason', 'RETRY_AFTER_OWN_ACTION'), retry_after_ms: '777', request_id: 'request-cancel' }
    const value = body === 'cancel_rejected' ? { exch_order_id: '3', account_id: '5', error } : {
      exch_order_id: '3', account_id: '5', error, status: 'ORDER_STATUS_CANCELED', filled_qty: '0.00000000', remaining_qty: '0.00000000', last_price: '0.00000', last_qty: '0.00000000',
    }
    await act(() => ws.push({ channel: 'orders', type: 'event', data: { seq_no: '90', ts_ns: '1', symbol: 'BTC_USDT', [body]: value } }))
    expect((await screen.findAllByText(body === 'cancel_rejected' ? 'Cancel rejected' : 'Order update failed')).length).toBeGreaterThan(0)
    expect(document.body.textContent).not.toContain('Cancellation reason')
    expect(screen.getByText('Open')).toBeTruthy()
    handlers['GET /api/v1/orders'] = () => json(200, [])
    await waitFor(() => expect(openOrderCalls().length).toBe(n + 1))
    await waitFor(() => expect(screen.queryByText('Open')).toBeNull())
    expect(legacyListCalls()).toEqual([])
  })
  it('cancels pending refreshes and detaches callbacks on unmount', async () => {
    const ws = await loggedIn()
    await screen.findByText('Open')
    await act(() => ws.push({ channel: 'orders', type: 'send_failed', data: { ...env(9003, 'Send failed'), exch_order_id: '9', client_order_id: 'client-9' } }))
    const n = openOrderCalls().length
    cleanup()
    for (const w of [ws.market, ws.priv]) expect([w.onopen, w.onmessage, w.onclose, w.onerror]).toEqual([null, null, null, null])
    await new Promise((r) => setTimeout(r, 200))
    expect(openOrderCalls().length).toBe(n)
  })
})

describe('live refresh failure and recovery', () => {
  it('malformed TOB reports a decode error without replacing the last good quote', async () => {
    const ws = await loggedIn()
    const data = { symbol: 'BTC_USDT', bid_price: '65123.45000', bid_qty: '0.00000001', ask_price: '0.00000', ask_qty: '0.00000000', depth_seq: '1', ts_ns: '1' }
    await act(() => ws.push({ channel: 'tob.BTC_USDT', type: 'tob', data }))
    await act(() => ws.push({ channel: 'tob.BTC_USDT', type: 'tob', data: { ...data, bid_price: 6512345000 } }))
    expect(screen.getByRole('alert').textContent).toContain('bid_price')
    expect(screen.getByLabelText('Best bid and ask').textContent).toBe('Bid 65123.45000 · Ask —')
  })
  it('coalesces a burst of reports into one REST refresh without applying event status', async () => {
    const ws = await loggedIn()
    await screen.findByText('Open')
    const n = openOrderCalls().length
    for (let i = 0; i < 20; i++) await act(() => ws.push({ channel: 'orders', type: 'event', data: {
      seq_no: String(20 + i), ts_ns: '1', symbol: 'BTC_USDT', order_updated: {
        exch_order_id: '3', account_id: '5', status: 'ORDER_STATUS_FILLED', filled_qty: '1.00000000', remaining_qty: '0.00000000', last_price: '0.00001', last_qty: '0.00000001', error: null,
      },
    } }))
    expect(screen.getByText('Open')).toBeTruthy()
    expect(screen.queryByRole('alert')).toBeNull()
    await waitFor(() => expect(openOrderCalls().length).toBe(n + 1))
    expect(screen.getByText('Open')).toBeTruthy()
  })
  it('reports a failed reconciliation request and retains the last authoritative row', async () => {
    const ws = await loggedIn()
    await screen.findByText('Open')
    handlers['GET /api/v1/orders'] = () => json(503, env(9003, 'Reconciliation unavailable', 'RETRY_BACKOFF'))
    await act(() => ws.push({ channel: 'orders', type: 'event', data: {
      seq_no: '90', ts_ns: '1', symbol: 'BTC_USDT', cancel_rejected: { exch_order_id: '3', account_id: '5', error: env(1017, 'Missing order') },
    } }))
    // 重拉失败：留着最后一份已知的委托，并说出来（带重试）；服务端原文不显示
    expect(await screen.findByText(/Refresh failed/)).toBeTruthy()
    expect(screen.getByText('Open')).toBeTruthy()
    expect(document.body.textContent).not.toContain('Reconciliation unavailable')
  })
  it('depth resync failure is visible and later snapshots restore the book', async () => {
    const ws = await loggedIn()
    handlers['GET /api/v1/market/depth?symbol=BTC_USDT'] = () => json(503, env(9003, 'Depth unavailable'))
    await act(() => ws.push(deltaFrame('5', [['65125.50000', '0.50000000']])))
    await waitFor(() => expect(screen.getByRole('alert').textContent).toBe('9003 Depth unavailable'))
    await act(() => ws.push(depthFrame('BTC_USDT', '6', [['65125.50000', '0.90000000']])))
    expect((await screen.findAllByText('0.90000000')).length).toBeGreaterThan(0)
  })
  it('shows private stream errors and ignores other-symbol market frames and future frame types', async () => {
    const ws = await loggedIn()
    await act(() => ws.push({ type: 'error', channel: 'orders', ...env(9003, 'Private stream unavailable') }))
    // 私有流上的错误是轻提示：本站文案加错误码与频道；服务端原文不直接显示
    expect((await screen.findAllByText('Live connection error')).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/temporarily unavailable.* \(9003 · orders\)/).length).toBeGreaterThan(0)
    expect(document.body.textContent).not.toContain('Private stream unavailable')
    // 公共行情流上的错误仍在顶部条
    await act(() => ws.market.push({ type: 'error', ...env(9003, 'Market unavailable') }))
    expect(screen.getByRole('alert').textContent).toContain('9003')
    await act(() => ws.push(depthFrame('ETH_USDT', '5', [['3250.5000', '0.000001']])))
    await act(() => ws.push({ channel: 'trades.ETH_USDT', type: 'trade', data: { seq_no: '12', ts_ns: '1', symbol: 'ETH_USDT', trade: { trade_id: '2', price: '3250.5000', qty: '0.000001', taker_side: 'SIDE_SELL' } } }))
    expect(screen.queryByText('3250.5000')).toBeNull()
    await act(() => ws.push({ type: 'error', ...env(9003, 'Connection unavailable') }))
    expect(screen.getByRole('alert').textContent).toBe('The service is temporarily unavailable. Try again shortly; before retrying, check the latest status of your orders and account.（9003）')
    await act(() => ws.push({ channel: 'future.X', type: 'new_type' }))
    await act(() => ws.push({ channel: 'tob.BTC_USDT', type: 'unsubscribed' }))
    expect(screen.getAllByText('65125.50000').length).toBeGreaterThan(0)
    expect(screen.queryByText('3250.5000')).toBeNull()
  })
  it('symbol loading failures show a retry that reloads the contracts', async () => {
    handlers['GET /api/v1/market/instruments'] = () => json(503, env(9003, 'Symbols unavailable'))
    seedSession('tok-1')
    render(<App />)
    expect((await screen.findByRole('alert')).textContent).toMatch(/^Failed to load contracts/) // 本站文案；服务端原文只在详情里
    expect(screen.queryByText(/Symbols unavailable/)).toBeNull()
    handlers['GET /api/v1/market/instruments'] = () => new Response(symbolsJson, { status: 200 })
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByText('Order book')).toBeTruthy()
  })
  it('empty contract lists are reported instead of constructing an invalid board', async () => {
    handlers['GET /api/v1/market/instruments'] = () => json(200, [])
    seedSession('tok-1')
    render(<App />)
    expect(await screen.findByText('The server returned no contracts.')).toBeTruthy()
    expect(FakeWS.all).toEqual([])
  })
})
