// @vitest-environment jsdom
// 首页：整站渲染（真路由、真会话）。行情走真读取（fetch 替身），账户概况走资产包的模拟后端。
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installAssetsMock } from '../../api/assetsMock'
import { resetSessionForTest } from '../../api/session'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { setLanguage } from '../../shared/i18n'
import { getPref, resetPrefsForTest, setPref } from '../../shared/prefs/prefs'

vi.mock('../market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const grant = { token: 'tok-1', expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 }
const notThere = () => json(404, { err_code: 1017, err_msg: '路由不存在', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null })

class FakeWS {
  static all: FakeWS[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  sent: { op: string; channels?: string[] }[] = []
  constructor(readonly url: string) {
    FakeWS.all.push(this)
    setTimeout(() => this.onopen?.({}), 0)
  }
  send(d: string) { this.sent.push(JSON.parse(d) as { op: string; channels?: string[] }) }
  close() {}
}
/** 所有连接上发过的订阅／退订的频道（按先后）。 */
const ops = (op: string) => FakeWS.all.flatMap((w) => w.sent.filter((m) => m.op === op).flatMap((m) => m.channels ?? []))

const tick = (symbol: string, last: string, pct: string) => ({ symbol, available: true, open: last, high: last, low: last, last, change: '0.00', change_pct: pct, volume: '1234.5000', quote_volume: '9999999.000000' })
let tickers: Response | (() => Response) = () => notThere()
let loggedIn = false
let instruments = symbolsJson
let previewCandles = () => json(200, [])
let previewDepth = () => notThere()
let tickerCalls = 0
let remove: (() => void) | null = null

beforeEach(() => {
  sessionStorage.clear()
  localStorage.clear()
  resetPrefsForTest()
  resetSessionForTest()
  resetCapabilitiesForTest()
  loggedIn = false
  FakeWS.all = []
  instruments = symbolsJson
  previewCandles = () => json(200, [])
  previewDepth = () => notThere()
  tickerCalls = 0
  tickers = () => notThere()
  vi.stubGlobal('WebSocket', FakeWS)
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => undefined, removeEventListener: () => undefined }))
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    const key = `${init?.method ?? 'GET'} ${url.split('?')[0]}`
    if (key === 'POST /api/v1/auth/refresh') return loggedIn ? json(200, grant) : json(401, { err_code: 2009, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null })
    if (key === 'GET /api/v1/market/instruments') return new Response(instruments, { status: 200 })
    if (url === '/api/v1/market/klines?symbol=BTC_USDT&interval=1h&limit=16') return previewCandles()
    if (url === '/api/v1/market/depth?symbol=BTC_USDT') return previewDepth()
    if (key === 'GET /api/v1/market/ticker') tickerCalls += 1
    if (key === 'GET /api/v1/market/ticker') return typeof tickers === 'function' ? tickers() : tickers.clone()
    return notThere()
  }))
})
afterEach(() => {
  cleanup()
  remove?.()
  remove = null
  vi.unstubAllGlobals()
})

const start = (opts: { loggedIn?: boolean; assets?: boolean } = {}) => {
  loggedIn = opts.loggedIn === true
  if (loggedIn) sessionStorage.setItem('matching.user', JSON.stringify({ username: 'alpha' }))
  if (opts.assets === true) remove = installAssetsMock({ delayMs: 0 })
  window.history.replaceState(null, '', '/')
  return render(<App />)
}

