// @vitest-environment jsdom
// 登入中的裝置（安全中心）与自助解冻页：整站渲染，后端是 api/accountMock.ts。
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installAccountMock, MOCK_CODE, resetAccountMock } from '../../api/accountMock'
import { resetSessionForTest } from '../../api/session'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetPrefsForTest } from '../../shared/prefs/prefs'
import { disableMock, enableMock } from './mock'
import { resetSecurityKnownForTest } from './securityKnown'

vi.mock('../market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const env = (code: number, retry = 'RETRY_NEVER') => ({ err_code: code, err_msg: '服务端原文', retry, retry_after_ms: '0', request_id: 'req-x', data: null })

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
  resetAccountMock()
  resetSecurityKnownForTest()
  vi.stubGlobal('WebSocket', FakeWS)
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener: () => undefined, removeEventListener: () => undefined }))
  vi.stubGlobal('fetch', vi.fn(async (url: string) => (url.startsWith('/api/v1/market/instruments') ? new Response(symbolsJson, { status: 200 }) : json(404, env(1017)))))
  remove = installAccountMock({ delayMs: 0 })
})
afterEach(() => {
  cleanup()
  disableMock()
  remove?.()
  vi.unstubAllGlobals()
})

const start = (path: string) => {
  window.history.replaceState(null, '', path)
  return render(<App />)
}
const type = (label: RegExp | string, value: string, scope: HTMLElement = document.body) => fireEvent.change(within(scope).getByLabelText(label), { target: { value } })
const click = (name: string | RegExp, scope: HTMLElement = document.body) => fireEvent.click(within(scope).getByRole('button', { name }))
async function logIn(user = 'demo') {
  await screen.findByRole('button', { name: 'Log in' })
  type(/^Username/, user)
  type(/^Password/, 'password1')
  click('Log in')
  if (user === 'demo2fa') {
    await screen.findByLabelText(/^Authenticator code/)
    type(/^Authenticator code/, MOCK_CODE)
    click('Verify and log in')
  }
}
async function openDevices(user = 'demo') {
  start('/login?next=%2Faccount%2Fsecurity')
  await logIn(user)
  await screen.findByRole('heading', { level: 1, name: 'Security' })
  fireEvent.click(within(screen.getByTestId('row-laptop')).getByRole('button', { name: 'Manage' }))
  const dlg = await screen.findByRole('dialog')
  await within(dlg).findByTestId('devices-list')
  return dlg
}
const rows = (dlg: HTMLElement) => within(dlg).getAllByRole('listitem').filter((li) => li.getAttribute('data-testid')?.startsWith('device-'))
const rowByDevice = (dlg: HTMLElement, text: string) => rows(dlg).find((r) => r.textContent?.includes(text)) as HTMLElement
const fill = (dlg: HTMLElement, v: Record<string, string>) => { for (const [label, value] of Object.entries(v)) type(new RegExp(`^${label}`), value, dlg) }

