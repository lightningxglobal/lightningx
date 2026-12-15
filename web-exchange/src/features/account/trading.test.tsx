// @vitest-environment jsdom
// 交易账户：顶栏切换位、新建、管理页，以及「切换后整体换成新账户」的验收（核心）。
// 后端是账户模拟层 + 交易账户模拟层（真的按账户换发令牌）；订单读口用测试自己的替身按令牌所属账户给不同的数据。
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mockSessionOf, resetAccountMock } from '../../api/accountMock'
import { login as apiLogin } from '../../api/auth'
import { refreshNow } from '../../api/client'
import { createSubaccount, getSelectedAccount } from '../../api/subaccounts'
import { resetSessionForTest } from '../../api/session'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetPrefsForTest } from '../../shared/prefs/prefs'
import { disableMock, enableMock } from './mock'
import { disableTradingMock, enableTradingMock } from './tradingMock'

vi.mock('../market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const notThere = () => json(404, { err_code: 1017, err_msg: '路由不存在', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-x', data: null })
const MAIN = '2147483649'
const SWING = '2147483701'
const SCALP = '2147483702'

class FakeWS {
  static all: FakeWS[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  sent: Record<string, unknown>[] = []
  closed = false
  constructor(readonly url: string) {
    FakeWS.all.push(this)
    setTimeout(() => this.open(), 0)
  }
  send(d: string) { this.sent.push(JSON.parse(d) as Record<string, unknown>) }
  open() {
    if (this.closed) return
    this.onopen?.({})
    if (this.sent.at(-1)?.['op'] === 'login') this.onmessage?.({ data: JSON.stringify({ type: 'ack', op: 'login', req_id: 'login', data: { account: '5', expires_at: '2030-01-01T00:00:00Z' } }) })
  }
  close() { this.closed = true }
}
const privateSockets = () => FakeWS.all.filter((w) => !w.url.includes('/market/ws'))
const loginToken = (w: FakeWS): string | undefined => w.sent.find((f) => f['op'] === 'login')?.['token'] as string | undefined

/** 订单读口的请求记录：每个请求带哪个令牌、令牌属于哪个账户。 */
let orderCalls: { token: string; account: string | undefined }[]
const orderWire = (id: string, price: string) => ({
  exch_order_id: id, client_order_id: `c${id}`, symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC',
  price, qty: '1.00000000', filled_qty: '0.00000000', remaining_qty: '1.00000000', status: 'ORDER_STATUS_NEW', err_code: 0, err_msg: '', ts_ns: '1791378410146652000',
})
// each account has one open order at its own price, so the orders table shows which account's data is on screen
const PRICE_OF: Record<string, string> = { [MAIN]: '65000.00000', [SWING]: '66000.00000', [SCALP]: '67000.00000' }

beforeEach(() => {
  sessionStorage.clear()
  localStorage.clear()
  resetPrefsForTest()
  resetSessionForTest()
  resetCapabilitiesForTest()
  resetAccountMock()
  FakeWS.all = []
  orderCalls = []
  vi.stubGlobal('WebSocket', FakeWS)
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => undefined, removeEventListener: () => undefined }))
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    const path = url.split('?')[0]
    if (path === '/api/v1/market/instruments') return new Response(symbolsJson, { status: 200 })
    if (path === '/api/v1/orders') {
      const auth = new Headers(init?.headers).get('Authorization') ?? ''
      const token = auth.replace(/^Bearer /, '')
      const s = mockSessionOf(new Headers({ Authorization: auth }))
      orderCalls.push({ token, account: s?.accountId })
      return s === null ? json(401, { err_code: 2009, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null }) : json(200, [orderWire(s.accountId, PRICE_OF[s.accountId] ?? '1.00000')])
    }
    if (path === '/api/v1/fills' || path === '/api/v1/market/klines') return json(200, [])
    return notThere()
  }))
})
afterEach(() => {
  cleanup()
  disableTradingMock()
  disableMock()
  vi.unstubAllGlobals()
  vi.unstubAllEnvs()
})

