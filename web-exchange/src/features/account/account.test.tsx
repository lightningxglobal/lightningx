// @vitest-environment jsdom
// 账户包的页面：整站渲染（真路由、真会话），后端是 api/accountMock.ts 的模拟层。
import qrcode from 'qrcode-generator'
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installAccountMock, MOCK_CODE, mockNewDeviceForTest, mockRecoveryCodesForTest, resetAccountMock } from '../../api/accountMock'
import { login as apiLogin } from '../../api/auth'
import { resetSessionForTest } from '../../api/session'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { i18n } from '../../shared/i18n'
import { resetPrefsForTest } from '../../shared/prefs/prefs'
import { disableMock, enableMock } from './mock'
import { resetSecurityKnownForTest } from './securityKnown'

vi.mock('../market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const notThere = () => json(404, { err_code: 1017, err_msg: '路由不存在', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'req-x', data: null })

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
let realBackend = false // true：不装模拟层，所有账户路由都是 404/1017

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
  remove = realBackend ? null : installAccountMock({ delayMs: 0 })
})
afterEach(() => {
  cleanup()
  disableMock()
  remove?.()
  realBackend = false
  vi.unstubAllGlobals()
})

const start = (path: string) => {
  window.history.replaceState(null, '', path)
  return render(<App />)
}
const here = () => `${window.location.pathname}${window.location.search}`
const type = (label: RegExp | string, value: string, scope: HTMLElement = document.body) => fireEvent.change(within(scope).getByLabelText(label), { target: { value } })
const click = (name: string | RegExp, scope: HTMLElement = document.body) => fireEvent.click(within(scope).getByRole('button', { name }))

async function logIn(user = 'demo', password = 'password1') {
  await screen.findByRole('button', { name: 'Log in' })
  type(/^Username/, user)
  type(/^Password/, password)
  click('Log in')
}
async function openAs(path: string, user = 'demo') {
  start(path)
  await logIn(user)
  await screen.findByRole('heading', { level: 1, name: path === '/account/api-keys' ? 'API keys' : 'Security' })
}
const section = (id: string) => screen.getByTestId(id)
const dialog = () => screen.findByRole('dialog')
/** 设置行上的操作按钮：行用图标名标识（row-lock、row-shield…）。 */
const rowButton = (row: string, name: string | RegExp) => within(screen.getByTestId(`row-${row}`)).getByRole(name instanceof RegExp || typeof name === 'string' ? 'button' : 'button', { name })
const openRow = async (row: string, name: string | RegExp) => { fireEvent.click(rowButton(row, name)); return dialog() }
const closeDialog = (dlg: HTMLElement) => click('Close', dlg)

describe('login with two-step verification', () => {
  it('asks for the 6-digit code of the authenticator app (naming Google Authenticator) after the password, and lands on the original page', async () => {
    start('/login')
    await logIn('demo2fa')
    const input = (await screen.findByLabelText(/^Authenticator code \(6 digits\)/)) as HTMLInputElement
    expect(screen.queryByLabelText(/^Password/)).toBeNull()
    expect(screen.getByText(/6-digit code from your authenticator app \(such as Google Authenticator\) to finish logging in/)).toBeTruthy()
    // input experience: numeric keypad, one-time-code autofill, focused straight away
    expect(input.getAttribute('inputmode')).toBe('numeric')
    expect(input.getAttribute('autocomplete')).toBe('one-time-code')
    expect(document.activeElement).toBe(input)
    type(/^Authenticator code/, '12345')
    click('Verify and log in')
    expect(await screen.findByText('Enter the 6-digit code from your authenticator app')).toBeTruthy()
    type(/^Authenticator code/, MOCK_CODE)
    click('Verify and log in')
    expect(await screen.findByTestId('home-page')).toBeTruthy()
  })

  it('a code pasted with spaces is cleaned, and Enter submits as soon as six digits are in', async () => {
    start('/login')
    await logIn('demo2fa')
    const input = (await screen.findByLabelText(/^Authenticator code/)) as HTMLInputElement
    fireEvent.change(input, { target: { value: '123 456' } })
    expect(input.value).toBe('123456')
    const spy = vi.spyOn(window, 'fetch')
    fireEvent.submit(input.closest('form') as HTMLFormElement) // what Enter does in a form
    await screen.findByTestId('home-page')
    const call = spy.mock.calls.find(([u]) => u === '/api/v1/auth/login/mfa')
    expect(JSON.parse(call?.[1]?.body as string)).toMatchObject({ code: '123456' })
    spy.mockRestore()
  })

  it('"use a recovery code instead" switches the field and back, and "back" returns to the password', async () => {
    start('/login')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code/)
    fireEvent.click(screen.getByRole('button', { name: 'Use a recovery code instead' }))
    const rec = (await screen.findByLabelText(/^Recovery code/)) as HTMLInputElement
    expect(rec.getAttribute('autocomplete')).toBe('off')
    expect(document.activeElement).toBe(rec)
    type(/^Recovery code/, '123456')
    click('Verify and log in')
    expect(await screen.findByText('A recovery code has 10 letters or digits (a hyphen in the middle is fine)')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Use the authenticator code instead' }))
    expect(await screen.findByLabelText(/^Authenticator code \(6 digits\)/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Back to enter your password again' }))
    expect(await screen.findByLabelText(/^Password/)).toBeTruthy()
    expect((screen.getByLabelText(/^Password/) as HTMLInputElement).value).toBe('') // the password is asked for again
  })

  it('a wrong code sends the user back to the password, whatever the reason (same 2010)', async () => {
    start('/login')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code/)
    type(/^Authenticator code/, '000000')
    click('Verify and log in')
    expect(await screen.findByText('The code was wrong, or the login timed out. Start again from your password.')).toBeTruthy()
    expect((screen.getByLabelText(/^Password/) as HTMLInputElement).value).toBe('')
  })

  it('a recovery code logs in (hyphen allowed, pasted spaces ignored)', async () => {
    start('/login')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code/)
    fireEvent.click(screen.getByRole('button', { name: 'Use a recovery code instead' }))
    const code = mockRecoveryCodesForTest('demo2fa')[0] ?? ''
    type(/^Recovery code/, `${code.slice(0, 5)}- ${code.slice(5)}`)
    click('Verify and log in')
    expect(await screen.findByTestId('home-page')).toBeTruthy()
  })

  // 10.7.7：新设备登录（没开验证器）
  it('a new device asks for the code mailed to the account email, with no recovery-code switch, and completes the login with it', async () => {
    mockNewDeviceForTest('demo')
    start('/login')
    await logIn('demo')
    const input = (await screen.findByLabelText(/^Email verification code \(6 digits\)/)) as HTMLInputElement
    expect(screen.getByText(/This is a new device for your account/)).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Use a recovery code instead' })).toBeNull()
    expect(screen.queryByLabelText(/^Authenticator code/)).toBeNull()
    expect(input.getAttribute('inputmode')).toBe('numeric')
    type(/^Email verification code/, MOCK_CODE)
    click('Verify and log in')
    expect(await screen.findByTestId('home-page')).toBeTruthy()
    // end with no live session: an App left logged in can still be finishing async work (stream login, renewal)
    // that touches the module-level session of the next test
    fireEvent.keyDown(await screen.findByRole('button', { name: 'Account menu', hidden: true }), { key: 'Enter' })
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Log out' }))
    await screen.findByRole('link', { name: 'Log in' })
  })

  // 10.7.7 选项 b（用户 2026-11-20 裁定）：开了验证器的账户在新设备登录，验证器码与邮件码两个都要
  it('a new device of an account with an authenticator asks for both codes and sends them together', async () => {
    mockNewDeviceForTest('demo2fa')
    start('/login')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code \(6 digits\)/)
    const mail = screen.getByLabelText(/^Email verification code \(6 digits\)/) as HTMLInputElement
    expect(screen.getByText(/you need both to finish logging in/)).toBeTruthy()
    expect(mail.getAttribute('inputmode')).toBe('numeric')
    expect(screen.getByRole('button', { name: 'Use a recovery code instead' })).toBeTruthy() // a recovery code still stands in for the authenticator
    // the authenticator code alone is not enough: the form asks for the mailed one, nothing is sent
    const spy = vi.spyOn(window, 'fetch')
    type(/^Authenticator code/, MOCK_CODE)
    click('Verify and log in')
    expect(await screen.findByText('Enter the code')).toBeTruthy()
    expect(spy.mock.calls.find(([u]) => u === '/api/v1/auth/login/mfa')).toBeUndefined()
    fireEvent.change(mail, { target: { value: '123 456' } })
    expect(mail.value).toBe(MOCK_CODE)
    click('Verify and log in')
    expect(await screen.findByTestId('home-page')).toBeTruthy()
    const call = spy.mock.calls.find(([u]) => u === '/api/v1/auth/login/mfa')
    expect(JSON.parse(call?.[1]?.body as string)).toMatchObject({ code: MOCK_CODE, email_code: MOCK_CODE })
    spy.mockRestore()
    fireEvent.keyDown(await screen.findByRole('button', { name: 'Account menu', hidden: true }), { key: 'Enter' })
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Log out' }))
    await screen.findByRole('link', { name: 'Log in' })
  })

  it('a wrong mailed code with a right authenticator code sends the user back to the password (same 2010)', async () => {
    mockNewDeviceForTest('demo2fa')
    start('/login')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code/)
    type(/^Authenticator code/, MOCK_CODE)
    type(/^Email verification code/, '000000')
    click('Verify and log in')
    expect(await screen.findByText('The code was wrong, or the login timed out. Start again from your password.')).toBeTruthy()
  })

  it('wrong password shows the site copy, not the server message', async () => {
    start('/login')
    await logIn('demo', 'password9')
    const alert = await screen.findByRole('alert')
    expect(alert.textContent).toMatch(/^Login failed/)
    expect(alert.textContent).not.toContain('用户名')
    expect(screen.getByRole('link', { name: 'Forgot your password?' }).getAttribute('href')).toBe('/reset-password')
  })
})