describe('首页', () => {
  it('未登录：主视觉、立即交易、注册，以及注册引导；没有账户概况', async () => {
    start()
    const hero = await screen.findByRole('region', { name: 'Professional perpetual contract trading' })
    expect(within(hero).getByRole('link', { name: 'Trade now' }).getAttribute('href')).toBe('/trade')
    expect(within(hero).getByRole('link', { name: 'Sign up' }).getAttribute('href')).toBe('/register')
    expect(screen.getByTestId('home-cta')).toBeTruthy()
    expect(screen.queryByTestId('home-account')).toBeNull()
  })

  it('立即交易直接去 /trade（上次看的合约由交易页自己处理）', async () => {
    setPref('lastSymbol', 'ETH_USDT')
    start()
    const hero = await screen.findByRole('region', { name: 'Professional perpetual contract trading' })
    expect(within(hero).getByRole('link', { name: 'Trade now' }).getAttribute('href')).toBe('/trade')
  })

  it('shows the real BTC candles and both book sides, independently of the contract list', async () => {
    previewCandles = () => json(200, [
      { open_time_ns: '1791378000000000000', open: '45100.01000', high: '45200.00000', low: '45000.00000', close: '45150.02000', volume: '0.10000000', quote_volume: '4515.000000', trade_count: '1' },
    ])
    previewDepth = () => json(200, {
      channel: 'depth.BTC_USDT', type: 'snapshot', depth_seq: '3',
      data: { seq_no: '8', ts_ns: '1', symbol: 'BTC_USDT', book_delta: {
        bids: [{ price: '45123.45000', qty: '0.10000000' }],
        asks: [{ price: '45123.46000', qty: '0.20000000' }],
      } },
    })
    tickers = () => json(200, [tick('BTC_USDT', '65123.45000', '-1.250000')])
    start()
    const hero = await screen.findByRole('region', { name: 'Professional perpetual contract trading' })
    expect(await within(hero).findByText('45123.45000')).toBeTruthy()
    expect(within(hero).getByText('45123.46000')).toBeTruthy()
    expect(hero.querySelectorAll('.hm-preview-candle')).toHaveLength(1)
    expect(within(hero).queryByText('Illustrative data')).toBeNull()
    expect(within(hero).queryByText('65123.45000')).toBeNull()
    const snapshot = await screen.findByRole('list', { name: 'Market snapshot' })
    const quote = within(snapshot).getByRole('link', { name: /^BTC\/USDT/ })
    await waitFor(() => expect(quote.textContent).toContain('65123.45000'))
    expect(quote.getAttribute('href')).toBe('/trade/BTC_USDT')
    const contracts = await screen.findByRole('list', { name: 'Contracts' })
    await waitFor(() => expect(within(contracts).getByRole('link', { name: /^BTC\/USDT/ }).textContent).toContain('65123.45000'))
    const resources = screen.getByRole('region', { name: 'Learn and build' })
    expect(within(resources).getByRole('link', { name: 'Browse markets' }).getAttribute('href')).toBe('/markets')
    expect(within(resources).getByRole('link', { name: 'REST OpenAPI' }).getAttribute('download')).toBe('openapi.yaml')
    expect(within(resources).getByRole('link', { name: 'WebSocket AsyncAPI' }).getAttribute('download')).toBe('asyncapi.yaml')
  })

  it('shows empty candles and unavailable depth without example prices', async () => {
    start()
    const hero = await screen.findByRole('region', { name: 'Professional perpetual contract trading' })
    expect(await within(hero).findByText('No candles yet')).toBeTruthy()
    expect(await within(hero).findByText('Order book unavailable')).toBeTruthy()
    expect(hero.querySelectorAll('.hm-preview-candle')).toHaveLength(0)
    expect(within(hero).queryByText('66,399.00')).toBeNull()
  })

  it('合约列表：最新价、涨跌（带正负号）、成交量缩写；点行进交易页', async () => {
    tickers = () => json(200, [tick('BTC_USDT', '65123.45000', '-1.250000'), tick('ETH_USDT', '3120.5000', '2.500000')])
    start()
    const list = await screen.findByRole('list', { name: 'Contracts' })
    const btc = await within(list).findByRole('link', { name: /^BTC\/USDT/ })
    expect(btc.getAttribute('href')).toBe('/trade/BTC_USDT')
    await waitFor(() => expect(btc.textContent).toContain('65123.45000'))
    expect(btc.getAttribute('aria-label')).toBeNull()
    expect(btc.textContent).toContain('-1.25%')
    expect(btc.textContent).toContain('1.23K')
    expect(within(list).getByRole('link', { name: /^ETH\/USDT/ }).textContent).toContain('+2.50%')
  })

  it('本环境没有 24 小时行情：显示「—」与说明，不造数字，仍可点进交易页', async () => {
    start() // ticker 回 404/1017
    const list = await screen.findByRole('list', { name: 'Contracts' })
    const btc = await within(list).findByRole('link', { name: /^BTC\/USDT/ })
    await waitFor(() => expect(screen.getByText(/no 24-hour market statistics/)).toBeTruthy())
    expect(btc.textContent).toBe('BTC/USDT———')
    const snapshot = screen.getByRole('list', { name: 'Market snapshot' })
    expect(within(snapshot).getByRole('link', { name: /^BTC\/USDT/ }).textContent).toBe('BTC/USDT——')
    expect(btc.getAttribute('aria-label')).toBeNull() // 链接名取自行内内容
    expect(btc.getAttribute('href')).toBe('/trade/BTC_USDT')
  })

  it('已登录：主按钮换成「去交易」与「资产」，不再显示注册引导；账户概况来自余额（权益、可用）', async () => {
    start({ loggedIn: true, assets: true })
    const hero = await screen.findByRole('region', { name: 'Professional perpetual contract trading' })
    expect(within(hero).getByRole('link', { name: 'Go to trading' })).toBeTruthy()
    expect(within(hero).getByRole('link', { name: 'Assets' }).getAttribute('href')).toBe('/assets')
    expect(screen.queryByTestId('home-cta')).toBeNull()
    const line = await screen.findByTestId('home-account')
    expect(line.textContent).toContain('72,002.973733 USDT')
    expect(line.textContent).toContain('43,702.073733 USDT')
  })

  it('账户概况的币种：有 USDT 用 USDT；没有就取第一个合计不为 0 的；可用不为负', async () => {
    start({ loggedIn: true, assets: true })
    const inner = window.fetch
    window.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const r = await inner(input, init)
      const url = typeof input === 'string' ? input : input instanceof URL ? input.pathname : input.url
      if (!url.startsWith('/api/v1/balance') || mode === 'plain') return r
      const w = (await r.json()) as { assets: { asset: string; trading: { available: string } }[]; risk: { asset: string }[] }
      if (mode === 'noUsdt') { w.assets = w.assets.filter((a) => a.asset !== 'USDT'); w.risk = w.risk.filter((x) => x.asset !== 'USDT') }
      if (mode === 'negative') { w.risk = w.risk.filter((x) => x.asset !== 'USDT'); const u = w.assets.find((a) => a.asset === 'USDT'); if (u) u.trading.available = '-5.000000' }
      return json(200, w)
    }) as typeof fetch
    let mode: 'plain' | 'noUsdt' | 'negative' = 'noUsdt'
    // 页面已经取过一次（USDT）；这里换一份没有 USDT 的余额，重新挂载首页再看
    cleanup()
    window.history.replaceState(null, '', '/')
    render(<App />)
    const line = await screen.findByTestId('home-account')
    expect(line.textContent).toContain('BTC')
    expect(line.textContent).not.toContain('USDT')
    cleanup()
    mode = 'negative'
    render(<App />)
    const line2 = await screen.findByTestId('home-account')
    expect(line2.textContent).toContain('0.000000 USDT') // 可用取正数部分，不显示负数
    expect(line2.textContent).not.toContain('-5')
  })

  it('已登录但余额读口没开：整行账户概况不显示', async () => {
    start({ loggedIn: true })
    await screen.findByRole('region', { name: 'Professional perpetual contract trading' })
    await waitFor(() => expect(screen.getByRole('link', { name: 'Go to trading' })).toBeTruthy())
    await new Promise((r) => setTimeout(r, 30))
    expect(screen.queryByTestId('home-account')).toBeNull()
  })

  it('隐藏金额偏好打开时，账户概况遮住数字', async () => {
    setPref('hideAmounts', true)
    start({ loggedIn: true, assets: true })
    const line = await screen.findByTestId('home-account')
    expect(line.textContent).not.toContain('72,002')
    expect(line.textContent).toContain('••••••')
  })

  it('能力卡只写系统真有的；没有充提币、KYC、赚币', async () => {
    start()
    const features = await screen.findByRole('region', { name: 'Built for trading' })
    expect(within(features).getAllByRole('heading', { level: 3 }).map((h) => h.textContent)).toEqual(['Perpetual contracts', 'Live data and charts', 'API and automated trading', 'Account security'])
    expect(screen.getByTestId('home-page').textContent).not.toMatch(/deposit|withdraw|KYC|\bearn\b|staking/i)
    await setLanguage('zh-Hant')
    await screen.findByRole('heading', { level: 1, name: '永續合約交易' })
    expect(screen.getByTestId('home-page').textContent).not.toMatch(/充值|充幣|提現|提幣|出金|入金|實名|理財|賺幣|質押/)
  })

  it('注册引导写准确：要用户名、邮箱、密码，手机号可选', async () => {
    start()
    expect(await screen.findByText('Signing up takes a username, an email address and a password; a mobile number is optional.')).toBeTruthy()
  })

  it('首页的行情订阅：8 个合约只订一次 ticker 频道（不带标记价与资金费率）、REST 只取一次，离开页面后退订', async () => {
    const base = JSON.parse(symbolsJson) as Record<string, unknown>[]
    instruments = JSON.stringify(Array.from({ length: 9 }, (_, i) => ({ ...(base[i % base.length] as object), symbol: `C${i}_USDT` })))
    tickers = () => json(200, [])
    start()
    await screen.findByRole('list', { name: 'Contracts' })
    await waitFor(() => expect(ops('subscribe').length).toBeGreaterThan(0))
    await new Promise((r) => setTimeout(r, 30))
    const want = Array.from({ length: 8 }, (_, i) => `ticker.C${i}_USDT`).sort()
    expect(ops('subscribe').filter((c) => c.startsWith('ticker.') || c.startsWith('mark.') || c.startsWith('funding.')).sort()).toEqual(want)
    expect(tickerCalls).toBe(1)
    // 离开首页（去注册页，那里不订行情）：这 8 个频道退订
    fireEvent.click(within(screen.getByRole('region', { name: 'Professional perpetual contract trading' })).getByRole('link', { name: 'Sign up' }))
    await waitFor(() => expect(ops('unsubscribe').sort()).toEqual(want))
  })

  it('opens honest footer information panels and returns focus to the selected entry', async () => {
    start()
    const platform = await screen.findByRole('group', { name: 'Platform' })
    const support = screen.getByRole('group', { name: 'Support' })
    expect(within(platform).getByRole('button', { name: 'About' })).toBeTruthy()
    expect(within(platform).getByRole('button', { name: 'Disclaimer' })).toBeTruthy()
    const contact = within(support).getByRole('button', { name: 'Contact us' })
    contact.focus()
    fireEvent.click(contact)
    const contactPanel = await screen.findByRole('dialog', { name: 'Contact us' })
    expect(contactPanel.textContent).toContain('Contact channels will be listed here when available.')
    expect(within(contactPanel).queryByRole('link')).toBeNull()
    fireEvent.click(within(contactPanel).getByRole('button', { name: 'Close' }))
    await waitFor(() => expect(document.activeElement).toBe(contact))

    fireEvent.click(within(support).getByRole('button', { name: 'Help' }))
    const help = await screen.findByRole('dialog', { name: 'Help' })
    expect(within(help).getByRole('link', { name: 'Reset password' }).getAttribute('href')).toBe('/reset-password')
  })

  it('offers downloadable API contracts and practical Academy links in the footer', async () => {
    start()
    const resources = await screen.findByRole('group', { name: 'Resources' })
    expect(within(resources).getByRole('link', { name: 'API keys' }).getAttribute('href')).toBe('/account/api-keys')
    fireEvent.click(within(resources).getByRole('button', { name: 'API documentation' }))
    const docs = await screen.findByRole('dialog', { name: 'API documentation' })
    expect(within(docs).getByRole('link', { name: 'REST OpenAPI' }).getAttribute('download')).toBe('openapi.yaml')
    expect(within(docs).getByRole('link', { name: 'WebSocket AsyncAPI' }).getAttribute('download')).toBe('asyncapi.yaml')
    fireEvent.click(within(docs).getByRole('button', { name: 'Close' }))

    fireEvent.click(within(resources).getByRole('button', { name: 'Trading Academy' }))
    const academy = await screen.findByRole('dialog', { name: 'Trading Academy' })
    expect(within(academy).getByRole('link', { name: 'Markets' }).getAttribute('href')).toBe('/markets')
    expect(within(academy).getByRole('link', { name: 'Trade' }).getAttribute('href')).toBe('/trade')
  })

  it('页脚：语言切换写进偏好，文案随之换成繁體中文', async () => {
    start()
    await screen.findByRole('heading', { level: 1, name: 'Professional perpetual contract trading' })
    const group = screen.getByRole('group', { name: 'Language' })
    expect(within(group).getByRole('button', { name: 'English' }).getAttribute('aria-pressed')).toBe('true')
    fireEvent.click(within(group).getByRole('button', { name: '繁體中文' }))
    expect(await screen.findByRole('heading', { level: 1, name: '永續合約交易' })).toBeTruthy()
    expect(getPref('language')).toBe('zh-Hant')
    const support = screen.getByRole('group', { name: '支援' })
    expect(within(support).getByRole('button', { name: '聯絡我們' })).toBeTruthy()
    const resources = screen.getByRole('group', { name: '學習與開發' })
    expect(within(resources).getByRole('button', { name: 'API 文件' })).toBeTruthy()
    expect(within(resources).getByRole('button', { name: '培訓學院' })).toBeTruthy()
  })
})