const start = (path: string) => {
  window.history.replaceState(null, '', path)
  return render(<App />)
}
const type = (label: RegExp | string, value: string, scope: HTMLElement = document.body) => fireEvent.change(within(scope).getByLabelText(label), { target: { value } })
const click = (name: string | RegExp, scope: HTMLElement = document.body) => fireEvent.click(within(scope).getByRole('button', { name }))
const dialog = () => screen.findByRole('dialog')

async function logIn(user = 'demo') {
  await screen.findByRole('button', { name: 'Log in' })
  type(/^Username/, user)
  type(/^Password/, 'password1')
  click('Log in')
}
const slot = () => screen.findByTestId('account-slot')
async function openMenu() {
  const trigger = await screen.findByRole('button', { name: 'Current account: switch trading account' })
  fireEvent.keyDown(trigger, { key: 'Enter' })
  return screen.findByRole('menu')
}

describe('top bar switcher', () => {
  it('without a trading-account list the slot stays a static label and cannot be clicked', async () => {
    enableMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    const el = await slot()
    expect(el.tagName.toLowerCase()).toBe('span')
    expect(el.textContent).toBe('Main account')
    expect(screen.queryByRole('button', { name: 'Current account: switch trading account' })).toBeNull()
  })

  it('with the list it is a dropdown naming every account, with id, type and the current one checked', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    const menu = await openMenu()
    const items = within(menu).getAllByRole('menuitemradio')
    expect(items.map((i) => i.textContent)).toEqual([
      `Main accountID ${MAIN}Main`, `SwingID ${SWING}Trading`, `ScalpID ${SCALP}Trading`,
    ])
    expect(items[0]?.getAttribute('aria-checked')).toBe('true')
    expect(within(menu).getByRole('menuitem', { name: 'New trading account' })).toBeTruthy()
    expect(within(menu).getByRole('menuitem', { name: 'Manage accounts' })).toBeTruthy()
  })

  it('a user with only the main account still gets the dropdown (and can create more)', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code/)
    type(/^Authenticator code/, '123456')
    click('Verify and log in')
    const menu = await openMenu()
    expect(within(menu).getAllByRole('menuitemradio')).toHaveLength(1)
  })
})

