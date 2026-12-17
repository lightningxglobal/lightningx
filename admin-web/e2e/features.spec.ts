import { expect, test, type Page } from '@playwright/test'
import { mkdirSync } from 'node:fs'
import { join } from 'node:path'

// 功能档位显隐（docs/specs/admin-iam.md §3／§8）：mock 令牌按角色出 whoami.features。
async function login(page: Page, token: string) {
  await page.goto('/login')
  await page.getByTestId('name-input').locator('input').fill(token)
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('side-nav')).toBeVisible()
}

// 截图只在设置了 SHOT_DIR 时落盘（人工取证用，不是断言）。
async function shot(page: Page, name: string) {
  const dir = process.env['SHOT_DIR']
  if (!dir) return
  mkdirSync(dir, { recursive: true })
  await page.screenshot({ path: join(dir, name) })
}

test('emergency-stopper：交易控制可写、待办可写，其余写页已隐藏', async ({ page }) => {
  await login(page, 'mock:emergency-stopper')
  const nav = page.getByTestId('side-nav')
  await expect(nav.locator('a[href="/trading"]')).toBeVisible()
  await expect(page.getByTestId('nav-readonly-tradingControl')).toHaveCount(0)
  await expect(nav.locator('a[href="/funds"]')).toHaveCount(0)
  await expect(nav.locator('a[href="/risk"]')).toHaveCount(0)
  await expect(nav.getByText('当前角色不可用')).toHaveCount(0)
  await shot(page, 'feat-emergency-stopper-nav.png')
  await nav.locator('a[href="/trading"]').click()
  await expect(page.getByTestId('open-haltAll')).toBeVisible()
  await expect(page.getByTestId('open-resumeAll')).toHaveCount(0)
  await expect(page.getByTestId('noaccess-resume')).toContainText('入口已隐藏')
  // 深链接到已隐藏的页面：进 forbidden 并说明
  // 令牌只在内存，整页跳转会退出登录；用 history 模拟深链接（路由器监听 popstate）。
  await page.evaluate(() => {
    history.pushState({}, '', '/funds')
    dispatchEvent(new PopStateEvent('popstate'))
  })
  await expect(page.getByTestId('forbidden-page')).toContainText('当前角色已隐藏该功能')
})

test('risk-reader：风险页只读（标记＋提示条，无写入口），写页已隐藏', async ({ page }) => {
  await login(page, 'mock:risk-reader')
  await expect(page.getByTestId('nav-readonly-riskFund')).toContainText('只读')
  await expect(page.getByTestId('side-nav').locator('a[href="/trading"]')).toHaveCount(0)
  await expect(page.getByTestId('nav-disabled-tradingControl')).toHaveCount(0)
  await shot(page, 'feat-risk-reader-nav.png')
  await page.getByTestId('side-nav').locator('a[href="/risk"]').click()
  await expect(page.getByTestId('read-only-notice')).toContainText('当前角色对本功能只有只读权限，写操作已隐藏')
  await expect(page.getByTestId('risk-page')).toBeVisible() // 真实只读页（不再是占位页的档位演示）
  await expect(page.getByTestId('write-demo-risk.view')).toHaveCount(0)
})

test('resumer：恢复交易可写、停止交易已隐藏；待办可写', async ({ page }) => {
  await login(page, 'mock:resumer')
  await page.getByTestId('side-nav').locator('a[href="/trading"]').click()
  await expect(page.getByTestId('open-resumeAll')).toBeVisible()
  await expect(page.getByTestId('open-haltAll')).toHaveCount(0)
  await expect(page.getByTestId('noaccess-halt')).toContainText('入口已隐藏')
  await page.getByTestId('side-nav').locator('a[href="/pending"]').click()
  await expect(page.getByTestId('pending-page')).toBeVisible()
  await expect(page.getByTestId('read-only-notice')).toHaveCount(0)
})
