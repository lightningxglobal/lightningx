import { randomBytes } from 'node:crypto'
import type { Page } from '@playwright/test'
import { connStatus, expect, LOGIN_THEN_TRADE, loginUi, logoutUi, newAccount, PASSWORD, test } from './helpers'

test('注册 -> 自动登录 -> 进交易页并连上 WS，console 零错误', async ({ page, problems }) => {
  const username = `reg_${randomBytes(4).toString('hex')}`
  await page.goto(LOGIN_THEN_TRADE)
  await page.getByRole('button', { name: 'Sign up' }).click()
  await page.getByLabel('Username').fill(username)
  await page.getByLabel('Password').fill(PASSWORD)
  await page.getByLabel(/Email/).fill(`${username}@example.com`)
  await page.getByRole('button', { name: 'Create account' }).click()

  // 注册后直接去验证邮箱（回跳地址保留）；这里选「稍后再说」，回到原来要去的交易页
  await expect(page.getByRole('heading', { level: 1, name: 'Verify email' })).toBeVisible()
  await page.getByRole('link', { name: 'Later' }).click()

  await expect(connStatus(page)).toHaveText('Connected')
  await expect(page.getByRole('tab', { name: 'Order book' })).toBeVisible()
  await expect(page.getByRole('heading', { name: 'Place order' })).toBeVisible()
  await expect(page.getByText(username)).toBeVisible()
  // 合约来自 /api/v1/market/instruments，两个精度不同的合约都在
  await expect(page.getByRole('button', { name: 'BTC/USDT' })).toBeVisible()
  await expect(page.getByRole('button', { name: 'ETH/USDT' })).toBeVisible()
  expect(problems, 'console 不该有错误').toEqual([])
})

test('登录失败：显示本站文案，错误码在「详情」里，留在登录页', async ({ page }) => {
  await page.goto('/login')
  await page.getByLabel('Username').fill('nobody_here')
  await page.getByLabel('Password').fill(PASSWORD)
  await page.getByRole('button', { name: 'Log in' }).click()
  const alert = page.getByRole('alert')
  await expect(alert).toContainText('Login failed')
  await expect(alert).not.toContainText('2010') // 码与服务端原文只在详情里
  await alert.getByRole('button', { name: 'Details' }).click()
  await expect(alert).toContainText('2010')
  await expect(page.getByRole('button', { name: 'Log in' })).toBeVisible()
  expect(await page.evaluate(() => sessionStorage.getItem('matching.user'))).toBeNull()
})

// 两套后端都把访问期压到 6 秒（playwright.config.ts、playwright.split.config.ts）：过半即续期。
// 访问令牌只在页面内存里，读不到：登录应答里的令牌（页面登录时拿到的那个）在这里记下，用来对照。
const trackLoginToken = (page: Page) => {
  let token = ''
  page.on('response', (r) => {
    if (r.url().endsWith('/api/v1/auth/login') && r.request().method() === 'POST') void r.json().then((b: { token?: string }) => { token = b.token ?? '' })
  })
  return () => token
}
// 页面的刷新 cookie（HttpOnly，脚本读不到，浏览器上下文里取）。
const refreshCookie = async (page: Page) => (await page.context().cookies()).find((c) => c.name === 'refresh_token')

test('令牌在连接内续期：空闲超过访问期之后连接还在；令牌与刷新凭据都不在 sessionStorage/localStorage 里', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'renew')
  let sockets = 0
  page.on('websocket', () => { sockets++ })
  const first = trackLoginToken(page)
  await loginUi(page, a.username)
  const opened = sockets
  await page.waitForTimeout(8_000) // 超过一个访问期
  await expect(connStatus(page)).toHaveText('Connected')
  expect(sockets, '续期不重建 WebSocket').toBe(opened)
  const stale = await request.get('/api/v1/orders', { headers: { Authorization: `Bearer ${first()}` } })
  expect(stale.status(), '登录时的令牌已过访问期').toBe(401)
  const stored = await page.evaluate(() => JSON.stringify({ ...sessionStorage }) + JSON.stringify({ ...localStorage }))
  expect(stored).not.toContain(first())
  const cookie = await refreshCookie(page)
  expect(cookie?.httpOnly, '刷新凭据是 HttpOnly cookie').toBe(true)
  expect(stored).not.toContain(cookie?.value ?? 'x')
  expect(problems, 'console 不该有错误').toEqual([])
})