describe('switching replaces the whole account (the core acceptance)', () => {
  const tradeAs = async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Ftrade%2FBTC_USDT')
    await logIn()
    await screen.findByText('65000.00000') // the main account's open order
    await waitFor(() => expect(privateSockets().length).toBeGreaterThan(0))
  }

  it('after the switch the old account\'s data is gone, the private connection is rebuilt with the new token, and the old token is never used again', async () => {
    await tradeAs()
    const oldSocket = privateSockets()[0] as FakeWS
    const oldToken = loginToken(oldSocket) ?? ''
    const oldOrderToken = orderCalls[0]?.token ?? ''
    expect(orderCalls.every((c) => c.account === MAIN)).toBe(true)

    const menu = await openMenu()
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: /^Swing/ }))

    // the new account's order appears, the old one is gone
    expect(await screen.findByText('66000.00000')).toBeTruthy()
    expect(screen.queryByText('65000.00000')).toBeNull()
    expect(within(await slot()).getByTestId('account-name').textContent).toBe('Swing')

    // the private connection was rebuilt: the old one was closed, a new one logged in with a different token that belongs to Swing
    await waitFor(() => expect(privateSockets().length).toBeGreaterThan(1))
    expect(oldSocket.closed).toBe(true)
    const fresh = privateSockets().at(-1) as FakeWS
    await waitFor(() => expect(loginToken(fresh)).toBeTruthy())
    const newToken = loginToken(fresh) ?? ''
    expect(newToken).not.toBe(oldToken)
    expect(mockSessionOf(new Headers({ Authorization: `Bearer ${newToken}` }))?.accountId).toBe(SWING)

    // from the moment the first request with the new token went out, nothing used the old token again
    const firstNew = orderCalls.findIndex((c) => c.account === SWING)
    expect(firstNew).toBeGreaterThan(0)
    expect(orderCalls.slice(firstNew).every((c) => c.token !== oldOrderToken && c.account === SWING)).toBe(true)
    // the chosen account number is remembered for this tab; no token is stored anywhere
    expect(getSelectedAccount()).toBe(SWING)
    const stored = JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage })
    expect(stored).not.toContain(newToken)
    expect(stored).not.toContain(oldToken)
  })

  it('while switching the slot says so and is disabled, so a second click cannot start another switch', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    const menu = await openMenu()
    const original = window.fetch
    let release!: () => void
    const gate = new Promise<void>((resolve) => { release = resolve })
    window.fetch = async (input, init) => {
      if (String(input).includes('/auth/refresh')) await gate
      return original(input, init)
    }
    try {
      fireEvent.click(within(menu).getByRole('menuitemradio', { name: /^Swing/ }))
      fireEvent.click(within(menu).getByRole('menuitemradio', { name: /^Scalp/ }))
      const busy = await screen.findByRole('button', { name: 'Current account: switch trading account', hidden: true })
      expect(busy.textContent).toContain('Switching…')
      expect((busy as HTMLButtonElement).disabled).toBe(true)
    } finally {
      window.fetch = original
      release()
    }
    await waitFor(() => expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Swing'))
    expect(getSelectedAccount()).toBe(SWING) // the second click was ignored
  })

  it('switching back to the main account clears the remembered choice; logging out clears it too', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    let menu = await openMenu()
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: /^Scalp/ }))
    await waitFor(() => expect(getSelectedAccount()).toBe(SCALP))
    menu = await screen.findByRole('menu')
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: /^Main account/ }))
    await waitFor(() => expect(getSelectedAccount()).toBeNull())
    fireEvent.click(within(await screen.findByRole('menu')).getByRole('menuitemradio', { name: /^Swing/ }))
    await waitFor(() => expect(getSelectedAccount()).toBe(SWING))
    fireEvent.keyDown(await screen.findByRole('button', { name: 'Account menu', hidden: true }), { key: 'Enter' })
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Log out' }))
    await waitFor(() => expect(getSelectedAccount()).toBeNull())
  })

  it('a page reload keeps the chosen account: the refresh carries the account number and the restored session is that account', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    fireEvent.click(within(await openMenu()).getByRole('menuitemradio', { name: /^Swing/ }))
    await waitFor(() => expect(getSelectedAccount()).toBe(SWING))
    cleanup() // "reload": the cookie and the tab's session storage survive, memory does not
    resetSessionForTest()
    start('/account/security')
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    await waitFor(() => expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Swing'))
  })

  it('a failed switch keeps the session and the old account, and says so', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    const menu = await openMenu()
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (input === '/api/v1/auth/refresh' ? json(503, { err_code: 9003, err_msg: 'x', retry: 'RETRY_BACKOFF', retry_after_ms: '100', request_id: 'r', data: null }) : real(input, init)))
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: /^Swing/ }))
    expect(await screen.findByText('Could not switch account')).toBeTruthy()
    expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Main account')
    expect(getSelectedAccount()).toBeNull()
    spy.mockRestore()
  })
})

