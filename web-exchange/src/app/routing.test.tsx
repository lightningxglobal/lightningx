// @vitest-environment jsdom
// 路由、登录守卫、外壳（顶栏、偏好、手机导航）与交易页的格子。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetSessionForTest } from '../api/session'
import { i18n } from '../shared/i18n'
import { getPref, resetPrefsForTest, setPref } from '../shared/prefs/prefs'
import { App } from './App'

vi.mock('../features/market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')

class FakeWS {
  static all: FakeWS[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  sent: Record<string, unknown>[] = []
  constructor(readonly url: string) { FakeWS.all.push(this) }
  send(d: string) { this.sent.push(JSON.parse(d) as Record<string, unknown>) }
  close() { /* 不需要 */ }
  open() {
    this.onopen?.({})
    if (this.sent.at(-1)?.['op'] === 'login') this.onmessage?.({ data: JSON.stringify({ type: 'ack', op: 'login', req_id: 'login', data: { account: '5', expires_at: '2030-01-01T00:00:00Z' } }) })
  }
  push(f: unknown) { this.onmessage?.({ data: JSON.stringify(f) }) }
}

const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const env = (code: number, msg: string) => ({ err_code: code, err_msg: msg, retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-t', data: null })
const grant = { token: 'tok-1', expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 }
let hasCookie: boolean
let narrow: boolean

function start(path: string, opts: { loggedIn?: boolean } = {}) {
  hasCookie = opts.loggedIn === true
  // 上一次页面留下的用户名：界面等会话恢复，不先闪登录页
  if (hasCookie) sessionStorage.setItem('matching.user', JSON.stringify({ username: 'alpha' }))
  window.history.replaceState(null, '', path)
  return render(<App />)
}
const here = () => `${window.location.pathname}${window.location.search}`
const openMenu = async (name: string) => {
  fireEvent.keyDown(screen.getByRole('button', { name }), { key: 'Enter' })
  return screen.findByRole('menu')
}
const loginThroughForm = async () => {
  fireEvent.change(screen.getByLabelText(/^Username/), { target: { value: 'alpha' } })
  fireEvent.change(screen.getByLabelText(/^Password/), { target: { value: 'password1' } })
  fireEvent.click(screen.getByRole('button', { name: 'Log in' }))
}

beforeEach(() => {
  FakeWS.all = []
  hasCookie = false
  narrow = false
  sessionStorage.clear()
  localStorage.clear()
  resetPrefsForTest()
  resetSessionForTest()
  delete document.documentElement.dataset['theme']
  vi.stubGlobal('WebSocket', FakeWS)
  vi.stubGlobal('matchMedia', (q: string) => ({ matches: narrow && q.includes('max-width'), addEventListener: () => undefined, removeEventListener: () => undefined }))
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    const key = `${init?.method ?? 'GET'} ${url.split('?')[0]}`
    switch (key) {
      case 'POST /api/v1/auth/refresh': return hasCookie ? json(200, grant) : json(401, env(2009, 'no session'))
      case 'POST /api/v1/auth/login': hasCookie = true; return json(200, grant)
      case 'POST /api/v1/auth/logout': hasCookie = false; return json(200, {})
      case 'GET /api/v1/market/instruments': return new Response(symbolsJson, { status: 200 })
      case 'GET /api/v1/market/klines': return json(200, [])
      case 'GET /api/v1/orders': return json(200, [])
      case 'GET /api/v1/fills': return json(200, [])
      default: return json(404, env(1017, `no handler for ${key}`))
    }
  }))
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

describe('every address opens (plan 6.1)', () => {
  it('/ is the landing page (no redirect), and the brand link in the top bar leads back to it', async () => {
    start('/')
    expect(await screen.findByTestId('home-page')).toBeTruthy()
    expect(screen.getByRole('heading', { level: 1, name: 'Professional perpetual contract trading' })).toBeTruthy()
    expect(here()).toBe('/')
    expect(document.title).toBe('Home · LightningX')
    expect(screen.getByRole('link', { name: /LightningX · / }).getAttribute('href')).toBe('/')
  })

  it.each([
    ['/assets', 'Assets'],
    ['/history/orders', 'Order history'],
    ['/history/fills', 'Trade history'],
    ['/history/ledger', 'Ledger'],
    ['/account/security', 'Security'],
    ['/account/api-keys', 'API keys'],
  ])('%s needs a login: an anonymous visitor is sent to the login page and comes back to it after logging in', async (path, title) => {
    start(path)
    await screen.findByRole('button', { name: 'Log in' })
    expect(here()).toBe(`/login?next=${encodeURIComponent(path)}`)
    await loginThroughForm()
    expect(await screen.findByRole('heading', { level: 1, name: title })).toBeTruthy()
    expect(here()).toBe(path)
    // 账户包已交付 /account/*：不再是占位页
    expect(screen.getByTestId(path === '/account/security' ? 'security-page' : path === '/account/api-keys' ? 'apikeys-page' : path === '/assets' ? 'assets-page' : 'history-page')).toBeTruthy()
  })

  it.each([['/history', '/history/orders'], ['/account', '/account/overview']])('%s opens its first section %s, with the section navigation', async (from, to) => {
    start(from, { loggedIn: true })
    await screen.findByTestId(from === '/account' ? 'overview-page' : 'history-page')
    expect(here()).toBe(to)
    const sub = screen.getByRole('navigation', { name: 'Section navigation' })
    expect(within(sub).getAllByRole('link').some((a) => a.className.includes('on') && a.getAttribute('href') === to)).toBe(true)
  })

  it('the account workspace keeps the same section navigation from assets through history and account settings', async () => {
    start('/assets', { loggedIn: true })
    await screen.findByTestId('assets-page')
    const nav = () => screen.getByRole('navigation', { name: 'Section navigation' })
    expect(within(nav()).getByRole('link', { name: 'Assets' }).getAttribute('aria-current')).toBe('page')
    for (const [label, page, path] of [
      ['Ledger', 'history-page', '/history/ledger'],
      ['Trading accounts', 'trading-accounts-page', '/account/trading-accounts'],
      ['Security', 'security-page', '/account/security'],
      ['API keys', 'apikeys-page', '/account/api-keys'],
    ] as const) {
      fireEvent.click(within(nav()).getByRole('link', { name: label }))
      await screen.findByTestId(page)
      expect(here()).toBe(path)
      expect(within(nav()).getByRole('link', { name: label }).getAttribute('aria-current')).toBe('page')
      expect(within(nav()).getAllByRole('link').filter((link) => link.hasAttribute('aria-current'))).toHaveLength(1)
    }
  })

  it('a returning user waits for the session instead of being bounced to login, and the address is kept', async () => {
    start('/history/ledger', { loggedIn: true })
    expect(screen.getByTestId('restoring')).toBeTruthy()
    expect(await screen.findByRole('heading', { level: 1, name: 'Ledger' })).toBeTruthy()
    expect(here()).toBe('/history/ledger')
  })

  it('/login and /register show the form; /register starts in sign-up mode; an authenticated visitor is sent home', async () => {
    start('/register')
    expect(await screen.findByLabelText(/^Email/)).toBeTruthy()
    cleanup()
    start('/login', { loggedIn: true })
    expect(await screen.findByTestId('home-page')).toBeTruthy()
    expect(here()).toBe('/')
  })

  it('a next= that points outside the site is ignored', async () => {
    start('/login?next=https%3A%2F%2Fevil.example%2F')
    await screen.findByRole('button', { name: 'Log in' })
    await loginThroughForm()
    await screen.findByTestId('home-page')
    expect(here()).toBe('/')
  })

  it.each([['/verify-email', 'Verify email'], ['/reset-password', 'Reset password']])('%s opens without a login', async (path, title) => {
    start(path)
    expect(await screen.findByRole('heading', { level: 1, name: title })).toBeTruthy()
  })

  it('the component sample page exists in development builds', async () => {
    start('/dev/components')
    expect(await screen.findByTestId('component-samples')).toBeTruthy()
    for (const id of ['tokens', 'buttons', 'inputs', 'tabs', 'numbers', 'notices', 'states', 'overlays', 'templates']) expect(screen.getByTestId(`sample-${id}`)).toBeTruthy()
  })

  it('an unknown address says so and offers the way home', async () => {
    start('/nope')
    expect(await screen.findByRole('heading', { level: 1, name: 'Page not found' })).toBeTruthy()
    expect(within(screen.getByTestId('not-found')).getByRole('link').getAttribute('href')).toBe('/')
  })
})

describe('trade page (plan 6.1, 6.3)', () => {
  it('/trade goes to the first contract, or to the one viewed last', async () => {
    start('/trade')
    await screen.findByTestId('trade-layout')
    expect(here()).toBe('/trade/BTC_USDT')
    await waitFor(() => expect(getPref('lastSymbol')).toBe('BTC_USDT'))
    cleanup()
    setPref('lastSymbol', 'ETH_USDT')
    start('/trade')
    await screen.findByTestId('trade-layout')
    expect(here()).toBe('/trade/ETH_USDT')
    cleanup()
    setPref('lastSymbol', 'GONE_USDT') // 已经下架的合约：回到第一个
    start('/trade')
    await screen.findByTestId('trade-layout')
    expect(here()).toBe('/trade/BTC_USDT')
  })

  it('an anonymous visitor sees market data; the order form and bottom tabs say "log in", and only the market connection is opened', async () => {
    start('/trade/BTC_USDT')
    await screen.findByTestId('trade-layout')
    expect(screen.getByRole('tab', { name: 'Order book' })).toBeTruthy()
    expect(screen.getByTestId('chart')).toBeTruthy()
    const gates = screen.getAllByTestId('login-required')
    expect(gates).toHaveLength(2)
    expect(within(gates[0] as HTMLElement).getByRole('link').getAttribute('href')).toBe('/login?next=%2Ftrade%2FBTC_USDT')
    await waitFor(() => expect(FakeWS.all).toHaveLength(1))
    expect(FakeWS.all[0]?.url).toContain('/api/v1/market/ws')
    await act(async () => FakeWS.all[0]?.open())
    expect(screen.getByTestId('conn-status').textContent).toBe('Connected')
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('the six slots are all there, and the tab title carries the contract', async () => {
    start('/trade/ETH_USDT', { loggedIn: true })
    const layout = await screen.findByTestId('trade-layout')
    expect([...layout.children].map((c) => c.className)).toEqual(['trade-slot trade-ticker', 'trade-slot trade-chart', 'trade-slot trade-book', 'trade-slot trade-form', 'trade-slot trade-bottom', 'trade-slot trade-risk'])
    expect(screen.getByTestId('risk-slot')).toBeTruthy()
    expect(document.title).toBe('ETH/USDT · LightningX')
    expect(screen.queryByTestId('login-required')).toBeNull()
  })

  it('an unknown contract in the address is reported, with a way back', async () => {
    start('/trade/NOPE_USDT')
    expect((await screen.findByTestId('unknown-symbol')).textContent).toContain('NOPE_USDT')
    expect(FakeWS.all).toEqual([])
  })

  it('the book tab switches between the order book and recent trades', async () => {
    start('/trade/BTC_USDT')
    await screen.findByTestId('trade-layout')
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'Recent trades' }), { button: 0 })
    expect(screen.queryByText('The order book is empty')).toBeNull()
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'Order book' }), { button: 0 })
    expect(screen.getByText('The order book is empty')).toBeTruthy()
  })
})