test('空闲超过访问期后刷新页面：用 cookie 换回令牌，仍在线，委托列表能取到', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'idle')
  await loginUi(page, a.username)
  await page.waitForTimeout(8_000) // 超过一个访问期
  await page.reload()
  await expect(page.getByRole('button', { name: 'Log in' })).toHaveCount(0)
  await expect(connStatus(page)).toHaveText('Connected')
  expect(problems, 'console 不该有错误').toEqual([])
})

test('退出之后旧令牌被拒', async ({ page, request }) => {
  const a = await newAccount(request, 'bye')
  const loginTok = trackLoginToken(page)
  await loginUi(page, a.username)
  const tok = loginTok()
  const orders = () => request.get('/api/v1/orders', { headers: { Authorization: `Bearer ${tok}` } })
  // 退出之前它还有效：之后的 401 只能来自退出，而不是访问期（6 秒）恰好到了。
  expect((await orders()).status(), '退出前令牌有效').toBe(200)
  const loggedOut = page.waitForResponse((r) => r.url().endsWith('/api/v1/auth/logout') && r.request().method() === 'POST')
  await logoutUi(page)
  expect((await loggedOut).status()).toBe(200)
  await expect(page.getByRole('button', { name: 'Log in' })).toBeVisible()
  expect((await orders()).status(), '退出之后同一个令牌被拒').toBe(401)
})

// 撤销后重连用登录帧认证，收到 2009 后清会话并停止重连。
test('会话在别处被注销：重连登录被拒，回登录页、清掉存着的会话', async ({ page, request }) => {
  const a = await newAccount(request, 'revoked')
  await loginUi(page, a.username)
  const cookie = await refreshCookie(page)
  expect(cookie, '登录写了刷新 cookie').toBeTruthy()
  const handshakes: { url: string; reqId: string; tokenMatches: boolean; rejected: boolean }[] = []
  // 访问期只有 6 秒，重连时令牌总在 30 秒的刷新窗口内：页面先 POST 刷新、被 2009 拒绝，不会发出登录帧。
  // 登录帧被拒的那条路（令牌新鲜、但会话已撤销）在这套配置下走不到，由 useLive.test.tsx 覆盖。
  let refreshDenied = false
  page.on('response', (r) => {
    if (r.url().endsWith('/api/v1/auth/refresh') && r.request().method() === 'POST' && r.status() === 401) refreshDenied = true
  })
  page.on('websocket', (ws) => {
    const url = new URL(ws.url())
    if (url.pathname !== '/api/v1/ws') return
    const observed = { url: ws.url(), reqId: '', tokenMatches: false, rejected: false }
    handshakes.push(observed)
    ws.on('framesent', ({ payload }) => {
      try {
        const frame = JSON.parse(payload.toString()) as Record<string, unknown>
        if (frame.op === 'login' && typeof frame.req_id === 'string') {
          observed.reqId = frame.req_id
          observed.tokenMatches = typeof frame.token === 'string' && frame.token !== ''
        }
      } catch { /* unrelated non-JSON frame */ }
    })
    ws.on('framereceived', ({ payload }) => {
      try {
        const frame = JSON.parse(payload.toString()) as Record<string, unknown>
        if (frame.op === 'login' && frame.req_id === observed.reqId && frame.err_code === 2009) observed.rejected = true
      } catch { /* unrelated non-JSON frame */ }
    })
  })
  // 另一个上下文（不是这个页面）只凭刷新 cookie 退出
  const out = await request.post('/api/v1/auth/logout', { headers: { Cookie: `refresh_token=${cookie!.value}` } })
  expect(out.status()).toBe(200)
  await expect(page.getByRole('button', { name: 'Log in' })).toBeVisible({ timeout: 15_000 })
  expect(await page.evaluate(() => sessionStorage.getItem('matching.user'))).toBeNull()
  expect(handshakes.length, '至少重连过一次（被拒的那次）').toBeGreaterThan(0)
  const frameRejected = handshakes.some((h) => new URL(h.url).search === '' && h.reqId !== '' && h.tokenMatches && h.rejected)
  expect(frameRejected || refreshDenied, '重连被拒：登录帧收到 2009，或重连前的刷新被 401 拒绝').toBe(true)
  expect(handshakes.every((h) => new URL(h.url).search === ''), 'URL 里不带令牌').toBe(true)
  const settled = handshakes.length
  await page.waitForTimeout(6_000) // 退避上限 5 秒：还在重连的话这里会多出握手
  expect(handshakes.length, '回登录页之后不再重连').toBe(settled)
})
