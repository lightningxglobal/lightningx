import { expect, test, type Page } from '@playwright/test'

async function login(page: Page, scenario = 'normal', role = 'risk-reader') {
  await page.goto(`/analytics?scenario=${scenario}`)
  await page.getByTestId('name-input').locator('input').fill(`mock:${role}`)
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('app-shell')).toBeVisible()
}

test('opens the read-only page with the health member, UTC and exact counts', async ({ page }) => {
  await login(page)
  await expect(page.getByTestId('nav-readonly-analytics')).toBeVisible()
  await expect(page.getByTestId('analytics-summary')).toContainText('analyticsd-mock')
  await expect(page.getByTestId('analytics-summary')).toContainText('2026-12-12 06:01:00 UTC')
  await expect(page.getByTestId('analytics-state-1')).toContainText('正常')
  await expect(page.getByTestId('analytics-lag-seconds-1')).toHaveText('0 秒')
  await expect(page.getByTestId('analytics-tables').locator('dd')).toHaveCount(6)
  await expect(page.getByTestId('analytics-page').getByRole('button')).toHaveCount(1)
  await page.getByTestId('analytics-refresh').click()
  await expect(page.getByTestId('analytics-summary')).toContainText('analyticsd-mock')
})

test('keeps the rebuild coordinates readable on a narrow screen', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await login(page, 'analytics-rebuilding')
  const rebuilding = page.getByTestId('analytics-rebuild-1')
  await expect(rebuilding).toContainText('500 / 1000')
  await expect(rebuilding).toContainText('2 → 3')
  expect(await rebuilding.evaluate((element) => {
    const rect = element.getBoundingClientRect()
    return rect.left >= 0 && rect.right <= window.innerWidth && element.scrollWidth <= element.clientWidth
  })).toBe(true)
})

for (const [scenario, locator, message] of [
  ['analytics-lagging', 'analytics-catching-up-1', '正在追赶账本'],
  ['analytics-gap', 'analytics-reason-ledger_gap', '风险组已停止推进'],
  ['analytics-source-down', 'analytics-state-2', '不可用'],
  ['analytics-awaiting', 'analytics-registration', '等待成员续报'],
  ['analytics-lost', 'analytics-registration', '注册租约已过期'],
  ['analytics-unregistered', 'analytics-reason-unregistered', '分析服务尚未注册'],
  ['analytics-upstream-401', 'analytics-reason-unauthorized', '分析服务拒绝健康凭据'],
  ['analytics-upstream-403', 'analytics-reason-unauthorized', '分析服务拒绝健康凭据'],
  ['analytics-timeout', 'analytics-reason-timeout', '状态检查超时'],
  ['analytics-unreachable', 'analytics-reason-unreachable', '无法连接分析服务'],
  ['analytics-upstream-404', 'analytics-reason-not_supported', '分析服务暂未提供状态接口'],
  ['analytics-old-backend', 'analytics-error', '当前管理后台版本暂未提供此页面'],
] as const) {
  test(`shows the distinct ${scenario} state`, async ({ page }) => {
    await login(page, scenario)
    await expect(page.getByTestId(locator)).toContainText(message)
    if (scenario === 'analytics-timeout' || scenario === 'analytics-unreachable') {
      await expect(page.getByTestId('analytics-started-at')).toHaveText('—')
      await expect(page.getByTestId('analytics-tables').locator('dd')).toHaveText(Array<string>(6).fill('—'))
    }
  })
}

test('denies deep links and hides the entry when risk view is absent', async ({ page }) => {
  await login(page, 'normal', 'resumer')
  await expect(page).toHaveURL(/\/forbidden\?/)
  await expect(page.getByTestId('side-nav').locator('a[href="/analytics"]')).toHaveCount(0)
})