describe('registration, then email verification', () => {
  it('a new account registers, is sent straight to verification (next kept), verifies, and continues', async () => {
    start('/register?next=%2Faccount%2Fsecurity')
    type(/^Username/, 'newbie')
    type(/^Password/, 'Birch-Path1!')
    type(/^Email/, 'newbie@example.com')
    click('Create account')
    await screen.findByRole('heading', { level: 1, name: 'Verify email' })
    expect(here()).toBe('/verify-email?next=%2Faccount%2Fsecurity')
    expect(screen.getByText('Account created')).toBeTruthy()
    click('Send code')
    expect(await screen.findByText('The code has been sent. Check your inbox.')).toBeTruthy()
    type(/^Verification code/, '000000')
    click('Verify email')
    expect(await screen.findByText('The code is wrong or has expired. Send a new code and try again.')).toBeTruthy()
    type(/^Verification code/, MOCK_CODE)
    click('Verify email')
    expect(await screen.findByText('Email verified. You can place orders now.')).toBeTruthy()
    fireEvent.click(screen.getByRole('link', { name: 'Continue' }))
    await screen.findByRole('heading', { level: 1, name: 'Security' })
  })

  it('verifies the email in a dialog from the security page; the dialog cannot be dismissed while a request runs', async () => {
    await openAs('/account/security')
    const dlg = await openRow('mail', 'Verify')
    click('Send code', dlg)
    expect(await within(dlg).findByText('The code has been sent. Check your inbox.')).toBeTruthy()
    type(/^Verification code/, MOCK_CODE, dlg)
    click('Verify email', dlg)
    expect(await within(dlg).findByText('Email verified. You can place orders now.')).toBeTruthy()
    click('Close', within(dlg).getByTestId('verify-confirm'))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(within(screen.getByTestId('row-mail')).getByText('Verified')).toBeTruthy() // seen this session
  })

  it('the verification page asks anonymous visitors to log in first', async () => {
    start('/verify-email')
    expect(await screen.findByText('Log in first to verify your email')).toBeTruthy()
    expect(screen.getByRole('link', { name: 'Go to login' }).getAttribute('href')).toBe('/login')
  })

  it('the verification page works for a logged-in user (opened from inside the app)', async () => {
    start('/login')
    await logIn('demo')
    await screen.findByTestId('home-page')
    window.history.pushState(null, '', '/verify-email')
    window.dispatchEvent(new PopStateEvent('popstate'))
    await screen.findByRole('heading', { level: 1, name: 'Verify email' })
    click('Send code')
    type(/^Verification code/, MOCK_CODE)
    click('Verify email')
    expect(await screen.findByText('Email verified. You can place orders now.')).toBeTruthy()
  })
})