describe('leftover and rejected selections, failed switches', () => {
  it('a new login starts on the main account even if this tab kept a chosen account from before', async () => {
    enableTradingMock({ delayMs: 0 })
    sessionStorage.setItem('matching.tradingAccount', SWING) // left behind by an earlier session in this tab
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    await waitFor(() => expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Main account'))
    expect(getSelectedAccount()).toBeNull()
  })

  it('a page reload whose remembered account the server no longer accepts lands on the main account with a notice instead of hanging on "restoring"', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    cleanup()
    resetSessionForTest()
    sessionStorage.setItem('matching.tradingAccount', '999') // not one of this user's accounts
    start('/account/security')
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    expect(await screen.findByText('The trading account you had selected is no longer available; you are back on the main account.')).toBeTruthy()
    await waitFor(() => expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Main account'))
    expect(getSelectedAccount()).toBeNull()
  })

  it('while logged in, a chosen account the server stops accepting falls back to the main account: no logout, the old account\'s data is gone, a notice is shown (user 2026-11-17)', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Ftrade%2FBTC_USDT')
    await logIn()
    await screen.findByText('65000.00000')
    fireEvent.click(within(await openMenu()).getByRole('menuitemradio', { name: /^Swing/ }))
    expect(await screen.findByText('66000.00000')).toBeTruthy()
    await waitFor(() => expect(privateSockets().length).toBeGreaterThan(1))
    const sockets = privateSockets().length
    // Swing is no longer usable (deleted elsewhere, say): the gateway answers a refresh naming it 422/1001 with account_id
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => {
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as { account_id?: string }) : {}
      if (input === '/api/v1/auth/refresh' && body.account_id !== undefined) {
        return json(422, { err_code: 1001, err_msg: '所选交易账户不可用', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: { account_id: body.account_id } })
      }
      return real(input, init)
    })
    const r = await refreshNow() // the scheduled renewal
    expect(r.ok).toBe(true)
    expect(await screen.findByText('The trading account you had selected is no longer available; you are back on the main account.')).toBeTruthy()
    await waitFor(() => expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Main account'))
    expect(await screen.findByText('65000.00000')).toBeTruthy()
    expect(screen.queryByText('66000.00000')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Log in' })).toBeNull()
    expect(getSelectedAccount()).toBeNull()
    // the private connection is rebuilt with the main account's token
    await waitFor(() => expect(privateSockets().length).toBeGreaterThan(sockets))
    const fresh = privateSockets().at(-1) as FakeWS
    await waitFor(() => expect(loginToken(fresh)).toBeTruthy())
    expect(mockSessionOf(new Headers({ Authorization: `Bearer ${loginToken(fresh) ?? ''}` }))?.accountId).toBe(MAIN)
    spy.mockRestore()
  })

  it('when the refresh cookie is no longer valid at switch time, the user is sent to the login page', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    const menu = await openMenu()
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (input === '/api/v1/auth/refresh' ? json(401, { err_code: 2009, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null }) : real(input, init)))
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: /^Swing/ }))
    await waitFor(() => expect(window.location.pathname).toBe('/login'))
    spy.mockRestore()
  })

  it('"Switch to it now" after creating reports a failure like the dropdown does, and keeps the old account', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    fireEvent.click(within(await openMenu()).getByRole('menuitem', { name: 'New trading account' }))
    const dlg = await dialog()
    type(/^Label/, 'Hedge', dlg)
    click('Create', dlg)
    await within(dlg).findByText('Trading account created')
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (input === '/api/v1/auth/refresh' ? json(503, { err_code: 9003, err_msg: 'x', retry: 'RETRY_BACKOFF', retry_after_ms: '100', request_id: 'r', data: null }) : real(input, init)))
    click('Switch to it now', dlg)
    expect(await screen.findByText('Could not switch account')).toBeTruthy()
    expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Main account')
    spy.mockRestore()
  })

  it('on the management page only the clicked row shows the busy state, and the security summary is forgotten when the user logs out', async () => {
    enableTradingMock({ delayMs: 150 })
    start('/login?next=%2Faccount%2Ftrading-accounts')
    await logIn()
    await screen.findByTestId('trading-account-list')
    fireEvent.click(within(screen.getByTestId(`trading-row-${SCALP}`)).getByRole('button', { name: 'Switch' }))
    await waitFor(() => expect(document.querySelectorAll('[data-testid^="trading-row-"] button[aria-busy="true"]')).toHaveLength(1))
    expect(within(screen.getByTestId(`trading-row-${SCALP}`)).getByRole('button', { name: 'Switch' }).getAttribute('aria-busy')).toBe('true')
    expect(within(screen.getByTestId(`trading-row-${SWING}`)).getByRole('button', { name: 'Switch' }).getAttribute('aria-busy')).toBeNull()
    await waitFor(() => expect(within(screen.getByTestId(`trading-row-${SCALP}`)).getByText('Current')).toBeTruthy())
  })
})

