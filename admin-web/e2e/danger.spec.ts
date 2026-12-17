import { expect, test, type Page } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'

// 危险操作骨架与交易控制页（docs/specs/admin-web.md §7）。?scenario=<name> 只在 mock 构建里生效。
async function login(page: Page, token: string, scenario?: string) {
  await page.goto(scenario ? `/?scenario=${scenario}` : '/')
  await page.getByTestId('name-input').locator('input').fill(token)
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('side-nav')).toBeVisible()
}
async function toControl(page: Page) {
  await page.getByTestId('side-nav').locator('a[href="/trading"]').click()
  await expect(page.getByTestId('trading-control-page')).toBeVisible()
  await expect(page.getByTestId('status-group-1')).toBeVisible()
}
async function fillHalt(page: Page, word: string) {
  await page.getByTestId('field-ref').locator('input').fill('INC-42')
  await page.getByTestId('field-reason').locator('textarea').fill('交易所对手方异常，先停新委托再核对')
  await page.getByTestId('danger-confirm-input').locator('input').fill(word)
}

// 截图只在设置了 SHOT_DIR 时落盘（人工取证用，不是断言）。
async function shot(page: Page, name: string) {
  const dir = process.env['SHOT_DIR']
  if (!dir) return
  mkdirSync(dir, { recursive: true })
  await page.screenshot({ path: join(dir, name) })
}

test('emergency-stopper：暂停全平台——输错确认词不能提交，输对提交，全部确认', async ({ page }) => {
  await login(page, 'mock:emergency-stopper')
  await toControl(page)
  await expect(page.getByTestId('open-resumeAll')).toHaveCount(0) // 只有停止类入口
  await shot(page, 'step8-control.png')
  await page.getByTestId('open-haltAll').click()
  const dialog = page.getByTestId('danger-dialog')
  await expect(dialog).toBeVisible()
  await expect(page.getByTestId('danger-impact')).toContainText('用户的任何指令都不通过')
  await expect(page.getByTestId('danger-submit')).toBeDisabled()
  await fillHalt(page, 'HALT-AL')
  await expect(page.getByTestId('danger-submit')).toBeDisabled()
  await page.getByTestId('danger-confirm-input').locator('input').fill('HALT-ALL')
  await expect(page.getByTestId('danger-submit')).toBeEnabled()
  await expect(page.getByTestId('danger-request')).toContainText('"confirm": "HALT-ALL"')
  await page.emulateMedia({ colorScheme: 'dark' })
  if (process.env['SHOT_DIR']) {
    await page.locator('[role="dialog"]').evaluate((e) => {
      e.scrollTop = 0
    })
    await page.waitForTimeout(400) // 等弹出动画结束再截图
  }
  await shot(page, 'step8-dialog-dark.png')
  await page.emulateMedia({ colorScheme: 'light' })
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('outcome-headline')).toContainText('全部确认')
  await expect(page.getByTestId('outcome-1')).toContainText('已生效')
  await page.keyboard.press('Escape')
  await expect(dialog).toHaveCount(0)
})

test('?scenario=write-partial：部分生效，不写全部确认；刷新结果仍在未决请求里', async ({ page }) => {
  await login(page, 'mock:emergency-stopper', 'write-partial')
  await toControl(page)
  await page.getByTestId('open-haltAll').click()
  await fillHalt(page, 'HALT-ALL')
  await page.getByTestId('danger-submit').click()
  const alert = page.getByTestId('partial-alert')
  await expect(alert).toContainText('部分生效，后台仍在重发')
  await expect(alert).toHaveAttribute('role', 'alert')
  await expect(page.getByTestId('danger-result')).not.toContainText('全部确认')
  await expect(page.getByTestId('unresolved-count')).toContainText('有 1 条未决请求')
  await shot(page, 'step8-outcome.png')
})

test('?scenario=write-audit-degraded：halt 仍放行，页头红色横幅', async ({ page }) => {
  await login(page, 'mock:emergency-stopper', 'write-audit-degraded')
  await toControl(page)
  await page.getByTestId('open-haltAll').click()
  await fillHalt(page, 'HALT-ALL')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('outcome-headline')).toContainText('全部确认')
  await expect(page.getByTestId('control-audit-banner')).toContainText('只有 trading.halt 仍然放行')
})

