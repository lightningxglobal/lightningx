// @vitest-environment jsdom
// 账户总览页：身份卡、资产卡（含降级）、安全概况（只显示已知项）、快捷入口。
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetAccountMock } from '../../api/accountMock'
import { installAssetsMock } from '../../api/assetsMock'
import { resetSessionForTest } from '../../api/session'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetPrefsForTest } from '../../shared/prefs/prefs'
import { disableMock, enableMock } from './mock'
import { recordSecurityKnown, resetSecurityKnownForTest } from './securityKnown'
import { disableTradingMock, enableTradingMock } from './tradingMock'

vi.mock('../market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')
const notThere = () => new Response(JSON.stringify({ err_code: 1017, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null }), { status: 404 })

class FakeWS {
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  constructor(readonly url: string) {}
  send() {}
  close() {}
}

let removeAssets: (() => void) | null = null

beforeEach(() => {
  sessionStorage.clear()
  localStorage.clear()
  resetPrefsForTest()
  resetSessionForTest()
  resetCapabilitiesForTest()
  resetAccountMock()
  resetSecurityKnownForTest()
  vi.stubGlobal('WebSocket', FakeWS)
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => undefined, removeEventListener: () => undefined }))
  vi.stubGlobal('fetch', vi.fn(async (url: string) => (url.startsWith('/api/v1/market/instruments') ? new Response(symbolsJson, { status: 200 }) : notThere())))
})
afterEach(() => {
  cleanup()
  removeAssets?.()
  removeAssets = null
  disableTradingMock()
  disableMock()
  vi.unstubAllGlobals()
})

const start = (path: string) => {
  window.history.replaceState(null, '', path)
  return render(<App />)
}
const type = (label: RegExp | string, value: string, scope: HTMLElement = document.body) => fireEvent.change(within(scope).getByLabelText(label), { target: { value } })
const click = (name: string | RegExp, scope: HTMLElement = document.body) => fireEvent.click(within(scope).getByRole('button', { name }))
async function openOverview() {
  start('/login?next=%2Faccount')
  await screen.findByRole('button', { name: 'Log in' })
  type(/^Username/, 'demo')
  type(/^Password/, 'password1')
  click('Log in')
  await screen.findByTestId('overview-page')
}

