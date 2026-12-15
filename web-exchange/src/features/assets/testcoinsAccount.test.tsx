// @vitest-environment jsdom
// 切换账户（令牌变了）：上一个账户的测试币倒计时与结果提示不许留到新账户下。
// 今天「当前账户」恒等于登录账户，切换要走交易账户列表；这里直接把 useCurrentAccount 换成可控的令牌。
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installAssetsMock } from '../../api/assetsMock'
import { resetSessionForTest } from '../../api/session'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetPrefsForTest } from '../../shared/prefs/prefs'

let token = 'tok-A'
vi.mock('../../app/account/CurrentAccount', async (orig) => ({
  ...(await orig<typeof import('../../app/account/CurrentAccount')>()),
  useCurrentAccount: () => ({ key: 'login', name: null, token }),
}))
vi.mock('../market/Chart', () => ({ Chart: () => <div data-testid="chart" /> }))

const symbolsJson = readFileSync('testdata/fixtures/symbols.json', 'utf8')
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })
const grant = { token: 'tok-1', expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 }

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
  token = 'tok-A'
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
    return json(404, { err_code: 1017, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null })
  }))
  remove = installAssetsMock({ delayMs: 0 })
})
afterEach(() => {
  cleanup()
  remove?.()
  remove = null
  vi.unstubAllGlobals()
})

describe('切换账户', () => {
  it('倒计时与结果提示不留到新账户下：申请按钮恢复可用，记录按新账户重取', async () => {
    window.history.replaceState(null, '', '/assets')
    render(<App />)
    const c = within(await screen.findByTestId('test-coins'))
    const ask = () => c.getByRole('button', { name: 'Request test coins' }) as HTMLButtonElement
    fireEvent.click(ask())
    await c.findByText(/was credited/) // 账户 A 的结果提示
    fireEvent.click(ask()) // 模拟层两次申请间隔 20 秒：这一次被限流
    await c.findByRole('timer')
    expect(ask().disabled).toBe(true)

    token = 'tok-B' // 切到账户 B；翻一个偏好让页面重新渲染，它会读到新令牌
    fireEvent.click(screen.getByRole('button', { name: 'Hide amounts' }))
    // 换账户后这一块是新挂载的（key 变了）：重新取，不能再用旧节点
    await waitFor(() => expect(screen.queryByRole('timer')).toBeNull())
    const c2 = within(screen.getByTestId('test-coins'))
    expect(c2.queryByText(/was credited/)).toBeNull()
    expect((c2.getByRole('button', { name: 'Request test coins' }) as HTMLButtonElement).disabled).toBe(false)
  })
})