describe('reset password', () => {
  const readMailbox = async () => {
    fireEvent.click(screen.getByRole('button', { name: /^Mock mailbox/ }))
    const dlg = await dialog()
    const mail = await within(dlg).findByText(/^Password reset code sent to demo@example\.com: /)
    const code = (mail.textContent ?? '').split(': ')[1] ?? ''
    closeDialog(dlg)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    return code
  }

  it('request, take the code from the mock mailbox, set a new password, log in with it', async () => {
    enableMock({ delayMs: 0 })
    start('/reset-password')
    type(/^Username/, 'demo')
    click('Send reset code')
    expect(await screen.findByText('If that account has a verified email, a reset code has been sent.')).toBeTruthy()
    const code = await readMailbox()
    type(/^Reset code/, code)
    type(/^New password$/, 'Birch-Path2!')
    type(/^New password again/, 'Birch-Path3!')
    click('Reset password')
    expect(await screen.findByText('The two entries do not match')).toBeTruthy()
    type(/^New password again/, 'Birch-Path2!')
    click('Reset password')
    expect(await screen.findByText(/^Password reset\. Log in with the new password/)).toBeTruthy()
    fireEvent.click(screen.getAllByRole('link', { name: 'Go to login' })[0] as HTMLElement)
    await logIn('demo', 'Birch-Path2!')
    expect(await screen.findByTestId('home-page')).toBeTruthy()
  })

  it('an invalid reset code says to request a new one', async () => {
    start('/reset-password')
    fireEvent.click(screen.getByRole('button', { name: 'Already have a reset code?' }))
    type(/^Reset code/, '0'.repeat(32))
    type(/^New password$/, 'Birch-Path2!')
    type(/^New password again/, 'Birch-Path2!')
    click('Reset password')
    expect(await screen.findByText('The reset code is invalid or expired, or the verification code is wrong. Request a new reset code.')).toBeTruthy()
  })
})

