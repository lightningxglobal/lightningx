import { createHmac } from 'node:crypto'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { expect, test } from '@playwright/test'

// 主流程的浏览器版（后端见 playwright.journey.config.ts）：账户、入金、划转、对手方的挂单都由 bed 备好，
// 浏览器只做用户做的事——登录、下一张会吃掉对手方挂单的限价买单——然后看页面：委托全部成交、仓位、余额、公共成交。
// 期望值来自 bed 的独立预言（test/mvpjourney/fixture），不是从系统读回来的。

interface Scene {
  Username: string
  Password: string
  Symbol: string
  Price: string
  Qty: string
  Equity: string
  Available: string
  UnrealisedPnl: string
  PositionNet: string
  PublicTradePrice: string
  InitialMargin: string
  Transferred: string
  NewUser: string
  NewPassword: string
  NewEmail: string
  MailDir: string
  ControlURL: string
  Deposited: string
  RestPrice: string
  RestQty: string
  TOTPUser: string
  TOTPEmail: string
  TOTPSeed: string
  SubUser: string
}
const scene = JSON.parse(readFileSync(process.env['MVPJOURNEY_SCENE'] ?? process.env['mvpjourney_scene'] ?? '', 'utf8')) as Scene

/** 页面用千分位显示金额：999.972000 -> 999.972000，1000.000000 -> 1,000.000000。 */
const grouped = (s: string): string => s.replace(/^(-?\d+)(\.\d+)?$/, (_m, i: string, f?: string) => i.replace(/\B(?=(\d{3})+(?!\d))/g, ',') + (f ?? ''))