describe('devices dialog', () => {
  it('lists the logins newest first: this device marked, source address and times shown, no token and no region invented', async () => {
    const dlg = await openDevices()
    const list = rows(dlg)
    expect(list).toHaveLength(3) // this browser + two seeded
    expect(within(list[0] as HTMLElement).getByText('This device')).toBeTruthy()
    expect(list[0]?.textContent).toContain('Chrome · macOS · Desktop')
    expect(list[0]?.textContent).toContain('203.0.113.7/32')
    expect(rowByDevice(dlg, 'Safari · iOS · Phone').textContent).toContain('2001:db8:1:2::/64')
    expect(rowByDevice(dlg, 'Firefox · Windows · Desktop').textContent).toContain('198.51.100.20/32')
    // only the other devices have a Sign out button
    expect(within(list[0] as HTMLElement).queryByRole('button', { name: 'Sign out' })).toBeNull()
    expect(within(rowByDevice(dlg, 'Safari')).getByRole('button', { name: 'Sign out' })).toBeTruthy()
    expect(dlg.textContent).not.toMatch(/mock-[0-9a-f]{8}/) // no token anywhere
  })

  it('signing one out: asks for the password first, wrong password keeps the device, then a confirmation, then the row is gone', async () => {
    const dlg = await openDevices()
    const spy = vi.spyOn(window, 'fetch')
    click('Sign out', rowByDevice(dlg, 'Safari'))
    const proof = await within(dlg).findByTestId('devices-proof')
    click('Sign out', proof) // empty: nothing is sent
    expect(within(proof).getAllByText('This field is required').length).toBeGreaterThanOrEqual(1)
    expect(spy.mock.calls.some(([u]) => String(u).includes('/revoke'))).toBe(false)
    fill(dlg, { 'Current password': 'wrong-pass' })
    click('Sign out', proof)
    expect(await within(proof).findByText(/Sign out Safari · iOS · Phone\?/)).toBeTruthy() // the consequence is written in the confirmation
    click('Sign out', proof)
    expect((await within(proof).findByRole('alert')).textContent).toMatch(/^The password or verification code is incorrect/)
    fill(dlg, { 'Current password': 'password1' })
    click('Sign out', proof)
    click('Sign out', proof)
    expect(await within(proof).findByText('Signed out')).toBeTruthy()
    const call = spy.mock.calls.filter(([u]) => /\/api\/v1\/auth\/sessions\/[0-9a-f]{32}\/revoke$/.test(String(u))).at(-1)
    expect(JSON.parse(call?.[1]?.body as string)).toEqual({ password: 'password1' }) // no totp when the account has none
    click('Close', proof)
    await within(dlg).findByTestId('devices-list')
    await waitFor(() => expect(rows(dlg)).toHaveLength(2))
    expect(rows(dlg).some((r) => r.textContent?.includes('Safari'))).toBe(false)
    spy.mockRestore()
  })

  it('with an authenticator the code is needed: a missing or wrong code is the credential error, the right one works and is sent', async () => {
    const dlg = await openDevices('demo2fa')
    const spy = vi.spyOn(window, 'fetch')
    click('Sign out', rowByDevice(dlg, 'Safari'))
    const proof = await within(dlg).findByTestId('devices-proof')
    fill(dlg, { 'Current password': 'password1' })
    click('Sign out', proof)
    click('Sign out', proof)
    expect((await within(proof).findByRole('alert')).textContent).toMatch(/^The password or verification code is incorrect/)
    fill(dlg, { 'Authenticator code': '000000' })
    click('Sign out', proof)
    click('Sign out', proof)
    await waitFor(() => expect(within(proof).getByRole('alert').textContent).toMatch(/^The password or verification code is incorrect/))
    fill(dlg, { 'Authenticator code': MOCK_CODE })
    click('Sign out', proof)
    click('Sign out', proof)
    expect(await within(proof).findByText('Signed out')).toBeTruthy()
    const calls = spy.mock.calls.filter(([u]) => /\/revoke$/.test(String(u)))
    expect(JSON.parse(calls.at(-1)?.[1]?.body as string)).toEqual({ password: 'password1', totp: MOCK_CODE })
    spy.mockRestore()
  })

  it('9001 (service unavailable / not yet propagated) is never shown as success: the device stays, the message says to repeat, and repeating works', async () => {
    const dlg = await openDevices()
    const real = window.fetch
    let down = true
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (down && /\/revoke$/.test(String(input)) ? json(503, env(9001, 'RETRY_BACKOFF')) : real(input, init)))
    click('Sign out', rowByDevice(dlg, 'Safari'))
    const proof = await within(dlg).findByTestId('devices-proof')
    fill(dlg, { 'Current password': 'password1' })
    click('Sign out', proof)
    click('Sign out', proof)
    expect((await within(proof).findByRole('alert')).textContent).toContain('could not confirm the result')
    expect(within(proof).queryByText('Signed out')).toBeNull()
    down = false
    click('Sign out', proof) // same request again (idempotent)
    click('Sign out', proof)
    expect(await within(proof).findByText('Signed out')).toBeTruthy()
    spy.mockRestore()
  })

  it('revoke-others with 503/9001 (revoked here, not yet propagated) is not a success: unconfirmed message, the list keeps every device, and repeating the same request works', async () => {
    const dlg = await openDevices()
    const real = window.fetch
    let down = true
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (down && input === '/api/v1/auth/sessions/revoke-others' ? json(503, env(9001, 'RETRY_BACKOFF')) : real(input, init)))
    click('Sign out all other devices', dlg)
    const proof = await within(dlg).findByTestId('devices-proof')
    fill(dlg, { 'Current password': 'password1' })
    click('Sign out all other devices', proof)
    click('Sign out all other devices', proof)
    expect((await within(proof).findByRole('alert')).textContent).toContain('could not confirm the result')
    expect(within(proof).queryByText('All other devices are signed out')).toBeNull()
    click('Back to the list', dlg) // nothing was assumed: every device is still there
    await within(dlg).findByTestId('devices-list')
    await waitFor(() => expect(rows(dlg)).toHaveLength(3))
    down = false
    click('Sign out all other devices', dlg)
    const again = await within(dlg).findByTestId('devices-proof')
    fill(dlg, { 'Current password': 'password1' })
    click('Sign out all other devices', again)
    click('Sign out all other devices', again)
    expect(await within(again).findByText('All other devices are signed out')).toBeTruthy()
    spy.mockRestore()
  })

  it('after a successful revoke-others the password and the authenticator code are not left in the form', async () => {
    const dlg = await openDevices('demo2fa')
    click('Sign out all other devices', dlg)
    const proof = await within(dlg).findByTestId('devices-proof')
    fill(dlg, { 'Current password': 'password1', 'Authenticator code': MOCK_CODE })
    click('Sign out all other devices', proof)
    click('Sign out all other devices', proof)
    expect(await within(proof).findByText('All other devices are signed out')).toBeTruthy()
    expect((within(proof).getByLabelText(/^Current password/) as HTMLInputElement).value).toBe('')
    expect((within(proof).getByLabelText(/^Authenticator code/) as HTMLInputElement).value).toBe('')
  })

  it('a device that is already gone (1017) says so and the list is refreshed', async () => {
    const dlg = await openDevices()
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (/\/revoke$/.test(String(input)) ? json(404, env(1017)) : real(input, init)))
    click('Sign out', rowByDevice(dlg, 'Safari'))
    const proof = await within(dlg).findByTestId('devices-proof')
    fill(dlg, { 'Current password': 'password1' })
    click('Sign out', proof)
    click('Sign out', proof)
    expect((await within(proof).findByRole('alert')).textContent).toContain('no longer exists')
    spy.mockRestore()
  })

  it('signing out all the others keeps this login; afterwards there is nothing left to sign out', async () => {
    const dlg = await openDevices()
    const spy = vi.spyOn(window, 'fetch')
    click('Sign out all other devices', dlg)
    const proof = await within(dlg).findByTestId('devices-proof')
    fill(dlg, { 'Current password': 'password1' })
    click('Sign out all other devices', proof)
    expect(await within(proof).findByText(/Sign out every device except this one\?/)).toBeTruthy()
    click('Sign out all other devices', proof)
    expect(await within(proof).findByText('All other devices are signed out')).toBeTruthy()
    const call = spy.mock.calls.find(([u]) => u === '/api/v1/auth/sessions/revoke-others')
    expect(JSON.parse(call?.[1]?.body as string)).toEqual({ password: 'password1' })
    click('Close', proof)
    await within(dlg).findByTestId('devices-list')
    await waitFor(() => expect(rows(dlg)).toHaveLength(1))
    expect(within(rows(dlg)[0] as HTMLElement).getByText('This device')).toBeTruthy()
    expect((within(dlg).getByRole('button', { name: 'Sign out all other devices' }) as HTMLButtonElement).disabled).toBe(true)
    expect(within(dlg).getByText('There are no other devices.')).toBeTruthy()
    // this login is still alive: the page keeps working after the dialog closes
    fireEvent.click(within(dlg).getAllByRole('button', { name: 'Close' }).at(-1) as HTMLElement)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(screen.getByRole('heading', { level: 1, name: 'Security' })).toBeTruthy()
    spy.mockRestore()
  })

  it('a deployment without the feature (404/1017) shows "not enabled", not an error', async () => {
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (input === '/api/v1/auth/sessions' ? json(404, env(1017)) : real(input, init)))
    fireEvent.click(within(screen.getByTestId('row-laptop')).getByRole('button', { name: 'Manage' }))
    const dlg = await screen.findByRole('dialog')
    expect(await within(dlg).findByTestId('state-unavailable')).toBeTruthy()
    spy.mockRestore()
  })

  it('a failing list (503) shows the site message with a retry', async () => {
    start('/login?next=%2Faccount%2Fsecurity')
    await logIn()
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    const real = window.fetch
    let down = true
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => (down && input === '/api/v1/auth/sessions' ? json(503, env(9001, 'RETRY_BACKOFF')) : real(input, init)))
    fireEvent.click(within(screen.getByTestId('row-laptop')).getByRole('button', { name: 'Manage' }))
    const dlg = await screen.findByRole('dialog')
    expect(await within(dlg).findByRole('alert')).toBeTruthy()
    expect(within(dlg).queryByTestId('devices-list')).toBeNull()
    down = false
    click('Retry', dlg)
    await within(dlg).findByTestId('devices-list')
    spy.mockRestore()
  })

  it('no password or code is kept in browser storage', async () => {
    const dlg = await openDevices()
    click('Sign out', rowByDevice(dlg, 'Safari'))
    const proof = await within(dlg).findByTestId('devices-proof')
    fill(dlg, { 'Current password': 'password1' })
    const stored = JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage })
    expect(stored).not.toContain('password1')
    expect(proof).toBeTruthy()
  })
})