describe('security page', () => {
  const fill = (dlg: HTMLElement, values: Record<string, string>) => { for (const [label, v] of Object.entries(values)) type(new RegExp(`^${label}`), v, dlg) }

  it('the page itself has no inputs and no standing warning; the level overview and the setting rows are there', async () => {
    await openAs('/account/security')
    expect(screen.queryAllByRole('textbox')).toHaveLength(0)
    expect(document.querySelectorAll('input')).toHaveLength(0)
    expect(screen.queryByText(/revoke all API keys together/)).toBeNull()
    const level = section('security-level')
    expect(within(level).getByRole('progressbar').getAttribute('aria-valuenow')).toBe('1')
    expect(within(level).getByText('1 of 4 set')).toBeTruthy()
    expect(within(level).getByText('3 more with unknown status')).toBeTruthy()
    expect(within(section('row-shield')).getByText('Unknown')).toBeTruthy() // no read endpoint: unknown, not a made-up value
    expect(within(section('danger-zone')).getByRole('button', { name: 'Log out of all devices' })).toBeTruthy()
  })

  it('login alerts: each switchable one is a row with its state and an on/off button; security emails are not listed', async () => {
    await openAs('/account/security')
    const card = await screen.findByTestId('notification-prefs')
    const row = await within(card).findByTestId('notify-login_new_address')
    expect(within(card).queryByTestId('notify-password_changed')).toBeNull()
    expect(within(row).getByText('On')).toBeTruthy()
    fireEvent.click(within(row).getByRole('button', { name: 'Turn off' }))
    expect(await within(row).findByText('Off')).toBeTruthy()
    expect(await screen.findByText('Alert switched off')).toBeTruthy()
    fireEvent.click(within(row).getByRole('button', { name: 'Turn on' }))
    expect(await within(row).findByText('On')).toBeTruthy()
    expect(document.querySelectorAll('input')).toHaveLength(0) // still no inputs on the page itself
  })

  it('changing the password asks first (the consequence is written in the confirmation), then ends the session', async () => {
    await openAs('/account/security')
    const dlg = await openRow('lock', 'Change')
    fill(dlg, { 'Current password': 'password1', 'New password$': 'Birch-Path2!', 'New password again': 'Birch-Path2!' })
    click('Change password', dlg)
    expect(await within(dlg).findByText(/revoke all API keys together/)).toBeTruthy()
    click('Change password', dlg)
    await waitFor(() => expect(here()).toBe('/login'))
    await logIn('demo', 'password1')
    // the old password no longer works: the exact site copy for 2010 (the server text stays in the details)
    expect((await screen.findByRole('alert')).textContent).toContain('Login failed: the username, password or verification code is incorrect, or the login step timed out. Start again from your password.')
  })

  it('a wrong current password returns to the form with the credential message', async () => {
    await openAs('/account/security')
    const dlg = await openRow('lock', 'Change')
    fill(dlg, { 'Current password': 'wrong-pass', 'New password$': 'Birch-Path2!', 'New password again': 'Birch-Path2!' })
    click('Change password', dlg)
    click('Change password', dlg)
    expect(await within(dlg).findByText(/^The password or verification code is incorrect/)).toBeTruthy()
    expect(here()).toBe('/account/security')
  })

  it('validation errors sit beside the fields and nothing is sent', async () => {
    await openAs('/account/security')
    const dlg = await openRow('lock', 'Change')
    click('Change password', dlg)
    expect(within(dlg).getAllByText('This field is required').length).toBeGreaterThanOrEqual(3)
    expect(within(dlg).queryByText(/revoke all API keys together/)).toBeNull()
  })

  it('freezing needs an explicit confirmation whose default focus is Cancel, then locks the account', async () => {
    await openAs('/account/security')
    const dlg = await openRow('freeze', 'Freeze account')
    fill(dlg, { 'Current password': 'password1' })
    click('Freeze account', dlg)
    await waitFor(() => expect(document.activeElement).toBe(within(dlg).getByRole('button', { name: 'Cancel' })))
    click('Freeze account', dlg)
    await waitFor(() => expect(here()).toBe('/login'))
    await logIn('demo', 'password1')
    expect((await screen.findByRole('alert')).textContent).toMatch(/^Login failed/)
  })

  it('log out of all devices ends this session too', async () => {
    await openAs('/account/security')
    const dlg = await openRow('devices', 'Log out of all devices')
    fill(dlg, { 'Current password': 'password1' })
    click('Log out of all devices', dlg)
    click('Log out of all devices', dlg)
    await waitFor(() => expect(here()).toBe('/login'))
  })

  it('changing the email ends the session; the new address must be verified again', async () => {
    await openAs('/account/security')
    const dlg = await openRow('at', 'Change')
    click('Send code to current email', dlg)
    expect(await within(dlg).findByText('The code has been sent.')).toBeTruthy()
    fill(dlg, { 'New email': 'fresh@example.com', 'Current password': 'password1', 'Email verification code': MOCK_CODE })
    click('Change email', dlg)
    expect(await within(dlg).findByText(/starts unverified/)).toBeTruthy()
    click('Change email', dlg)
    await waitFor(() => expect(here()).toBe('/login'))
  })

  it('two-step setup: seed and recovery codes are shown once and never stored', async () => {
    await openAs('/account/security')
    const dlg = await openRow('shield', 'Manage')
    click('Set up', dlg)
    fill(dlg, { 'Current password': 'password1' })
    click('Start setup', dlg)
    // guided in three numbered steps: install an app, scan or enter the key, enter the code
    const steps = await within(dlg).findByTestId('enroll-steps')
    expect(within(steps).getAllByRole('heading', { level: 3 }).map((h) => h.textContent)).toEqual([
      'Download and open an authenticator app', 'Scan the QR code, or enter the key by hand', 'Enter the 6-digit code the app shows',
    ])
    expect(within(steps).getAllByRole('listitem').length).toBeGreaterThanOrEqual(3 + 3) // 3 steps + 3 named apps
    for (const app of ['Google Authenticator', 'Authy', 'Microsoft Authenticator']) expect(within(steps).getByText(app)).toBeTruthy()
    expect(steps.querySelectorAll('a')).toHaveLength(0) // no outside links, no tracking
    const seedBlock = within(dlg).getByRole('region', { name: 'Authenticator key (shown only once)' })
    expect(await within(seedBlock).findByRole('img', { name: 'QR code for your authenticator app: scan it with the app' })).toBeTruthy()
    // the manual key is behind "Cannot scan?": grouped in fours, with a copy button, and the type spelled out
    const toggle = within(seedBlock).getByRole('button', { name: 'Cannot scan? Enter the key by hand' })
    expect(toggle.getAttribute('aria-expanded')).toBe('false')
    const panelId = toggle.getAttribute('aria-controls') ?? ''
    expect((document.getElementById(panelId) as HTMLElement).hidden).toBe(true) // collapsed, but the controlled element exists
    expect(within(steps).getByRole('list', { hidden: false })).toBeTruthy()
    fireEvent.click(toggle)
    expect((document.getElementById(panelId) as HTMLElement).hidden).toBe(false)
    const grouped = within(seedBlock).getByTestId('manual-key').textContent ?? ''
    expect(grouped).toMatch(/^([A-Z2-7]{4} ){3}[A-Z2-7]{4}$/)
    const seed = grouped.replace(/ /g, '')
    expect(within(seedBlock).getByText('Time-based (TOTP)')).toBeTruthy()
    expect(within(seedBlock).queryByText('Digits')).toBeNull() // the response carries no parameters, so none are claimed
    const writeText = vi.fn(async () => undefined)
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } })
    click('Copy', seedBlock)
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(seed))
    // the QR code and the manual key come from the same response: the QR of the otpauth address built from this key is what is drawn
    const ref = qrcode(0, 'M')
    ref.addData(`otpauth://totp/Exchange:demo?secret=${seed}&issuer=Exchange`)
    ref.make()
    let expected = ''
    for (let y = 0; y < ref.getModuleCount(); y++) for (let x = 0; x < ref.getModuleCount(); x++) if (ref.isDark(y, x)) expected += `M${x + 4} ${y + 4}h1v1h-1z`
    expect(seedBlock.querySelector('svg.acct-qr path')?.getAttribute('d')).toBe(expected)

    click('Send email code', dlg)
    expect(await within(dlg).findByText('The code has been sent.')).toBeTruthy()
    fill(dlg, { 'Current password': 'password1', 'Email verification code': MOCK_CODE, 'Authenticator code': '000000' })
    click('Confirm and enable', dlg)
    expect(await within(dlg).findByText(/^The password or verification code is incorrect/)).toBeTruthy()
    type(/^Authenticator code/, MOCK_CODE, dlg)
    click('Confirm and enable', dlg)

    const block = await within(dlg).findByRole('region', { name: 'Recovery codes (shown only once)' })
    const codes = (within(block).getByText(/^[A-Z2-9]{10}/).textContent ?? '').split('\n')
    expect(codes).toHaveLength(10)
    const stored = JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage })
    for (const secret of [seed, ...codes, 'password1']) expect(stored).not.toContain(secret)
    click('I have saved them', block)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(screen.queryByRole('img', { name: /QR code/ })).toBeNull() // destroyed with the dialog
    expect(within(section('row-shield')).getByText('Enabled')).toBeTruthy() // seen this session
    expect(within(section('security-level')).getByText('3 of 4 set')).toBeTruthy()

    const rec = await openRow('recovery', 'View and regenerate')
    click('Show remaining count', rec)
    expect(await within(rec).findByText('10 recovery codes remaining')).toBeTruthy()
    fill(rec, { 'Current password': 'password1', 'Authenticator code': MOCK_CODE })
    click('Regenerate', rec)
    click('Regenerate', rec)
    const block2 = await within(rec).findByRole('region', { name: 'Recovery codes (shown only once)' })
    expect((within(block2).getByText(/^[A-Z2-9]{10}/).textContent ?? '').split('\n')[0]).not.toBe(codes[0])
  })

  it('giving up the setup: asks first, says the key will not be shown again, closes the dialog and the key is gone from the page and from storage', async () => {
    await openAs('/account/security')
    const dlg = await openRow('shield', 'Manage')
    click('Set up', dlg)
    fill(dlg, { 'Current password': 'password1' })
    click('Start setup', dlg)
    const panel = await within(dlg).findByTestId('seed-panel')
    fireEvent.click(within(panel).getByRole('button', { name: 'Cannot scan? Enter the key by hand' }))
    const seed = (within(panel).getByTestId('manual-key').textContent ?? '').replace(/ /g, '')
    expect(seed).toMatch(/^[A-Z2-7]{16}$/)
    // the dialog is locked while the key is on screen: this button is the way out
    fireEvent.keyDown(dlg, { key: 'Escape' })
    expect(screen.getByRole('dialog')).toBeTruthy()
    click('Give up setup', dlg)
    const ask = await within(dlg).findByTestId('enroll-giveup')
    expect(within(ask).getByText(/The key will not be shown again; next time you start over/)).toBeTruthy()
    await waitFor(() => expect(document.activeElement).toBe(within(ask).getByRole('button', { name: 'Cancel' }))) // not the default
    click('Cancel', ask) // back to the steps, the same key
    expect(within(dlg).getByTestId('seed-panel')).toBeTruthy()
    click('Give up setup', dlg)
    click('Give up', await within(dlg).findByTestId('enroll-giveup'))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(document.body.textContent).not.toContain(seed)
    expect(document.body.textContent).not.toContain(seed.slice(0, 4))
    const stored = JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage })
    expect(stored).not.toContain(seed)
    expect(within(screen.getByTestId('row-shield')).getByText('Unknown')).toBeTruthy() // nothing was turned on
    // starting again works (the server drops the unconfirmed key)
    const again = await openRow('shield', 'Manage')
    click('Set up', again)
    expect(within(again).getByLabelText(/^Current password/)).toBeTruthy()
  })

  it('a response whose QR address and key disagree shows neither, only an error, and can still be given up', async () => {
    await openAs('/account/security')
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => {
      const res = await real(input, init)
      if (input !== '/api/v1/auth/totp/enroll') return res
      const body = (await res.json()) as { seed: string; uri: string }
      return new Response(JSON.stringify({ ...body, uri: body.uri.replace(/secret=[A-Z2-7]+/, 'secret=AAAAAAAAAAAAAAAA') }), { status: 200 })
    })
    const dlg = await openRow('shield', 'Manage')
    click('Set up', dlg)
    fill(dlg, { 'Current password': 'password1' })
    click('Start setup', dlg)
    const panel = await within(dlg).findByTestId('seed-panel')
    expect(within(panel).getByText(/do not match, so neither is shown/)).toBeTruthy()
    expect(within(panel).queryByRole('img')).toBeNull()
    expect(within(panel).queryByTestId('manual-key')).toBeNull()
    expect(dlg.textContent).not.toMatch(/AAAA AAAA/)
    click('Give up setup', dlg)
    click('Give up', await within(dlg).findByTestId('enroll-giveup'))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    spy.mockRestore()
  })

  it('the authenticator-code field of the confirmation step says "6-digit code from your app", not something about recovery codes', async () => {
    await openAs('/account/security')
    const dlg = await openRow('shield', 'Manage')
    click('Set up', dlg)
    fill(dlg, { 'Current password': 'password1' })
    click('Start setup', dlg)
    await within(dlg).findByTestId('enroll-steps')
    fill(dlg, { 'Current password': 'password1', 'Email verification code': MOCK_CODE, 'Authenticator code': 'abc' })
    click('Confirm and enable', dlg)
    expect(await within(dlg).findByText('Enter the 6-digit code from your authenticator app')).toBeTruthy()
  })

  it('turning off two-step verification is a danger confirmation; the server error comes back as site copy', async () => {
    await openAs('/account/security', 'demo')
    const dlg = await openRow('shield', 'Manage')
    click('Turn off', dlg)
    // demo has no authenticator, so the mock answers 1001
    fill(dlg, { 'Current password': 'password1', 'Authenticator code or recovery code': MOCK_CODE })
    click('Turn off', dlg)
    await waitFor(() => expect(document.activeElement).toBe(within(dlg).getByRole('button', { name: 'Cancel' })))
    click('Turn off', dlg)
    expect((await within(dlg).findByRole('alert')).textContent).not.toContain('没有启用')
  })

  it('the mock bar is one slim line; the mailbox opens in a dialog', async () => {
    enableMock({ delayMs: 0 })
    await openAs('/account/security')
    const bar = section('mock-bar')
    expect(within(bar).getByText('Mock data')).toBeTruthy()
    fireEvent.click(within(bar).getByRole('button', { name: /^Mock mailbox/ }))
    const dlg = await dialog()
    expect(within(dlg).getByText(/every verification code is 123456/)).toBeTruthy()
  })

  it('renders in Traditional Chinese too', async () => {
    await openAs('/account/security')
    await i18n.changeLanguage('zh-Hant')
    expect(await screen.findByText('登入密碼')).toBeTruthy()
    expect(screen.getByText('危險操作')).toBeTruthy()
  })
})