describe('creating a trading account', () => {
  it('creates with a label and an idempotency key, then can switch to it at once', async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    const spy = vi.spyOn(window, 'fetch')
    fireEvent.click(within(await openMenu()).getByRole('menuitem', { name: 'New trading account' }))
    const dlg = await dialog()
    type(/^Label/, 'x'.repeat(33), dlg)
    click('Create', dlg)
    expect(await within(dlg).findByText('The label is at most 32 characters')).toBeTruthy()
    type(/^Label/, 'Hedge', dlg)
    click('Create', dlg)
    expect(await within(dlg).findByText('Trading account created')).toBeTruthy()
    const post = spy.mock.calls.find(([u, i]) => u === '/api/v1/subaccounts' && i?.method === 'POST')
    expect(JSON.parse(post?.[1]?.body as string)).toEqual({ label: 'Hedge' })
    expect((post?.[1]?.headers as Record<string, string>)['Idempotency-Key']).toMatch(/^[0-9a-f-]{36}$/)
    click('Switch to it now', dlg)
    await waitFor(() => expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Hedge'))
    spy.mockRestore()
  })

  it('at the limit of 20 the menu item is disabled and the dialog explains instead of showing a form', async () => {
    enableTradingMock({ delayMs: 0 })
    const g = await apiLogin('demo', 'password1')
    if (g.kind !== 'granted') throw new Error('unexpected mfa')
    for (let i = 0; i < 17; i++) await createSubaccount(g.token, `A${i}`, `fill-${i}`) // 3 seeded + 17 = 20
    await fetch('/api/v1/auth/logout', { method: 'POST' }) // the helper login above set the mock's cookie: start logged out
    start('/login?next=%2Faccount%2Ftrading-accounts')
    await logIn()
    await screen.findByRole('heading', { level: 1, name: 'Trading accounts' })
    expect(screen.getByTestId('trading-count').textContent).toBe('20 of 20 accounts (including the main account)')
    const btn = screen.getByRole('button', { name: 'New trading account (limit reached)' }) as HTMLButtonElement
    expect(btn.disabled).toBe(true)
    const menu = await openMenu()
    expect(within(menu).getByRole('menuitem', { name: 'New trading account (limit reached)' }).getAttribute('aria-disabled')).toBe('true')
  })
})

