import { expect, test, type Page } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'

// 合约页版面：推送状态卡按「每个端点一张紧凑卡片」排版，手机宽度（375px）与桌面都不得横向溢出，行不能被拉成一个竖条。
async function login(page: Page, token: string) {
  await page.goto('/login')
  await page.getByTestId('name-input').locator('input').fill(token)
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await page.waitForURL((u) => !u.pathname.includes('login'))
}

// 截图只在设置了 SHOT_DIR 时落盘（人工取证用，不是断言）。
async function shot(page: Page, name: string) {
  const dir = process.env['SHOT_DIR']
  if (!dir) return
  mkdirSync(dir, { recursive: true })
  await page.getByTestId('push-card').screenshot({ path: join(dir, name) })
}

async function openInstruments(page: Page) {
  await login(page, 'mock:instrument-admin')
  await page.evaluate(() => {
    history.pushState({}, '', '/instruments')
    dispatchEvent(new PopStateEvent('popstate'))
  })
  await expect(page.getByTestId('push-table')).toBeVisible()
}

// 页面、卡片、每一行的内容都不超出各自的可视宽度（scrollWidth 不大于 clientWidth）。
async function expectNoOverflow(page: Page) {
  const r = await page.evaluate(() => {
    const over = (el: Element) => el.scrollWidth - el.clientWidth
    const rows = [...document.querySelectorAll('[data-testid^="push-row-"]')]
    const vw = document.documentElement.clientWidth
    return {
      page: over(document.documentElement),
      card: over(document.querySelector('[data-testid="push-card"]') as Element),
      rows: rows.map((e) => over(e)),
      rowRight: rows.map((e) => Math.round(e.getBoundingClientRect().right) - vw),
      rowHeights: rows.map((e) => Math.round(e.getBoundingClientRect().height)),
      count: rows.length,
    }
  })
  expect(r.count).toBeGreaterThan(0)
  expect(r.page).toBeLessThanOrEqual(0)
  expect(r.card).toBeLessThanOrEqual(0)
  for (const x of r.rows) expect(x).toBeLessThanOrEqual(0)
  for (const x of r.rowRight) expect(x).toBeLessThanOrEqual(0)
  return r
}

test('375px 手机宽度：推送状态卡与合约表都没有横向溢出，端点名与「集群组」「确认记录」可见', async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 800 })
  await openInstruments(page)
  await shot(page, 'push-375.png')
  await expectNoOverflow(page)
  const row = page.getByTestId('push-row-riskd/group-1')
  // 字段名是 CSS 伪元素（data-label），不在文本里：断言标签属性存在且该格可见。
  await expect(row.locator('td[data-label="集群组"]')).toBeVisible()
  await expect(row.locator('td[data-label="确认记录"]')).toBeVisible()
  await expect(page.getByTestId('push-acks-riskd/group-1')).toBeVisible()
})

test('桌面宽度：每个端点一张紧凑卡片，行高不超过 340px（最高的是带长原因词的卡片），也没有溢出', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await openInstruments(page)
  await shot(page, 'push-1440.png')
  const r = await expectNoOverflow(page)
  for (const h of r.rowHeights) expect(h).toBeLessThanOrEqual(340)
})

// 合约目录表：手机宽度下每个合约是一张卡片，操作按钮就在屏幕内（不用横向滚动才够得着）；桌面宽度仍是表格。
async function catalogReach(page: Page) {
  return page.evaluate(() => {
    const vw = document.documentElement.clientWidth
    const tbl = document.querySelector('[data-testid="catalog-table"]') as HTMLElement
    const btns = [...document.querySelectorAll('[data-testid^="open-update-"], [data-testid^="open-delist-"], [data-testid^="open-list-"]')] as HTMLElement[]
    return {
      page: document.documentElement.scrollWidth - vw,
      tableOverflow: tbl.parentElement ? tbl.parentElement.scrollWidth - tbl.parentElement.clientWidth : 0,
      buttons: btns.length,
      outside: btns.filter((b) => b.getBoundingClientRect().right > vw + 0.5 || b.getBoundingClientRect().left < -0.5).length,
      display: getComputedStyle(tbl).display,
    }
  })
}

test('375px：合约目录是卡片，所有操作按钮都在屏幕内，页面与目录容器都没有横向溢出', async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 800 })
  await openInstruments(page)
  await expect(page.getByTestId('catalog-table')).toBeVisible()
  const r = await catalogReach(page)
  expect(r.display).toBe('block')
  expect(r.buttons).toBeGreaterThan(0)
  expect(r.outside).toBe(0)
  expect(r.page).toBeLessThanOrEqual(0)
  expect(r.tableOverflow).toBeLessThanOrEqual(0)
  const row = page.getByTestId('catalog-row-BTC_USDT')
  await expect(row.locator('td[data-label="操作"]')).toBeVisible()
})

test('桌面宽度：合约目录仍是表格', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await openInstruments(page)
  await expect(page.getByTestId('catalog-table')).toBeVisible()
  expect((await catalogReach(page)).display).toBe('table')
})

test('手机宽度：手动重发新增合约，排队后可查看撮合记录', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await openInstruments(page)
  await expect(page.getByTestId('catalog-public-BTC_USDT')).toContainText('已在表中')
  await page.getByTestId('open-matcher-resend-BTC_USDT').click()
  const dialog = page.getByRole('dialog', { name: '重发撮合新增合约命令' })
  await expect(dialog.getByTestId('matcher-resend-id').locator('input')).toBeDisabled()
  await dialog.getByTestId('field-ref').locator('input').fill('INC-42')
  await dialog.getByTestId('field-reason').locator('textarea').fill('核对撮合新增合约')
  await dialog.getByTestId('danger-confirm-input').locator('input').fill('BTC_USDT:1')
  await dialog.getByTestId('danger-submit').click()
  await expect(dialog.getByTestId('matcher-resend-queued')).toContainText('已排队')
  await expect(dialog.getByTestId('matcher-resend-queued')).toContainText('adm-')
  await dialog.getByTestId('danger-close').click()
  await page.getByTestId('open-matcher-BTC_USDT').click()
  await expect(page.getByTestId('matcher-send')).toBeVisible()
})

// 四页签表单（上币与修改风险参数共用）：手机与桌面宽度都不横向溢出，键盘切页，修改模式默认落在资金费页。
for (const width of [390, 1440]) {
  test(`${width}px：修改风险参数的四页签对话框不溢出，键盘可切页，费率页只读`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 })
    await openInstruments(page)
    await expect(page.getByTestId('catalog-table')).toBeVisible()
    await page.getByTestId('open-risk-edit-BTC_USDT').click()
    await expect(page.getByRole('tab')).toHaveCount(4)
    await expect(page.getByRole('tab', { name: '资金费' })).toHaveAttribute('aria-selected', 'true')
    await page.getByRole('tab', { name: '资金费' }).press('Home')
    await expect(page.getByRole('tab', { name: '基本与可交易参数' })).toHaveAttribute('aria-selected', 'true')
    await page.getByRole('tab', { name: '基本与可交易参数' }).press('ArrowRight')
    await expect(page.getByRole('tab', { name: '费率' })).toBeFocused()
    await expect(page.locator('[data-testid="field-risk-maker_fee_bps"] input')).toBeDisabled()
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
    expect(overflow).toBeLessThanOrEqual(0)
  })
}