test('登录后买入，吃掉对手方的挂单：委托全部成交，仓位、余额、公共成交与预言一致', async ({ page }) => {
  const pageErrors: string[] = []
  page.on('pageerror', (e) => pageErrors.push(String(e)))

  await page.goto('/login?next=%2Ftrade%2FBTC_USDT')
  await page.getByLabel('Username').fill(scene.Username)
  await page.getByLabel('Password').fill(scene.Password)
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(page.getByTestId('conn-status')).toHaveText('Connected')

  // 入金与划转的结果：交易账户可用余额是 1000（风险条）
  const risk = page.getByTestId('risk-slot')
  // 风险条四个字段各自取值（按 dt 标签定位对应的 dd），不在整块文本里找
  const field = (label: string) => risk.locator('dl > div').filter({ has: page.locator('dt', { hasText: new RegExp(`^${label}$`) }) }).locator('dd')
  // 成交前没有仓位：权益 = 可用 = 划转进来的 1000（PD459 修复前权益显示 0）；成交后权益才是 1000 减手续费
  await expect(field('Available')).toHaveText(grouped(scene.Transferred))
  await expect(field('Equity')).toHaveText(grouped(scene.Transferred))
  // 对手方的挂单在盘口里
  const book = page.locator('section.book')
  await expect(book.locator('.book-row.ask', { hasText: scene.Price })).toHaveCount(1)

  // 下单：买 0.1 @ 65000（与对手方同价，成交价按挂单价）
  await page.getByLabel('Price (USDT)', { exact: true }).fill(scene.Price)
  await page.getByLabel('Quantity', { exact: true }).fill(scene.Qty)
  await page.getByRole('button', { name: 'Buy BTC', exact: true }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Place order' }).click()

  // 全部成交：当前委托回到 0，历史委托里一行 Filled，盘口那一档没了
  await expect(page.getByRole('tab', { name: /^Open orders 0$/ })).toBeVisible()
  await expect(book.locator('.book-row.ask', { hasText: scene.Price })).toHaveCount(0)
  await page.getByTestId('bottom-panel').getByRole('tab', { name: 'Order history' }).click()
  const filled = page.locator('tbody').getByRole('row', { name: /Filled/ })
  await expect(filled).toHaveCount(1)
  await expect(filled).toContainText(scene.Price)
  await expect(filled).toContainText(scene.Qty)

  // 成交明细：价格、数量
  await page.getByTestId('bottom-panel').getByRole('tab', { name: 'Trades', exact: true }).click()
  const trade = page.locator('tbody').getByRole('row').first()
  await expect(trade).toContainText(scene.Price)
  await expect(trade).toContainText(scene.Qty)

  // 仓位：净仓 +0.1
  await page.getByRole('tab', { name: /^Positions/ }).click()
  await expect(page.locator('tbody').getByRole('row').first()).toContainText(scene.PositionNet)

  // 余额：权益 = 划转的 1000 减 taker 手续费；可用 = 权益减初始保证金；未实现盈亏 0（成交价 = 标记价）
  await expect(field('Equity')).toHaveText(grouped(scene.Equity))
  await expect(field('Available')).toHaveText(grouped(scene.Available))
  await expect(field('Margin used')).toHaveText(grouped(scene.InitialMargin))
  await expect(field('Unrealised PnL')).toHaveText(grouped(scene.UnrealisedPnl))

  // 公共成交（公共行情网关经 mdsd 来的）
  await page.getByRole('tab', { name: 'Recent trades' }).click()
  const pub = page.locator('li.trade-row')
  await expect(pub).toHaveCount(1)
  await expect(pub).toContainText(scene.PublicTradePrice)
  await expect(pub).toContainText(scene.Qty)
  expect(pageErrors).toEqual([])
})

/** accountd 的邮件捕获目录里发给 to 的、种类为 kind（verify / otp）的最新一封信里的验证码；没有就是 undefined。 */
function mailCode(kind: string, to: string): string | undefined {
  const names = readdirSync(scene.MailDir).filter((n) => n.includes(`-${kind}`) && n.endsWith('.txt')).sort()
  for (const name of names.reverse()) {
    const m = /^to: (.*)\ncode: (\d+)\n$/.exec(readFileSync(join(scene.MailDir, name), 'utf8'))
    if (m !== null && m[1] === to) return m[2]
  }
  return undefined
}

// 新用户第一天要走的路（C-123）：界面注册 → 验证邮箱（验证码取自 accountd 的邮件捕获目录）→ 退出再登录 →
// （入金是运营动作，没有界面：bed 的控制口给刚注册的账户入金）→ 资产页看到资金账户到账 → 界面划转到交易账户 →
// 交易页风控条权益 = 可用 = 划转额 → 下一张不会成交的限价买单，出现在当前委托里。
test('新用户：界面注册、验证邮箱、登录、划转、下单', async ({ page, request }) => {
  const pageErrors: string[] = []
  page.on('pageerror', (e) => pageErrors.push(String(e)))

  // 注册：成功后页面自己进入「验证邮箱」页；账户编号取自注册应答（给 bed 入金用，不用于任何断言）
  await page.goto('/register')
  await page.getByLabel('Username').fill(scene.NewUser)
  await page.getByLabel('Password').fill(scene.NewPassword)
  await page.getByLabel('Email (required)').fill(scene.NewEmail)
  const registered = page.waitForResponse((r) => r.request().method() === 'POST' && new URL(r.url()).pathname === '/api/v1/auth/register')
  await page.getByRole('button', { name: 'Create account' }).click()
  const reg = await registered
  expect(reg.status()).toBe(200)
  const account = ((await reg.json()) as { account_id: string }).account_id
  await expect(page).toHaveURL(/\/verify-email/)

  // 验证邮箱：发码，从捕获目录读码，填码确认
  await page.getByRole('button', { name: 'Send code' }).click()
  await expect(page.getByText('The code has been sent. Check your inbox.')).toBeVisible()
  await expect.poll(() => mailCode('verify', scene.NewEmail) ?? '').toMatch(/^\d+$/)
  await page.getByLabel('Verification code').fill(mailCode('verify', scene.NewEmail) ?? '')
  await page.getByRole('button', { name: 'Verify email' }).click()
  await expect(page.getByText('Email verified. You can place orders now.')).toBeVisible()

  // 退出，再用口令登录（同一个浏览器：已认识的设备，不要邮箱码）
  await page.getByRole('button', { name: 'Account menu' }).click()
  await page.getByRole('menuitem', { name: 'Log out' }).click()
  await expect(page.getByRole('link', { name: 'Log in' })).toBeVisible()
  await page.goto('/login?next=%2Fassets')
  await page.getByLabel('Username').fill(scene.NewUser)
  await page.getByLabel('Password').fill(scene.NewPassword)
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(page.getByTestId('assets-page')).toBeVisible()

  // 入金（bed 的运营动作），资产页上资金账户到账
  const deposit = await request.post(`${scene.ControlURL}/deposit`, { data: { account_id: account } })
  expect(deposit.status()).toBe(204)
  const usdtRow = page.getByTestId('assets-page').locator('tbody').getByRole('row', { name: /USDT/ })
  await expect(usdtRow).toContainText(grouped(scene.Deposited))

  // 界面划转：资金账户 → 交易账户
  await usdtRow.getByRole('button', { name: 'Transfer' }).click()
  const dialog = page.getByRole('dialog', { name: 'Transfer between accounts' })
  await expect(dialog.getByLabel('From Funding account To Trading account')).toBeVisible()
  await dialog.getByLabel('Amount').fill(scene.Transferred)
  await dialog.getByRole('button', { name: 'Confirm transfer' }).click()
  await expect(page.getByRole('region', { name: 'Notifications' }).getByText(`Transferred ${scene.Transferred} USDT (Funding account → Trading account)`)).toBeVisible()

  // 交易页：风控条权益 = 可用 = 划转额（没有仓位，PD459）；下一张挂在盘口下方的限价买单
  await page.goto(`/trade/${scene.Symbol}`)
  await expect(page.getByTestId('conn-status')).toHaveText('Connected')
  const risk = page.getByTestId('risk-slot')
  const field = (label: string) => risk.locator('dl > div').filter({ has: page.locator('dt', { hasText: new RegExp(`^${label}$`) }) }).locator('dd')
  await expect(field('Available')).toHaveText(grouped(scene.Transferred))
  await expect(field('Equity')).toHaveText(grouped(scene.Transferred))
  await page.getByLabel('Price (USDT)', { exact: true }).fill(scene.RestPrice)
  await page.getByLabel('Quantity', { exact: true }).fill(scene.RestQty)
  await page.getByRole('button', { name: 'Buy BTC', exact: true }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Place order' }).click()
  await expect(page.getByRole('tab', { name: /^Open orders 1$/ })).toBeVisible()
  const open = page.getByTestId('bottom-panel').locator('tbody').getByRole('row').first()
  await expect(open).toContainText(scene.RestPrice)
  await expect(open).toContainText(scene.RestQty)
  expect(pageErrors).toEqual([])
})

/** RFC 6238 的验证器码（SHA-1、30 秒、6 位），密钥是页面给的 Base32（可带空格）。step 是 30 秒的步号。 */
function totpAt(seedB32: string, step: number): string {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
  let bits = ''
  for (const ch of seedB32.replace(/[\s=]/g, '').toUpperCase()) bits += alphabet.indexOf(ch).toString(2).padStart(5, '0')
  const key = Buffer.from((bits.match(/.{8}/g) ?? []).map((b) => [...b].reduce((v, c) => v * 2 + (c === '1' ? 1 : 0), 0))) // bytes, not amounts
  const counter = Buffer.alloc(8)
  counter.writeBigUInt64BE(BigInt(step))
  const mac = createHmac('sha1', key).update(counter).digest()
  const offset = (mac[mac.length - 1] ?? 0) & 0x0f
  return String((mac.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, '0')
}

// 开了双因子的用户在新设备登录（10.7.7 选项 b，用户 2026-11-20 裁定）：台架备好的用户 dave 已验证邮箱、登录过一次、
// 开了验证器（台架直接写入，见 SeedTOTP）。浏览器（对它来说是一台没用过的设备）登录：口令之后验证器码与邮件码两个都要，
// 只给验证器码不提交；两个都对才进入。之后同一个浏览器再登录（已认识的设备）只要验证器码。
test('开了双因子的用户在新设备登录：验证器码与邮件码两个都要；用过的设备只要验证器码', async ({ page }) => {
  const step = Math.floor(Date.now() / 30_000)
  const before = mailCode('otp', scene.TOTPEmail)
  await page.goto('/login?next=%2Fassets')
  await page.getByLabel('Username').fill(scene.TOTPUser)
  await page.getByLabel('Password').fill(scene.NewPassword)
  await page.getByRole('button', { name: 'Log in' }).click()
  const app = page.getByLabel(/^Authenticator code/)
  const mail = page.getByLabel(/^Email verification code \(6 digits\)/)
  await expect(app).toBeVisible()
  await expect(mail).toBeVisible()
  await expect.poll(() => mailCode('otp', scene.TOTPEmail) ?? '').not.toBe(before ?? '')
  // 只给验证器码：表单要邮件码，不提交
  await app.fill(totpAt(scene.TOTPSeed, step))
  await page.getByRole('button', { name: 'Verify and log in' }).click()
  await expect(page.getByText('Enter the code', { exact: true }).first()).toBeVisible()
  await expect(page).toHaveURL(/\/login/) // nothing was sent: still on the second step
  await mail.fill(mailCode('otp', scene.TOTPEmail) ?? '')
  await page.getByRole('button', { name: 'Verify and log in' }).click()
  await expect(page.getByTestId('assets-page')).toBeVisible()

  // 退出，同一个浏览器再登录：已认识的设备，只要验证器码（下一步的码：上一步已用掉，服务端接受前后各一步）
  await page.getByRole('button', { name: 'Account menu' }).click()
  await page.getByRole('menuitem', { name: 'Log out' }).click()
  await expect(page.getByRole('link', { name: 'Log in' })).toBeVisible()
  const mails = mailCode('otp', scene.TOTPEmail)
  await page.goto('/login?next=%2Fassets')
  await page.getByLabel('Username').fill(scene.TOTPUser)
  await page.getByLabel('Password').fill(scene.NewPassword)
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(app).toBeVisible()
  await expect(mail).toHaveCount(0)
  await app.fill(totpAt(scene.TOTPSeed, Math.max(step + 1, Math.floor(Date.now() / 30_000)))) // past the step the first login spent
  await page.getByRole('button', { name: 'Verify and log in' }).click()
  await expect(page.getByTestId('assets-page')).toBeVisible()
  expect(mailCode('otp', scene.TOTPEmail)).toBe(mails) // no mail for a known device
})

// 子账户切换（C-131）：台架备好的用户 erin 有 1000 USDT 的交易余额、只有主账户。浏览器里：看到只有主账户一行（交易账户之间不允许转账，
// 页面没有任何划转按钮）→ 新建交易账户「Scalp」→ 立即切换（刷新请求带的是新账户编号）→ 交易页的余额应答属于新账户 →
// 整页刷新后仍是它（所选账户记在本标签页，刷新带着它去换令牌）→ 切回主账户，余额回到 1000。
test('子账户：界面新建、切换过去、刷新仍在它、切回主账户', async ({ page }) => {
  const pageErrors: string[] = []
  page.on('pageerror', (e) => pageErrors.push(String(e)))
  const isCall = (method: string, path: string) => (r: { request(): { method(): string }; url(): string }) => r.request().method() === method && new URL(r.url()).pathname === path

  await page.goto('/login?next=%2Faccount%2Ftrading-accounts')
  await page.getByLabel('Username').fill(scene.SubUser)
  await page.getByLabel('Password').fill(scene.NewPassword)
  await page.getByRole('button', { name: 'Log in' }).click()
  const list = page.getByTestId('trading-account-list')
  await expect(list).toBeVisible()
  await expect(list.getByRole('listitem')).toHaveCount(1) // the main account only
  const slot = page.getByTestId('account-slot')
  await expect(slot).toContainText('Main account')
  // trading accounts cannot transfer to each other (only to and from the funding account): the page has no such entry
  await expect(page.getByRole('button', { name: /transfer/i })).toHaveCount(0)

  // create
  const created = page.waitForResponse(isCall('POST', '/api/v1/subaccounts'))
  await page.getByRole('button', { name: 'New trading account' }).click()
  const dialog = page.getByRole('dialog', { name: 'New trading account' })
  await dialog.getByLabel(/^Label/).fill('Scalp')
  await dialog.getByRole('button', { name: 'Create' }).click()
  const made = await created
  expect(made.status()).toBe(200)
  const newId = ((await made.json()) as { account_id: string }).account_id
  await expect(dialog.getByText('Trading account created')).toBeVisible()

  // switch: the refresh carries the new account number and the page now shows that account
  const refresh = page.waitForRequest((r) => r.method() === 'POST' && new URL(r.url()).pathname === '/api/v1/auth/refresh')
  await dialog.getByRole('button', { name: 'Switch to it now' }).click()
  expect(JSON.parse((await refresh).postData() ?? '{}')).toEqual({ account_id: newId })
  await expect(slot).toContainText('Scalp')
  await expect(list.getByRole('listitem')).toHaveCount(2)

  // a full page load restores the chosen account; the trade page's balance is the new (empty) account's, not the main one's
  // 只认 200：新建后观察者登记之前网关可能先答 404／1017／9003，那样的应答没有 account
  const balanceOfNew = page.waitForResponse((r) => isCall('GET', '/api/v1/balance')(r) && r.status() === 200)
  await page.goto(`/trade/${scene.Symbol}`)
  await expect(page.getByTestId('conn-status')).toHaveText('Connected')
  expect(String(((await (await balanceOfNew).json()) as { account: string }).account)).toBe(newId)
  await expect(page.getByTestId('account-slot')).toContainText('Scalp')

  // back to the main account: its 1000 USDT is what the risk bar shows again
  // 只认「不属于新账户」的余额应答：点击之前在途的应答（还是新账户的）不会被误当成主账户的
  const balanceOfMain = page.waitForResponse(async (r) => isCall('GET', '/api/v1/balance')(r) && r.status() === 200 && String(((await r.json()) as { account: string }).account) !== newId)
  await page.getByTestId('account-slot').click()
  await page.getByRole('menuitemradio', { name: /^Main account/ }).click()
  await balanceOfMain
  await expect(page.getByTestId('account-slot')).toContainText('Main account')
  const risk = page.getByTestId('risk-slot')
  const field = (label: string) => risk.locator('dl > div').filter({ has: page.locator('dt', { hasText: new RegExp(`^${label}$`) }) }).locator('dd')
  await expect(field('Available')).toHaveText(grouped(scene.Transferred))
  expect(pageErrors).toEqual([])
})