describe('top bar (plan 6.2)', () => {
  it('navigation comes from the nav table and marks the current section', async () => {
    start('/history/fills', { loggedIn: true })
    await screen.findByTestId('history-page')
    const nav = screen.getByRole('navigation', { name: 'Main navigation' })
    expect(within(nav).getAllByRole('link').map((a) => [a.textContent, a.getAttribute('href'), a.getAttribute('aria-current')])).toEqual([
      ['Markets', '/markets', null], ['Trade', '/trade', null], ['Assets', '/assets', null], ['History', '/history/orders', 'page'],
    ])
    expect(screen.queryByTestId('conn-status')).toBeNull() // 这一页没用实时连接
  })

  it('anonymous: log in and sign up; the log-in link remembers where you were', async () => {
    start('/trade/BTC_USDT')
    await screen.findByTestId('trade-layout')
    const bar = document.querySelector('.app-topbar') as HTMLElement
    expect(within(bar).getByRole('link', { name: 'Log in' }).getAttribute('href')).toBe('/login?next=%2Ftrade%2FBTC_USDT')
    expect(within(bar).getByRole('link', { name: 'Sign up' }).getAttribute('href')).toBe('/register')
    expect(screen.queryByTestId('account-slot')).toBeNull()
  })

  it('signed in: the account slot shows the one account, and the user menu leads to PnL, security, API keys and log out', async () => {
    start('/markets', { loggedIn: true })
    await screen.findByTestId('account-slot')
    expect(screen.getByTestId('account-slot').textContent).toBe('Main account')
    expect(screen.getByTestId('user-name').textContent).toBe('alpha')
    let menu = await openMenu('Account menu')
    expect(within(menu).getAllByRole('menuitem').map((i) => i.textContent)).toEqual(['Futures PnL analysis', 'Security', 'API keys', 'Log out'])
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Futures PnL analysis' }))
    expect(await screen.findByRole('heading', { level: 1, name: 'Futures PnL analysis' })).toBeTruthy()
    expect(await screen.findByTestId('state-unavailable')).toBeTruthy()
    menu = await openMenu('Account menu')
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'API keys' }))
    expect(await screen.findByRole('heading', { level: 1, name: 'API keys' })).toBeTruthy()
    menu = await openMenu('Account menu')
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Log out' }))
    await screen.findByRole('button', { name: 'Log in' })
    expect(here()).toBe('/login')
    expect(sessionStorage.getItem('matching.user')).toBeNull()
  })

  it('preferences: language, theme, up/down colours and order confirmation are set in one place and remembered', async () => {
    start('/markets')
    await screen.findByRole('heading', { level: 1, name: 'Markets' })
    const menu = await openMenu('Preferences')
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: 'Light' }))
    expect(document.documentElement.dataset['theme']).toBe('light')
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: 'Red up, green down' }))
    expect(document.documentElement.dataset['updown']).toBe('red-up')
    const confirm = within(menu).getByRole('menuitemcheckbox', { name: 'Confirm before placing orders' })
    expect(confirm.getAttribute('aria-checked')).toBe('true') // 默认开
    fireEvent.click(confirm)
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: '繁體中文' }))
    // 菜单开着的时候页面其余部分对读屏隐藏：按 hidden 查
    expect(await screen.findByRole('heading', { level: 1, name: '行情', hidden: true })).toBeTruthy()
    expect(document.documentElement.lang).toBe('zh-Hant')
    expect([getPref('theme'), getPref('upDown'), getPref('confirmOrder'), getPref('language')]).toEqual(['light', 'red-up', false, 'zh-Hant'])
    expect(i18n.language).toBe('zh-Hant')
  })
})

