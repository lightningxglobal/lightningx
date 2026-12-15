import type { Locator, Page } from '@playwright/test'
import { connStatus, expect, newAccount, PASSWORD, test } from './helpers'

/** 只按 Tab 走到目标（最多 max 下）：不用 focus()，焦点顺序本身就是被验证的东西。 */
async function tabTo(page: Page, target: Locator, max: number): Promise<void> {
  for (let i = 0; i < max; i++) {
    if (await target.evaluate((el) => el === document.activeElement)) return
    await page.keyboard.press('Tab')
  }
  await expect(target).toBeFocused()
}

// 第 3 条主流程：未登录看行情与交易页 → 点下单被引导登录 → 登录后回到原合约。
test('未登录看交易页，被引导登录后回到原合约，下单区随即可用', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'journey')
  await page.goto('/trade/ETH_USDT')
  await expect(connStatus(page)).toHaveText('Connected')
  // 行情不登录可看：盘口页签与行情条在；下单区与底部页签是「登录后可用」
  await expect(page.getByRole('tab', { name: 'Order book' })).toBeVisible()
  const gates = page.getByTestId('login-required')
  await expect(gates).toHaveCount(2)
  await expect(page.getByLabel('Price (USDT)', { exact: true })).toHaveCount(0)
  // 下单区里的登录按钮带着当前合约去登录页
  await gates.first().getByRole('link', { name: 'Log in to continue' }).click()
  await expect(page).toHaveURL(/\/login\?next=%2Ftrade%2FETH_USDT$/)
  await page.getByLabel('Username').fill(a.username)
  await page.getByLabel('Password').fill(PASSWORD)
  await page.getByRole('button', { name: 'Log in' }).click()
  // 回到原合约（不是默认的第一个合约），下单区已经可用
  await expect(page).toHaveURL(/\/trade\/ETH_USDT$/)
  await expect(page.getByRole('heading', { name: 'Place order' })).toBeVisible()
  await expect(page.getByLabel('Price (USDT)', { exact: true })).toBeVisible()
  await expect(page.getByTestId('login-required')).toHaveCount(0)
  expect(problems).toEqual([])
})

// 6.7：所有功能只用键盘可达。这条证明的是单进程拓扑里能做的那一段：价格框与数量框起，Tab 走到提交、确认弹窗、再 Tab 走到撤单按钮，
// 全程没有鼠标点击、没有 focus()（起点两个输入框用 focus() 落脚，之后的焦点顺序都靠 Tab）。规划里的「主流程 1」（含划转、仓位、杠杆等）在单进程拓扑做不了。
test('只用键盘走完下单主流程：填价量、Tab 到提交、确认、Tab 到撤单', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'keys')
  await page.goto(`/login?next=${encodeURIComponent('/trade/ETH_USDT')}`)
  await page.getByLabel('Username').fill(a.username)
  await page.getByLabel('Password').fill(PASSWORD)
  await page.keyboard.press('Enter')
  await expect(connStatus(page)).toHaveText('Connected')

  const price = page.getByLabel('Price (USDT)', { exact: true })
  const qty = page.getByLabel('Quantity', { exact: true })
  await price.focus() // 起点：价格输入框
  await page.keyboard.type('2500.0000')
  // 上下键按最小变动价位（0.0010）加减
  await page.keyboard.press('ArrowUp')
  await expect(price).toHaveValue('2500.0010')
  await page.keyboard.press('ArrowDown')
  await expect(price).toHaveValue('2500.0000')
  await page.keyboard.press('Tab') // 步长按钮不在 Tab 顺序里：下一站就是数量框
  await expect(qty).toBeFocused()
  await page.keyboard.type('0.05')
  // Tab 顺序与视觉顺序一致：25%、50%、75%、100%（没有余额读口时是禁用的，被跳过）、有效方式、只减仓、提交
  const submit = page.getByRole('button', { name: /^Buy ETH$/ })
  await tabTo(page, submit, 8)
  await page.keyboard.press('Enter')
  // 确认弹窗：焦点在弹窗里的确认按钮上，回车确认
  const dialog = page.getByRole('alertdialog')
  await expect(dialog).toBeVisible()
  await expect(dialog.getByRole('button', { name: 'Place order' })).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('.ui-toast-title', { hasText: 'Order accepted' })).toBeVisible()
  await expect(page.getByRole('tab', { name: /^Open orders 1$/ })).toBeVisible()
  // 撤单：从提交按钮之后一路 Tab 到该行的撤单按钮，回车
  const cancel = page.getByRole('row', { name: /2500\.0000/ }).getByRole('button', { name: 'Cancel' })
  await tabTo(page, cancel, 60)
  await page.keyboard.press('Enter')
  await expect(page.locator('.ui-toast-title', { hasText: 'Cancel request accepted' })).toBeVisible()
  await expect(page.getByRole('tab', { name: /^Open orders 0$/ })).toBeVisible()
  expect(problems).toEqual([])
})