test('?scenario=write-unreachable-all：待生效，后台重发中；不写未发出', async ({ page }) => {
  await login(page, 'mock:emergency-stopper', 'write-unreachable-all')
  await toControl(page)
  await page.getByTestId('open-haltAll').click()
  await fillHalt(page, 'HALT-ALL')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('danger-result')).toContainText('待生效，后台重发中')
  await expect(page.getByTestId('danger-result')).not.toContainText('未发出')
})

test('结果未知后刷新页面：待办顶部提示未决请求 → 同键重放 → 成功', async ({ page }) => {
  await login(page, 'mock:emergency-stopper', 'write-down')
  await toControl(page)
  await page.getByTestId('open-haltAll').click()
  await fillHalt(page, 'HALT-ALL')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('result-unreachable')).toContainText('结果未知')
  await expect(page.getByTestId('danger-submit')).toHaveCount(0) // 不能开新表单重提
  // 刷新页面（后台已恢复）：令牌在内存里，必须重新登录；未决请求在 sessionStorage 里
  await page.goto('/?scenario=normal')
  expect(await page.evaluate(() => Object.values(sessionStorage).join('|'))).not.toContain('mock:emergency-stopper')
  await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('side-nav')).toBeVisible()
  await page.getByTestId('side-nav').locator('a[href="/pending"]').click()
  await expect(page.getByTestId('unresolved-count')).toHaveText('有 1 条未决请求，是否重放核对？')
  await page.locator('[data-testid^="unresolved-replay-"]').click()
  await expect(page.getByTestId('unresolved-banner')).toHaveCount(0)
})

test('risk-reader：交易控制没有任何档位，进 forbidden', async ({ page }) => {
  await login(page, 'mock:risk-reader')
  await expect(page.getByTestId('side-nav').locator('a[href="/trading"]')).toHaveCount(0)
  await expect(page.getByTestId('nav-disabled-tradingControl')).toHaveCount(0)
  await page.evaluate(() => {
    history.pushState({}, '', '/trading')
    dispatchEvent(new PopStateEvent('popstate'))
  })
  await expect(page.getByTestId('forbidden-page')).toContainText('当前角色已隐藏该功能')
})

test('提交进行中（响应挂起）刷新页面：未决记录在，待办顶部提示，重放核对成功', async ({ page }) => {
  await login(page, 'mock:emergency-stopper', 'write-timeout') // 写请求挂起 5 秒后才按不可达返回
  await toControl(page)
  await page.getByTestId('open-haltAll').click()
  await fillHalt(page, 'HALT-ALL')
  await page.getByTestId('danger-submit').click()
  await expect(page.getByTestId('danger-submit')).toBeDisabled() // 提交中
  // 请求还挂着就刷新页面
  await page.goto('/?scenario=normal')
  await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('side-nav')).toBeVisible()
  await page.getByTestId('side-nav').locator('a[href="/trading"]').click()
  await expect(page.getByTestId('unresolved-count')).toHaveText('有 1 条未决请求，是否重放核对？')
  // 同一目标不能换新键重提
  await page.getByTestId('open-haltAll').click()
  await expect(page.getByTestId('danger-blocked')).toBeVisible()
  await expect(page.getByTestId('danger-submit')).toHaveCount(0)
  await page.getByTestId('danger-replay').click()
  await expect(page.getByTestId('outcome-headline')).toContainText('全部确认')
  await expect(page.getByTestId('unresolved-banner')).toHaveCount(0)
})

test('窄屏 390：对话框底栏粘在底部，提交按钮不用滚动就在视口内', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/')
  await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('overview-page')).toBeVisible() // 窄屏侧栏是抽屉，不以它为登录完成的标志
  await page.evaluate(() => {
    history.pushState({}, '', '/trading')
    dispatchEvent(new PopStateEvent('popstate'))
  })
  await expect(page.getByTestId('status-group-1')).toBeVisible()
  await page.getByTestId('open-haltAll').click()
  const btn = page.getByTestId('danger-submit')
  await expect(btn).toBeVisible()
  const box = await btn.boundingBox()
  expect(box).not.toBeNull()
  expect(box!.y).toBeGreaterThanOrEqual(0)
  expect(box!.y + box!.height).toBeLessThanOrEqual(844)
  expect(box!.x + box!.width).toBeLessThanOrEqual(390)
})