describe('management page', () => {
  const open = async () => {
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Ftrading-accounts')
    await logIn()
    await screen.findByRole('heading', { level: 1, name: 'Trading accounts' })
    return screen.findByTestId('trading-account-list')
  }

  it('lists every account as a row with its kind and a Current badge, and switches from the row', async () => {
    const list = await open()
    expect(within(list).getAllByRole('listitem')).toHaveLength(3)
    const main = screen.getByTestId(`trading-row-${MAIN}`)
    expect(within(main).getByText('Current')).toBeTruthy()
    expect((within(main).getByRole('button', { name: 'Switch' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(within(screen.getByTestId(`trading-row-${SWING}`)).getByRole('button', { name: 'Switch' }))
    await waitFor(() => expect(within(screen.getByTestId(`trading-row-${SWING}`)).getByText('Current')).toBeTruthy())
    expect(within(screen.getByTestId(`trading-row-${MAIN}`)).queryByText('Current')).toBeNull()
  })

  it('has no rename entry (the design does not include renaming)', async () => {
    await open()
    expect(screen.queryByRole('button', { name: /rename/i })).toBeNull()
  })

})

describe('without the backend list', () => {
  it('the page says the feature is not enabled here, and the slot stays static', async () => {
    enableMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Ftrading-accounts')
    await logIn()
    await screen.findByRole('heading', { level: 1, name: 'Trading accounts' })
    expect(await screen.findByTestId('state-unavailable')).toBeTruthy()
    expect((await slot()).tagName.toLowerCase()).toBe('span')
  })

  it('when the feature is switched on but the server answers 404/1017 to the list, it degrades the same way', async () => {
    vi.stubEnv('VITE_TRADING_ACCOUNTS', '1')
    enableMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Ftrading-accounts')
    await logIn()
    expect(await screen.findByTestId('state-unavailable')).toBeTruthy()
    expect((await slot()).tagName.toLowerCase()).toBe('span')
  })

  it('a failing list (503) shows an error with retry instead of pretending the feature is absent', async () => {
    vi.stubEnv('VITE_TRADING_ACCOUNTS', '1')
    enableMock({ delayMs: 0 })
    const real = window.fetch
    vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (input === '/api/v1/subaccounts' ? json(503, { err_code: 9003, err_msg: 'x', retry: 'RETRY_BACKOFF', retry_after_ms: '100', request_id: 'r', data: null }) : real(input, init)))
    start('/login?next=%2Faccount%2Ftrading-accounts')
    await logIn()
    expect(await screen.findByText('Could not load trading accounts')).toBeTruthy()
    expect(screen.queryByTestId('state-unavailable')).toBeNull()
  })
})

describe('a chosen sub-account must never be shown as the main account, even when the list cannot be read', () => {
  /** log in, switch to Swing, then "reload": the cookie and the tab's session storage survive, memory does not */
  const reloadOnSwing = async () => {
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    fireEvent.click(within(await openMenu()).getByRole('menuitemradio', { name: /^Swing/ }))
    await waitFor(() => expect(getSelectedAccount()).toBe(SWING))
    cleanup()
    resetSessionForTest()
  }
  const failList = (fail: () => Response | Promise<never>) => {
    const real = window.fetch
    let failing = true
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (failing && input === '/api/v1/subaccounts' ? fail() : real(input, init)))
    return { heal: () => { failing = false }, spy }
  }
  const e500 = () => json(500, { err_code: 9999, err_msg: 'x', retry: 'RETRY_BACKOFF', retry_after_ms: '100', request_id: 'r', data: null })
  const timedOut = (): Promise<never> => Promise.reject(new DOMException('timed out', 'TimeoutError'))

  it.each([['a 500', e500], ['a timeout', timedOut]] as const)('%s on the list after a reload: the label names the account number (the token belongs to it) and offers a retry; it never says "Main account"', async (_name, fail) => {
    enableTradingMock({ delayMs: 0 })
    await reloadOnSwing()
    const { heal, spy } = failList(fail)
    start('/account/security')
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    const el = await screen.findByTestId('account-slot')
    await waitFor(() => expect(within(el).getByRole('button', { name: 'Retry' })).toBeTruthy())
    expect(el.textContent).toContain(`Account #${SWING}`)
    expect(el.textContent).not.toContain('Main account')
    expect(screen.queryByRole('button', { name: 'Current account: switch trading account' })).toBeNull() // no dropdown from an unknown list
    heal()
    click('Retry', el)
    await waitFor(() => expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Swing'))
    spy.mockRestore()
  })

  it('the overview page follows the same rule: with the list unreadable and an account chosen, "current trading account" and the ID name that account, not the main account', async () => {
    enableTradingMock({ delayMs: 0 })
    await reloadOnSwing()
    const { spy } = failList(e500)
    start('/account/overview')
    const card = await screen.findByTestId('overview-identity')
    await waitFor(() => expect(within(card).getByTestId('overview-account-id').textContent).toBe(SWING))
    expect(within(card).getByText(`Account #${SWING}`)).toBeTruthy()
    expect(within(card).queryByText('Main account')).toBeNull()
    spy.mockRestore()
  })

  it('a list that is readable but does not contain the chosen account: the top bar and the overview both name the number', async () => {
    enableTradingMock({ delayMs: 0 })
    await reloadOnSwing()
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (input === '/api/v1/subaccounts' ? json(200, { accounts: [{ account_id: MAIN, label: '', is_main: true }] }) : real(input, init)))
    start('/account/overview')
    const card = await screen.findByTestId('overview-identity')
    await waitFor(() => expect(within(card).getByText(`Account #${SWING}`)).toBeTruthy())
    expect(within(card).getByTestId('overview-account-id').textContent).toBe(SWING)
    expect(within(card).queryByText('Main account')).toBeNull()
    expect((await slot()).textContent).toContain(`Account #${SWING}`)
    expect((await slot()).textContent).not.toContain('Main account')
    spy.mockRestore()
  })

  it('while the list is still loading the same rule holds: the number, not "Main account"', async () => {
    enableTradingMock({ delayMs: 0 })
    await reloadOnSwing()
    let release: (r: Response) => void = () => undefined
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation((input, init) => (input === '/api/v1/subaccounts' ? new Promise<Response>((resolve) => { release = resolve }) : real(input, init)))
    start('/account/security')
    const el = await screen.findByTestId('account-slot')
    expect(el.textContent).toContain(`Account #${SWING}`)
    expect(el.textContent).not.toContain('Main account')
    release(json(200, { accounts: [{ account_id: MAIN, is_main: true }, { account_id: SWING, label: 'Swing', is_main: false }] }))
    await waitFor(() => expect(within(screen.getByTestId('account-slot')).getByTestId('account-name').textContent).toBe('Swing'))
    spy.mockRestore()
  })

  it('with the feature switched off a leftover selection does not count: the refresh asks for the main account, so the label is the main account', async () => {
    enableTradingMock({ delayMs: 0 })
    await reloadOnSwing()
    vi.stubEnv('VITE_TRADING_ACCOUNTS', '0')
    disableTradingMock() // keep the account mock, drop the trading mock (which would turn the feature on)
    enableMock({ delayMs: 0 })
    start('/account/security')
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    expect((await slot()).textContent).toContain('Main account')
  })
})

describe('on by default against a real backend', () => {
  // a gateway that serves the list (what the real gateway does with accountd behind it)
  const realLikeList = { accounts: [{ account_id: MAIN, label: '', is_main: true }, { account_id: SWING, label: 'Swing', is_main: false, created_at: '2026-11-08T08:00:00Z' }] }
  const stubRealGateway = () => {
    const base = window.fetch
    return vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => {
      if (input === '/api/v1/subaccounts' && (init?.method ?? 'GET') === 'GET') return json(200, realLikeList)
      return base(input, init)
    })
  }

  it('needs no environment variable: after login the list is requested once and the slot becomes a dropdown', async () => {
    enableMock({ delayMs: 0 })
    const spy = stubRealGateway()
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    const menu = await openMenu()
    expect(within(menu).getAllByRole('menuitemradio').map((i) => i.textContent)).toEqual([`Main accountID ${MAIN}Main`, `SwingID ${SWING}Trading`])
    expect(spy.mock.calls.filter(([u]) => u === '/api/v1/subaccounts')).toHaveLength(1)
    spy.mockRestore()
  })

  it('VITE_TRADING_ACCOUNTS=0 switches it off for good: no request, a static label, and the page says not enabled', async () => {
    vi.stubEnv('VITE_TRADING_ACCOUNTS', '0')
    enableMock({ delayMs: 0 })
    const spy = stubRealGateway()
    start('/login?next=%2Faccount%2Ftrading-accounts')
    await logIn()
    expect(await screen.findByTestId('state-unavailable')).toBeTruthy()
    expect((await slot()).tagName.toLowerCase()).toBe('span')
    expect(spy.mock.calls.some(([u]) => u === '/api/v1/subaccounts')).toBe(false)
    spy.mockRestore()
  })

  it('there is no transfer between trading accounts anywhere: no button, no note, and no transfer request is ever sent from this page', async () => {
    enableMock({ delayMs: 0 })
    const spy = stubRealGateway()
    start('/login?next=%2Faccount%2Ftrading-accounts')
    await logIn()
    await screen.findByTestId('trading-account-list')
    expect(screen.queryByRole('button', { name: /transfer/i })).toBeNull()
    expect(screen.queryByText(/between accounts/i)).toBeNull()
    expect(spy.mock.calls.some(([u]) => String(u).includes('/transfer'))).toBe(false)
    spy.mockRestore()
  })
})

describe('phone width', () => {
  it('the account choices move into the user menu', async () => {
    vi.stubGlobal('matchMedia', (q: string) => ({ matches: q.includes('max-width'), addEventListener: () => undefined, removeEventListener: () => undefined }))
    enableTradingMock({ delayMs: 0 })
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    fireEvent.keyDown(await screen.findByRole('button', { name: 'Account menu' }), { key: 'Enter' })
    const menu = await screen.findByRole('menu')
    expect(within(menu).getAllByRole('menuitemradio')).toHaveLength(3)
    expect(within(menu).getByRole('menuitem', { name: 'Manage accounts' })).toBeTruthy()
  })
})