describe('dialogs: focus, locking, and secrets that disappear', () => {
  const fill = (dlg: HTMLElement, values: Record<string, string>) => { for (const [label, v] of Object.entries(values)) type(new RegExp(`^${label}`), v, dlg) }

  it('switching between the form and the confirmation moves focus to the new view, also when a failure sends the user back', async () => {
    await openAs('/account/security')
    const dlg = await openRow('lock', 'Change')
    fill(dlg, { 'Current password': 'wrong-pass', 'New password$': 'Birch-Path2!', 'New password again': 'Birch-Path2!' })
    click('Change password', dlg)
    await waitFor(() => expect(document.activeElement).toBe(within(dlg).getByRole('button', { name: 'Cancel' })))
    click('Change password', dlg)
    await within(dlg).findByRole('alert')
    await waitFor(() => expect(document.activeElement).toBe(within(dlg).getByLabelText(/^Current password/)))
  })

  it('the recovery codes cannot be dismissed with Esc or the X; only "I have saved them" closes, and the codes are gone after', async () => {
    await openAs('/account/security')
    let dlg = await openRow('shield', 'Manage')
    click('Set up', dlg)
    fill(dlg, { 'Current password': 'password1' })
    click('Start setup', dlg)
    await within(dlg).findByRole('region', { name: 'Authenticator key (shown only once)' })
    fireEvent.keyDown(dlg, { key: 'Escape' })
    click('Close', dlg) // the X
    expect(screen.getByRole('dialog')).toBeTruthy() // the seed is on screen: still open
    fill(dlg, { 'Current password': 'password1', 'Email verification code': MOCK_CODE, 'Authenticator code': MOCK_CODE })
    click('Confirm and enable', dlg)
    const block = await within(dlg).findByRole('region', { name: 'Recovery codes (shown only once)' })
    const first = (within(block).getByText(/^[A-Z2-9]{10}/).textContent ?? '').split('\n')[0] ?? ''
    fireEvent.keyDown(dlg, { key: 'Escape' })
    expect(screen.getByRole('dialog')).toBeTruthy()
    click('I have saved them', block)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(document.body.textContent).not.toContain(first) // destroyed with the dialog
    dlg = await openRow('shield', 'Manage')
    expect(within(dlg).queryByTestId('once-secret')).toBeNull()
    expect(within(dlg).getByRole('button', { name: 'Set up' })).toBeTruthy()
    fireEvent.keyDown(dlg, { key: 'Escape' }) // nothing locked now: Esc closes
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('a request in flight keeps the dialog open', async () => {
    remove?.()
    remove = installAccountMock({ delayMs: 150 })
    await openAs('/account/security')
    const dlg = await openRow('devices', 'Log out of all devices')
    fill(dlg, { 'Current password': 'wrong-pass' })
    click('Log out of all devices', dlg)
    click('Log out of all devices', dlg)
    fireEvent.keyDown(dlg, { key: 'Escape' })
    expect(screen.getByRole('dialog')).toBeTruthy()
    await within(dlg).findByRole('alert')
    fireEvent.keyDown(dlg, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('turning off two-step verification really turns it off: the right request goes out and the account logs in without a second step', async () => {
    start('/account/security')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code/)
    type(/^Authenticator code/, MOCK_CODE)
    click('Verify and log in')
    await screen.findByRole('heading', { level: 1, name: 'Security' })
    const spy = vi.spyOn(window, 'fetch')
    const dlg = await openRow('shield', 'Manage')
    click('Turn off', dlg)
    fill(dlg, { 'Current password': 'password1', 'Authenticator code or recovery code': MOCK_CODE })
    click('Turn off', dlg)
    click('Turn off', dlg)
    expect(await within(dlg).findByText('Two-step verification turned off')).toBeTruthy()
    const call = spy.mock.calls.find(([u]) => u === '/api/v1/auth/totp/disable')
    expect(call?.[1]?.method).toBe('POST')
    expect(JSON.parse(call?.[1]?.body as string)).toEqual({ password: 'password1', code: MOCK_CODE })
    expect(within(screen.getByTestId('row-shield')).getByText('Not enabled')).toBeTruthy()
    expect((await apiLogin('demo2fa', 'password1')).kind).toBe('granted')
    spy.mockRestore()
  })

  it('disabling with a recovery code offers the email-code button', async () => {
    await openAs('/account/security')
    const dlg = await openRow('shield', 'Manage')
    click('Turn off', dlg)
    click('Send email code', dlg)
    expect(await within(dlg).findByText('The code has been sent.')).toBeTruthy()
  })
})

describe('dialog locking details', () => {
  const fill = (dlg: HTMLElement, values: Record<string, string>) => { for (const [label, v] of Object.entries(values)) type(new RegExp(`^${label}`), v, dlg) }

  it('no Back button once setup started, while the recovery codes are on screen, or while a request runs; the X is disabled while locked', async () => {
    remove?.()
    remove = installAccountMock({ delayMs: 120 })
    await openAs('/account/security')
    const dlg = await openRow('shield', 'Manage')
    click('Set up', dlg)
    expect(within(dlg).getByRole('button', { name: 'Back' })).toBeTruthy() // nothing started yet
    fill(dlg, { 'Current password': 'password1' })
    click('Start setup', dlg)
    expect(within(dlg).queryByRole('button', { name: 'Back' })).toBeNull() // request in flight
    await within(dlg).findByRole('region', { name: 'Authenticator key (shown only once)' })
    expect(within(dlg).queryByRole('button', { name: 'Back' })).toBeNull() // seed on screen, setup started
    expect((within(dlg).getAllByRole('button', { name: 'Close' })[0] as HTMLButtonElement).disabled).toBe(true)
    fill(dlg, { 'Current password': 'password1', 'Email verification code': MOCK_CODE, 'Authenticator code': MOCK_CODE })
    click('Confirm and enable', dlg)
    await within(dlg).findByRole('region', { name: 'Recovery codes (shown only once)' })
    expect(within(dlg).queryByRole('button', { name: 'Back' })).toBeNull()
  })

  it('the Cancel and Generate-again buttons are disabled while the create request runs', async () => {
    remove?.()
    remove = installAccountMock({ delayMs: 120 })
    vi.stubGlobal('crypto', { getRandomValues: crypto.getRandomValues.bind(crypto), randomUUID: crypto.randomUUID.bind(crypto), subtle: undefined })
    await openAs('/account/api-keys')
    fireEvent.click(await screen.findByRole('button', { name: 'Create API key' }))
    const dlg = await dialog()
    type(/^Public key \(/, `${'D'.repeat(43)}=`, dlg)
    type(/^Current password/, 'password1', dlg)
    type(/^Authenticator code/, MOCK_CODE, dlg)
    click('Create key', dlg)
    await waitFor(() => expect((within(dlg).getByRole('button', { name: 'Cancel' }) as HTMLButtonElement).disabled).toBe(true))
    await within(dlg).findByText('API key created')
  })

  it('unreadable recovery codes after a successful confirmation: the user is told to regenerate at once, and the row shows Enabled', async () => {
    await openAs('/account/security')
    const real = window.fetch
    const spy = vi.spyOn(window, 'fetch').mockImplementation(async (input, init) => {
      if (input === '/api/v1/auth/totp/confirm') {
        await real(input, init) // the server did enable it
        return new Response(JSON.stringify({ unexpected: true }), { status: 200 })
      }
      return real(input, init)
    })
    const dlg = await openRow('shield', 'Manage')
    click('Set up', dlg)
    fill(dlg, { 'Current password': 'password1' })
    click('Start setup', dlg)
    await within(dlg).findByRole('region', { name: 'Authenticator key (shown only once)' })
    fill(dlg, { 'Current password': 'password1', 'Email verification code': MOCK_CODE, 'Authenticator code': MOCK_CODE })
    click('Confirm and enable', dlg)
    expect(await within(dlg).findByText(/Regenerate the recovery codes right away/)).toBeTruthy()
    fireEvent.click(within(dlg).getAllByRole('button', { name: 'Close' }).at(-1) as HTMLElement) // the body's Close, not the X
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(within(screen.getByTestId('row-shield')).getByText('Enabled')).toBeTruthy()
    spy.mockRestore()
  })

  it('a freshly registered user never sees the "log in first" notice on the verification page', async () => {
    const seen: string[] = []
    const observer = new MutationObserver(() => { seen.push(document.body.textContent ?? '') })
    start('/register?next=%2Faccount%2Fsecurity')
    observer.observe(document.body, { childList: true, subtree: true, characterData: true })
    type(/^Username/, 'newbie2')
    type(/^Password/, 'Birch-Path1!')
    type(/^Email/, 'newbie2@example.com')
    click('Create account')
    await screen.findByRole('heading', { level: 1, name: 'Verify email' })
    await screen.findByRole('button', { name: 'Send code' })
    observer.disconnect()
    expect(seen.some((t) => t.includes('Log in first to verify your email'))).toBe(false)
  })
})

describe('login and registration details', () => {
  it('gives the auth form an accessible title and offers a public market link', async () => {
    start('/login?next=%2Fassets')
    const form = await screen.findByRole('form', { name: 'Log in' })
    expect(within(form).getByLabelText('Username').getAttribute('autocomplete')).toBe('username')
    expect(within(form).getByLabelText('Password').getAttribute('autocomplete')).toBe('current-password')
    expect(screen.getByRole('link', { name: 'View all markets' }).getAttribute('href')).toBe('/markets')
    click('Sign up', form)
    const registration = await screen.findByRole('form', { name: 'Create account' })
    expect(within(registration).getByLabelText('Password').getAttribute('autocomplete')).toBe('new-password')
    expect(within(registration).getByLabelText(/Email/)).toBeTruthy()
  })

  it('the password length is counted in bytes, like the server: three CJK characters (9 bytes) pass local validation', async () => {
    start('/login')
    await screen.findByRole('button', { name: 'Log in' })
    type(/^Username/, 'demo')
    type(/^Password/, '\u5bc6\u78bc\u5bc6')
    click('Log in')
    expect((await screen.findByRole('alert')).textContent).toMatch(/^Login failed/) // reached the server instead of "Password must be 8–128 characters"
    expect(screen.queryByText('Password must be 8–128 characters')).toBeNull()
  })

  it('a taken username gets its own message', async () => {
    start('/register')
    type(/^Username/, 'demo')
    type(/^Password/, 'Birch-Path1!')
    type(/^Email/, 'x@example.com')
    click('Create account')
    expect((await screen.findByRole('alert')).textContent).toMatch(/^That username is already taken/)
  })

  it('the mock bar is app-level: it shows on the login page too', async () => {
    enableMock({ delayMs: 0 })
    start('/login')
    await screen.findByRole('button', { name: 'Log in' })
    expect(within(screen.getByTestId('mock-bar')).getByText('Mock data')).toBeTruthy()
  })

  it('English plural for the remaining recovery codes', () => {
    expect(i18n.t('account:recovery.remaining', { count: 1 })).toBe('1 recovery code remaining')
    expect(i18n.t('account:recovery.remaining', { count: 10 })).toBe('10 recovery codes remaining')
  })
})

describe('without the backend capability', () => {
  it('shows the not-enabled state instead of an error, on lists and on forms', async () => {
    await openAs('/account/security')
    remove?.() // the account routes now answer 404/1017, like a deployment without accountd
    remove = null
    const dlg = await openRow('freeze', 'Freeze account')
    type(/^Current password/, 'password1', dlg)
    click('Freeze account', dlg)
    click('Freeze account', dlg)
    expect(await within(dlg).findByTestId('state-unavailable')).toBeTruthy()
    closeDialog(dlg)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    fireEvent.click(screen.getByRole('link', { name: 'API keys' }))
    await screen.findByRole('heading', { level: 1, name: 'API keys' })
    expect(await within(section('key-list')).findByTestId('state-unavailable')).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Create API key' })).toBeNull()
  })
})

describe('API keys page', () => {
  const PK = `${'A'.repeat(43)}=`
  const rowOf = (text: string) => screen.getByText(text).closest('tr') as HTMLElement
  const stubCrypto = (subtle: unknown) => vi.stubGlobal('crypto', { getRandomValues: crypto.getRandomValues.bind(crypto), randomUUID: crypto.randomUUID.bind(crypto), subtle })
  const openCreate = async () => { fireEvent.click(await screen.findByRole('button', { name: 'Create API key' })); return dialog() }

  it('lists keys, validates before sending, creates from a pasted public key, then revokes it', async () => {
    stubCrypto(undefined)
    await openAs('/account/api-keys')
    const list = section('key-list')
    expect(await within(list).findByText('bot')).toBeTruthy()
    expect(within(list).getByText('Read')).toBeTruthy() // scope badges
    const dlg = await openCreate()
    expect(within(dlg).getByText('This browser does not support Ed25519, so you can only paste a public key you generated yourself.')).toBeTruthy()
    expect(within(dlg).queryByRole('tab', { name: 'Generate in the browser' })).toBeNull()

    click('Create key', dlg)
    expect(within(dlg).getAllByText('This field is required').length).toBe(3) // public key, password, TOTP
    type(/^Public key \(/, 'short', dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText('The public key must be standard Base64 of 44 characters (32-byte Ed25519)')).toBeTruthy()
    expect(within(dlg).getByLabelText(/^Authenticator code/)).toBeTruthy()
    fireEvent.click(within(dlg).getByRole('checkbox', { name: /^Trade/ }))
    expect(within(dlg).getByLabelText(/^Authenticator code/)).toBeTruthy()
    fireEvent.click(within(dlg).getByRole('checkbox', { name: /^Trade/ }))
    type(/^Public key \(/, PK, dlg)
    type(/^Label/, 'ci', dlg)
    type(/^Authenticator code/, MOCK_CODE, dlg)
    type(/^Current password/, 'wrong-pass', dlg)
    click('Create key', dlg)
    expect((await within(dlg).findByRole('alert')).textContent).toMatch(/^The password or verification code is incorrect/)
    type(/^Current password/, 'password1', dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText('API key created')).toBeTruthy()
    click('Close', within(dlg).getByTestId('key-created'))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(await within(list).findByText('ci')).toBeTruthy()

    fireEvent.click(within(rowOf('ci')).getByRole('button', { name: 'Revoke' }))
    const confirm = await screen.findByRole('alertdialog')
    click('Revoke', confirm)
    expect(await within(confirm).findByText('This field is required')).toBeTruthy()
    type(/^Authenticator code/, 'ABCDE-12345', confirm)
    click('Revoke', confirm)
    expect(await within(confirm).findByText('Enter the 6-digit code from your authenticator app')).toBeTruthy()
    type(/^Authenticator code/, MOCK_CODE, confirm)
    click('Revoke', confirm)
    await waitFor(() => expect(within(rowOf('ci')).getByText('Revoked')).toBeTruthy())
    expect(within(rowOf('bot')).getByText('Active')).toBeTruthy()
  })

  it('shows an empty state with a create button when there are no keys', async () => {
    stubCrypto(undefined)
    start('/account/api-keys')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code/)
    type(/^Authenticator code/, MOCK_CODE)
    click('Verify and log in')
    await screen.findByRole('heading', { level: 1, name: 'API keys' })
    expect(await screen.findByTestId('keys-empty')).toBeTruthy()
    const dlg = await openCreate()
    expect(within(dlg).getByLabelText(/^Public key \(/)).toBeTruthy()
  })

  it('generates an Ed25519 pair in the browser; the private key is shown once after creation and never stored', async () => {
    const pub = new Uint8Array(32).map((_, i) => i + 2)
    const pk8 = new Uint8Array(48).map((_, i) => i + 7)
    stubCrypto({
      generateKey: vi.fn(async () => ({ publicKey: { k: 'pub' }, privateKey: { k: 'priv' } })),
      exportKey: vi.fn(async (format: string) => (format === 'raw' ? pub.buffer : pk8.buffer)),
    })
    await openAs('/account/api-keys')
    const dlg = await openCreate()
    fireEvent.mouseDown(await within(dlg).findByRole('tab', { name: 'Generate in the browser' }), { button: 0 })
    click('Create key', dlg)
    expect(within(dlg).getByText('Generate a key pair first')).toBeTruthy()
    click('Generate key pair', dlg)
    const shown = await within(dlg).findByTestId('generated-public-key')
    expect(shown.textContent).toBe('AgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4fICE=')
    type(/^Current password/, 'password1', dlg)
    type(/^Authenticator code/, MOCK_CODE, dlg)
    click('Create key', dlg)
    const block = await within(dlg).findByRole('region', { name: 'Private key (shown only once)' })
    expect(within(block).getByText(/BEGIN PRIVATE KEY/).textContent).toContain('END PRIVATE KEY')
    expect(within(block).getByRole('button', { name: 'Download' })).toBeTruthy()
    const stored = JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage })
    expect(stored).not.toContain('BEGIN PRIVATE')
    click('I have saved it', block)
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('checks IPv4 allowlists and counts the label in characters; a duplicate public key gets the conflict message', async () => {
    stubCrypto(undefined)
    await openAs('/account/api-keys')
    const dlg = await openCreate()
    type(/^Public key \(/, `AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=`, dlg) // the key the seeded bot already uses
    type(/^Current password/, 'password1', dlg)
    type(/^Authenticator code/, MOCK_CODE, dlg)
    type(/^IP allowlist/, '999.1.1.1', dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText(/^That IP or range is not valid/)).toBeTruthy()
    type(/^IP allowlist/, '2001:db8::1', dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText(/^That IP or range is not valid/)).toBeTruthy()
    type(/^IP allowlist/, '10.0.0.1/24', dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText(/^The range does not match its mask/)).toBeTruthy()
    type(/^IP allowlist/, '10.0.0.1, 10.0.0.1', dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText('The IP allowlist has a duplicate entry')).toBeTruthy()
    type(/^IP allowlist/, Array.from({ length: 21 }, (_, i) => `10.0.${i}.1`).join(' '), dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText('The IP allowlist holds at most 20 entries')).toBeTruthy()
    type(/^Label/, '\u{1F600}'.repeat(65), dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText('The label is at most 64 characters')).toBeTruthy()
    type(/^Label/, '\u{1F600}'.repeat(64), dlg) // 64 characters (128 UTF-16 units) is fine
    type(/^IP allowlist/, '203.0.113.0/24, 10.0.0.1', dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText('That public key is already registered, or the key limit is reached (30 active, 120 in total).')).toBeTruthy()
  })

  it('regenerating the key pair changes the idempotency key; the private key never goes into a request', async () => {
    let n = 0
    stubCrypto({
      generateKey: vi.fn(async () => ({ publicKey: { k: 'pub' }, privateKey: { k: 'priv' } })),
      exportKey: vi.fn(async (format: string) => { n += format === 'raw' ? 1 : 0; return (format === 'raw' ? new Uint8Array(32).fill(10 + n) : new Uint8Array(48).fill(90)).buffer }),
    })
    await openAs('/account/api-keys')
    const spy = vi.spyOn(window, 'fetch')
    const dlg = await openCreate()
    fireEvent.mouseDown(await within(dlg).findByRole('tab', { name: 'Generate in the browser' }), { button: 0 })
    click('Generate key pair', dlg)
    await within(dlg).findByTestId('generated-public-key')
    type(/^Authenticator code/, MOCK_CODE, dlg)
    type(/^Current password/, 'wrong-pass', dlg)
    click('Create key', dlg)
    await within(dlg).findByRole('alert')
    click('Generate again', dlg)
    await waitFor(() => expect(within(dlg).getByTestId('generated-public-key').textContent).not.toBe(''))
    type(/^Current password/, 'password1', dlg)
    click('Create key', dlg)
    await within(dlg).findByText('API key created')
    const posts = spy.mock.calls.filter(([u, i]) => u === '/api/v1/api-keys' && i?.method === 'POST')
    expect(posts).toHaveLength(2)
    const keysOf = posts.map(([, i]) => (i?.headers as Record<string, string>)['Idempotency-Key'])
    expect(keysOf[0]).not.toBe(keysOf[1])
    const bodies = posts.map(([, i]) => JSON.parse(i?.body as string) as { public_key: string })
    expect(bodies[0]?.public_key).not.toBe(bodies[1]?.public_key)
    expect(JSON.stringify(bodies)).not.toContain('PRIVATE')
    spy.mockRestore()
  })

  it('a transfer key on a two-step account needs the code', async () => {
    stubCrypto(undefined)
    start('/account/api-keys')
    await logIn('demo2fa')
    await screen.findByLabelText(/^Authenticator code/)
    type(/^Authenticator code/, MOCK_CODE)
    click('Verify and log in')
    await screen.findByRole('heading', { level: 1, name: 'API keys' })
    const dlg = await openCreate()
    fireEvent.click(within(dlg).getByRole('checkbox', { name: /^Transfer/ }))
    type(/^Public key \(/, PK, dlg)
    type(/^Current password/, 'password1', dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText('This field is required')).toBeTruthy()
    type(/^Authenticator code/, MOCK_CODE, dlg)
    click('Create key', dlg)
    expect(await within(dlg).findByText('API key created')).toBeTruthy()
  })
})