// 规划 7.4：这个拓扑（单进程 matchd）没有账户读口与账本——对应区块显示「本环境未开启」，不显示成报错，也不影响同页其他区块。
test('没有账户读口与账本的拓扑：区块按「本环境未开启」降级，同页其他区块照常', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'degrade')
  await page.goto(`/login?next=${encodeURIComponent('/trade/BTC_USDT')}`)
  await page.getByLabel('Username').fill(a.username)
  await page.getByLabel('Password').fill(PASSWORD)
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(connStatus(page)).toHaveText('Connected')
  // 交易页：风险条保留版面、数值是「—」并说明；仓位页签是「未开启」；下单区与当前委托照常
  await expect(page.getByText('Account data is not enabled in this environment, so it cannot be shown.')).toBeVisible()
  await page.getByRole('tab', { name: 'Positions' }).click()
  await expect(page.getByTestId('state-unavailable')).toBeVisible()
  await expect(page.getByLabel('Price (USDT)', { exact: true })).toBeVisible()
  await expect(page.getByRole('alert')).toHaveCount(0)
  // 资产页与账本页：未开启；历史委托、历史成交是真数据页
  await page.getByRole('link', { name: 'Assets' }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Assets' })).toBeVisible()
  await expect(page.getByTestId('state-unavailable')).toBeVisible()
  await page.goto('/history/ledger')
  await expect(page.getByRole('heading', { level: 1, name: 'Ledger' })).toBeVisible()
  await expect(page.getByTestId('state-unavailable')).toBeVisible()
  for (const [path, title] of [['/history/orders', 'Order history'], ['/history/fills', 'Trade history']] as const) {
    await page.goto(path)
    await expect(page.getByRole('heading', { level: 1, name: title })).toBeVisible()
    await expect(page.getByTestId('state-unavailable')).toHaveCount(0)
  }
  expect(problems).toEqual([])
})

// 5.1：行情页点合约行进交易页；5.2：点盘口价格带入下单区的价格框（盘口要有档位：先挂一张不会成交的单）。
test('行情页点合约进交易页；点盘口价格带入价格框', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'pick')
  await page.goto('/markets')
  await page.getByRole('link', { name: 'Open the ETH/USDT trade page' }).click()
  await expect(page).toHaveURL(/\/trade\/ETH_USDT$/)
  const placed = await request.post('/api/v1/orders', {
    headers: { Authorization: `Bearer ${a.token}` },
    data: { client_order_id: `pick_${a.username}`, symbol: 'ETH_USDT', side: 'SIDE_SELL', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: '3500.0000', qty: '0.100000' },
  })
  expect(placed.status()).toBe(202)
  const ack = await placed.json() as { exch_order_id: string }
  // 登录后下单区才可用
  await page.goto(`/login?next=${encodeURIComponent('/trade/ETH_USDT')}`)
  await page.getByLabel('Username').fill(a.username)
  await page.getByLabel('Password').fill(PASSWORD)
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(connStatus(page)).toHaveText('Connected')
  const ask = page.locator('section.book .book-row.ask', { hasText: '3500.0000' })
  await expect(ask).toHaveCount(1)
  await ask.click()
  await expect(page.getByLabel('Price (USDT)', { exact: true })).toHaveValue('3500.0000')
  const cancel = await request.delete(`/api/v1/order?order_id=${ack.exch_order_id}`, { headers: { Authorization: `Bearer ${a.token}` } })
  expect(cancel.status()).toBe(202)
  await expect(ask).toHaveCount(0)
  expect(problems).toEqual([])
})