describe('overview page', () => {
  it('/account opens the overview as the first section of the account navigation', async () => {
    enableMock({ delayMs: 0 })
    await openOverview()
    expect(window.location.pathname).toBe('/account/overview')
    const nav = screen.getByRole('navigation', { name: 'Section navigation' })
    const account = within(nav).getByRole('group', { name: 'Account' })
    expect(within(account).getAllByRole('link').map((a) => a.textContent)).toEqual(['Overview', 'Security', 'Trading accounts', 'API keys'])
    expect(within(account).getByRole('link', { name: 'Overview' }).getAttribute('aria-current')).toBe('page')
    expect(screen.getByRole('heading', { level: 1, name: 'Overview' })).toBeTruthy()
  })

  it('identity card: initial avatar, user name, the account ID with copy, the current trading account; no level badge (no read endpoint)', async () => {
    enableTradingMock({ delayMs: 0 })
    const writeText = vi.fn(async () => undefined)
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } })
    await openOverview()
    const card = screen.getByTestId('overview-identity')
    expect(within(card).getByText('D')).toBeTruthy()
    expect(within(card).getByText('demo')).toBeTruthy()
    await waitFor(() => expect(within(card).getByTestId('overview-account-id').textContent).toBe('2147483649'))
    expect(within(card).getByText('Main account')).toBeTruthy()
    click('Copy', card)
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('2147483649'))
    expect(within(card).queryByText(/level|tier/i)).toBeNull()
    // switch the trading account: the card follows
    fireEvent.keyDown(await screen.findByRole('button', { name: 'Current account: switch trading account' }), { key: 'Enter' })
    fireEvent.click(within(await screen.findByRole('menu')).getByRole('menuitemradio', { name: /^Swing/ }))
    await waitFor(() => expect(within(screen.getByTestId('overview-identity')).getByTestId('overview-account-id').textContent).toBe('2147483701'))
    expect(within(screen.getByTestId('overview-identity')).getByText('Swing')).toBeTruthy()
  })

  it('without a trading-account list the ID is a dash (not invented) and the account is the main account', async () => {
    enableMock({ delayMs: 0 })
    await openOverview()
    const card = screen.getByTestId('overview-identity')
    expect(within(card).getByTestId('overview-account-id').textContent).toBe('—')
    expect(within(card).queryByRole('button', { name: 'Copy' })).toBeNull()
  })

  it('assets card: without a balance read endpoint it says the feature is not enabled here', async () => {
    enableMock({ delayMs: 0 })
    await openOverview()
    expect(await within(screen.getByTestId('overview-assets')).findByTestId('state-unavailable')).toBeTruthy()
    expect(within(screen.getByTestId('overview-assets')).getByRole('link', { name: 'Go to assets' }).getAttribute('href')).toBe('/assets')
  })

  it('assets card: with a balance read endpoint it shows equity, available, margin and P&L of the current account', async () => {
    enableMock({ delayMs: 0 })
    removeAssets = installAssetsMock({ delayMs: 0 })
    await openOverview()
    const card = screen.getByTestId('overview-assets')
    expect(await within(card).findByText('Total equity')).toBeTruthy()
    for (const label of ['Available', 'Margin in use', 'Unrealised P&L']) expect(within(card).getByText(label)).toBeTruthy()
    expect(within(card).getByText(/assets of the current trading account/)).toBeTruthy()
    expect(within(card).queryByTestId('state-unavailable')).toBeNull()
    // every figure is a fixed-point string with its currency; none is a made-up zero
    expect(card.textContent).toMatch(/\d[\d,]*\.\d+ USDT/)
  })

  it('security summary shows only what was seen: dashes first, then the verified email after the dialog in the security center; keys come from the key list', async () => {
    enableMock({ delayMs: 0 })
    await openOverview()
    const card = screen.getByTestId('overview-security')
    expect(await within(card).findByText('1 active key')).toBeTruthy()
    expect(within(card).getAllByText('—')).toHaveLength(3) // email, authenticator, recovery codes: unknown
    fireEvent.click(within(card).getByRole('link', { name: 'Open security center' }))
    await screen.findByTestId('security-page')
    fireEvent.click(within(screen.getByTestId('row-mail')).getByRole('button', { name: 'Verify' }))
    const dlg = await screen.findByRole('dialog')
    click('Send code', dlg)
    await within(dlg).findByText('The code has been sent. Check your inbox.')
    type(/^Verification code/, '123456', dlg)
    click('Verify email', dlg)
    await within(dlg).findByText('Email verified. You can place orders now.')
    fireEvent.click(within(dlg).getAllByRole('button', { name: 'Close' }).at(-1) as HTMLElement)
    fireEvent.click(within(screen.getByRole('navigation', { name: 'Section navigation' })).getByRole('link', { name: 'Overview' }))
    const again = await screen.findByTestId('overview-security')
    expect(within(again).getByText('Verified')).toBeTruthy() // remembered across pages
    expect(within(again).getAllByText('—')).toHaveLength(2)
  })

  it('the remembered security results are forgotten when the user logs out (a fresh login shows dashes again)', async () => {
    enableMock({ delayMs: 0 })
    recordSecurityKnown('demo', { emailVerified: true })
    await openOverview()
    expect(within(await screen.findByTestId('overview-security')).getByText('Verified')).toBeTruthy()
    fireEvent.keyDown(screen.getByRole('button', { name: 'Account menu' }), { key: 'Enter' })
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Log out' }))
    await screen.findByRole('button', { name: 'Log in' })
    type(/^Username/, 'demo')
    type(/^Password/, 'password1')
    click('Log in')
    await screen.findByTestId('home-page')
    window.history.pushState(null, '', '/account/overview')
    window.dispatchEvent(new PopStateEvent('popstate'))
    const card = await screen.findByTestId('overview-security')
    expect(within(card).queryByText('Verified')).toBeNull()
  })

  it('equity is a dash when the server omits it (no mark price), while the other figures stay', async () => {
    enableMock({ delayMs: 0 })
    removeAssets = installAssetsMock({ delayMs: 0 })
    const real = window.fetch
    vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => {
      const res = await real(input, init)
      if (typeof input !== 'string' || !input.startsWith('/api/v1/balance')) return res
      const body = (await res.json()) as { assets?: Record<string, unknown>[] }
      for (const a of body.assets ?? []) { delete a['equity']; const t = a['trading'] as Record<string, unknown> | undefined; if (t !== undefined) delete t['margin_balance'] }
      return new Response(JSON.stringify(body), { status: 200 })
    })
    await openOverview()
    const card = screen.getByTestId('overview-assets')
    await within(card).findByText('Total equity')
    expect(within(card).getByText('Total equity').nextElementSibling?.textContent).toBe('—')
    expect(within(card).getByText('Available').nextElementSibling?.textContent).toMatch(/\d.* USDT/)
  })

  it('offers only the funding ⇄ trading transfer (to the assets page); there is no transfer between trading accounts', async () => {
    enableTradingMock({ delayMs: 0 })
    removeAssets = installAssetsMock({ delayMs: 0 })
    await openOverview()
    const card = screen.getByTestId('overview-assets')
    expect(within(card).getByRole('link', { name: 'Funding ⇄ trading transfer' }).getAttribute('href')).toBe('/assets')
    await within(card).findByText('Total equity')
    expect(screen.queryByRole('button', { name: /between accounts/i })).toBeNull()
    expect(within(card).queryAllByRole('button')).toHaveLength(0) // only links in the card
  })
  it('quick links go to trade, assets, order history, trade history and API keys', async () => {
    enableMock({ delayMs: 0 })
    await openOverview()
    const quick = screen.getByRole('navigation', { name: 'Quick links' })
    expect(within(quick).getAllByRole('link').map((a) => [a.textContent, a.getAttribute('href')])).toEqual([
      ['Trade', '/trade/BTC_USDT'], ['Assets', '/assets'], ['Order history', '/history/orders'], ['Trade history', '/history/fills'], ['API keys', '/account/api-keys'],
    ])
  })

  it('renders in Traditional Chinese too', async () => {
    enableMock({ delayMs: 0 })
    await openOverview()
    const { i18n } = await import('../../shared/i18n')
    await i18n.changeLanguage('zh-Hant')
    expect(await screen.findByRole('heading', { level: 1, name: '總覽' })).toBeTruthy()
    expect(screen.getByText('安全概況')).toBeTruthy()
  })
})
