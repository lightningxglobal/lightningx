import { expect, test } from '@playwright/test'

// e2e 产物由 ADMIN_TEST_FIXTURES=playwright 构建（见 playwright.config.ts），令牌约定见 src/api/mock/fixtures.ts。
test('登录（mock）→ 总览占位 → 退出', async ({ page }) => {
  await page.goto('/')
  await expect(page).toHaveURL(/\/login\?next=(%2F|\/)$/)
  await expect(page.getByTestId('login-page')).toBeVisible()
  await expect(page).toHaveTitle('管理后台')

  await page.getByTestId('name-input').locator('input').fill('mock:emergency-stopper')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()

  await expect(page.getByTestId('overview-page')).toBeVisible()
  await expect(page.getByTestId('side-nav')).toBeVisible()
  await expect(page.getByTestId('global-status')).toContainText('风控组 2/2 就绪')
  // 令牌不进 URL 与浏览器存储
  expect(page.url()).not.toContain('mock:')
  const stored = await page.evaluate(() => JSON.stringify([{ ...localStorage }, { ...sessionStorage }, document.cookie]))
  expect(stored).not.toContain('mock:emergency')

  await page.getByTestId('operator-menu-button').click()
  await page.getByTestId('logout').click()
  await expect(page.getByTestId('login-page')).toBeVisible()
  await expect(page).toHaveURL(/\/login$/)
})

test('认证失败与后台不可达是两种具名提示', async ({ page }) => {
  await page.goto('/login')
  await page.getByTestId('name-input').locator('input').fill('mock:2013')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('error-auth-failed')).toBeVisible()
  await page.getByTestId('name-input').locator('input').fill('mock:down')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('error-unreachable')).toBeVisible()
  await expect(page.getByTestId('error-auth-failed')).toHaveCount(0)
})