// 下单区的杠杆设置：单进程后端没有这些能力，控件按 7.4 禁用并说明；打开模拟层（?mock-account=1&mock-trade=1，开发服务器专用）才能看到完整效果。
test('杠杆设置：真后端上控件禁用并说明', async ({ page, request, problems }) => {
  const a = await newAccount(request, 'levoff')
  await page.goto(`/login?next=${encodeURIComponent('/trade/BTC_USDT')}`)
  await page.getByLabel('Username').fill(a.username)
  await page.getByLabel('Password').fill(PASSWORD)
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(connStatus(page)).toHaveText('Connected')
  const chip = page.getByRole('button', { name: /^Leverage\s*—$/ })
  await expect(chip).toBeVisible()
  await expect(chip).toHaveAccessibleDescription('Leverage settings are not available in this environment.')
  await expect(chip).toHaveAttribute('aria-disabled', 'true')
  await chip.click({ force: true }) // aria-disabled：Playwright 把它当成不可点，强制点一下证明什么也不会打开
  await expect(page.getByRole('dialog')).toHaveCount(0)
  expect(problems).toEqual([])
})

test('杠杆设置：模拟层里改杠杆真的生效，预估保证金、风险条、仓位随之变', async ({ page, problems }) => {
  await page.goto(`/login?mock-account=1&mock-trade=1&next=${encodeURIComponent('/trade/BTC_USDT')}`)
  await page.getByLabel('Username').fill('demo')
  await page.getByLabel('Password').fill('password1')
  await page.getByRole('button', { name: 'Log in' }).click()
  await expect(connStatus(page)).toHaveText('Connected')
  const chip = page.getByRole('button', { name: 'Adjust leverage and margin mode' })
  await expect(chip).toContainText('Cross')
  await expect(chip).toContainText('10x')
  await page.getByLabel('Price (USDT)', { exact: true }).fill('64000.00')
  await page.getByLabel('Quantity', { exact: true }).fill('0.1')
  const margin = page.getByText('Nominal margin reference', { exact: true }).locator('xpath=following-sibling::dd[1]')
  await expect(margin).toContainText('640.00') // 6,400 ÷ 10
  await expect(page.getByText(/fees, mark price, positions, and open orders/)).toBeVisible()
  await expect(page.getByTestId('risk-slot')).toContainText('3,255.00') // 已用保证金：32,550 ÷ 10
  await chip.click()
  const dialog = page.getByRole('dialog')
  await dialog.getByRole('button', { name: '20x', exact: true }).click()
  await dialog.getByRole('button', { name: 'Apply' }).click()
  await expect(dialog).toHaveCount(0)
  await expect(chip).toContainText('20x')
  await expect(margin).toContainText('320.00') // 6,400 ÷ 20
  await expect(page.getByTestId('risk-slot')).toContainText('1,627.50') // 32,550 ÷ 20
  // 挂一张单之后改杠杆被拒（6004），界面照常显示服务端状态，杠杆不变
  await page.getByRole('button', { name: /^Buy BTC$/ }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: 'Place order' }).click()
  await expect(page.getByRole('tab', { name: /^Open orders 1$/ })).toBeVisible()
  await chip.click()
  await dialog.getByRole('button', { name: '5x', exact: true }).click()
  await dialog.getByRole('button', { name: 'Apply' }).click()
  await expect(dialog.getByRole('alert')).toBeVisible()
  await dialog.getByRole('button', { name: 'Cancel' }).click()
  await expect(chip).toContainText('20x')
  expect(problems).toEqual([])
})