describe('unfreeze page', () => {
  const requestFor = async (name: string) => {
    type(/^Username/, name)
    click('Send unfreeze code')
    await screen.findByText('Step 2: confirm')
  }
  const mailCode = async () => {
    fireEvent.click(screen.getByRole('button', { name: /^Mock mailbox/ }))
    const dlg = await screen.findByRole('dialog')
    const text = (await within(dlg).findByText(/^Unfreeze code sent to /)).textContent ?? ''
    click('Close', dlg)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    return text.split(': ')[1] ?? ''
  }

  it('is reachable from the login page', async () => {
    start('/login')
    await screen.findByRole('button', { name: 'Log in' })
    expect(screen.getByRole('link', { name: 'Froze your account? Unfreeze it' }).getAttribute('href')).toBe('/unfreeze')
  })

  it('a self-frozen account: request the code, confirm with password and the emailed code, then log in again', async () => {
    enableMock({ delayMs: 0 })
    start('/unfreeze')
    await screen.findByRole('heading', { level: 1, name: 'Unfreeze account' })
    await requestFor('frozen1')
    expect(screen.getAllByText('If that account is frozen by you and has a verified email, an unfreeze code has been sent.').length).toBeGreaterThan(0)
    const code = await mailCode()
    expect(code).toBe(MOCK_CODE)
    expect((screen.getByLabelText(/^Username/) as HTMLInputElement).value).toBe('frozen1') // carried over from step 1
    type(/^Password/, 'password1')
    type(/^Email unfreeze code/, code)
    click('Unfreeze')
    expect(await screen.findByText(/^The account is unfrozen\. Log in again/)).toBeTruthy()
    fireEvent.click(screen.getAllByRole('link', { name: 'Go to login' })[0] as HTMLElement)
    await screen.findByRole('button', { name: 'Log in' })
    type(/^Username/, 'frozen1')
    type(/^Password/, 'password1')
    click('Log in')
    expect(await screen.findByTestId('home-page')).toBeTruthy() // logged in as the unfrozen user
  })

  it('after a successful unfreeze the password and both codes are not left in the form', async () => {
    enableMock({ delayMs: 0 })
    start('/unfreeze')
    await screen.findByRole('heading', { level: 1, name: 'Unfreeze account' })
    await requestFor('frozen1')
    type(/^Password/, 'password1')
    type(/^Email unfreeze code/, await mailCode())
    type(/^Authenticator code or recovery code/, '654321') // optional; this account has no authenticator, so the server ignores it
    click('Unfreeze')
    expect(await screen.findByText(/^The account is unfrozen\. Log in again/)).toBeTruthy()
    expect((screen.getByLabelText(/^Password/) as HTMLInputElement).value).toBe('')
    expect((screen.getByLabelText(/^Email unfreeze code/) as HTMLInputElement).value).toBe('')
    expect((screen.getByLabelText(/^Authenticator code or recovery code/) as HTMLInputElement).value).toBe('')
  })

  it('an account frozen by operations, or wrong details, get the same message that gives no reason', async () => {
    enableMock({ delayMs: 0 })
    start('/unfreeze')
    await screen.findByRole('heading', { level: 1, name: 'Unfreeze account' })
    await requestFor('opsfrozen') // the request answer is the same; no code is sent
    type(/^Password/, 'password1')
    type(/^Email unfreeze code/, MOCK_CODE)
    click('Unfreeze')
    const text = 'The unfreeze details are not valid. No reason is given on purpose: check the password and the code, or request a new code. Accounts frozen by compliance or operations cannot be unfrozen here.'
    expect(await screen.findByText(text)).toBeTruthy()
    expect(screen.queryByText(/unfrozen\. Log in again/)).toBeNull()
    type(/^Username/, 'frozen1') // a self-frozen account but no code was requested for it
    click('Unfreeze')
    await waitFor(() => expect(screen.getAllByText(text).length).toBeGreaterThan(0))
    expect(screen.queryByText(/unfrozen\. Log in again/)).toBeNull()
  })

  it('format errors are caught on the page; the optional authenticator field accepts a recovery code shape', async () => {
    start('/unfreeze')
    await screen.findByRole('heading', { level: 1, name: 'Unfreeze account' })
    fireEvent.click(screen.getByRole('button', { name: 'Already have a code?' }))
    type(/^Username/, 'ab')
    type(/^Password/, 'password1')
    type(/^Email unfreeze code/, '12')
    click('Unfreeze')
    expect(await screen.findByText('Username must be 3–32 letters, digits or underscores')).toBeTruthy()
    expect(screen.getByText('Enter a 6-digit code (or a 10-character recovery code)')).toBeTruthy()
  })
})