describe('phone layout (plan 6.6)', () => {
  beforeEach(() => { narrow = true })

  it('the main navigation collapses into a menu', async () => {
    start('/markets')
    await screen.findByRole('heading', { level: 1, name: 'Markets' })
    expect(screen.queryByRole('navigation', { name: 'Main navigation' })).toBeNull()
    const menu = await openMenu('Menu')
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Trade' }))
    await screen.findByTestId('trade-layout')
  })

  it('the trade page switches sections with a bottom bar; buy and sell stay fixed at the bottom and open the order form on that side', async () => {
    start('/trade/BTC_USDT', { loggedIn: true })
    const layout = await screen.findByTestId('trade-layout')
    expect(layout.dataset['mobileTab']).toBe('chart')
    const bar = layout.querySelector('.trade-mobile-bar') as HTMLElement
    expect(within(bar).getAllByRole('tab').map((t) => t.textContent)).toEqual(['Chart', 'Order book', 'Order', 'Positions'])
    fireEvent.mouseDown(within(bar).getByRole('tab', { name: 'Positions' }), { button: 0 })
    expect(layout.dataset['mobileTab']).toBe('positions')
    expect(layout.querySelectorAll('.trade-slot')).toHaveLength(6) // 只隐藏，不卸载
    fireEvent.click(within(bar).getByRole('button', { name: 'Sell' }))
    expect(layout.dataset['mobileTab']).toBe('order')
    const form = layout.querySelector('.trade-form') as HTMLElement
    expect(within(form).getByRole('button', { name: 'Sell BTC' })).toBeTruthy()
    fireEvent.click(within(bar).getByRole('button', { name: 'Buy' }))
    expect(within(form).getByRole('button', { name: 'Buy BTC' })).toBeTruthy()
  })

  it('tapping a price in the book carries it into the order form and switches to the order section', async () => {
    start('/trade/BTC_USDT', { loggedIn: true })
    const layout = await screen.findByTestId('trade-layout')
    await waitFor(() => expect(FakeWS.all).toHaveLength(2))
    const market = FakeWS.all.find((w) => w.url.includes('/market/ws')) as FakeWS
    await act(async () => {
      market.open()
      market.push({ channel: 'depth.BTC_USDT', type: 'snapshot', depth_seq: '3', data: { seq_no: '8', ts_ns: '1', symbol: 'BTC_USDT', book_delta: { bids: [{ price: '65125.50000', qty: '1.00000000' }], asks: [] } } })
    })
    fireEvent.mouseDown(within(layout.querySelector('.trade-mobile-bar') as HTMLElement).getByRole('tab', { name: 'Order book' }), { button: 0 })
    fireEvent.click((await screen.findByText('65125.50000')).closest('button') as HTMLElement)
    expect(layout.dataset['mobileTab']).toBe('order')
    expect((within(layout.querySelector('.trade-form') as HTMLElement).getAllByRole('textbox')[0] as HTMLInputElement).value).toBe('65125.50000')
  })
})
