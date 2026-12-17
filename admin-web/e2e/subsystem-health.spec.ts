import { expect, test, type Page } from '@playwright/test'

// 子系统健康（mock 构建）：各状态、多成员表、只读项没有按钮；总览矩阵与状态条。
async function login(page: Page, path = '/') {
  await page.goto(path)
  await page.getByTestId('name-input').locator('input').fill('mock:super-admin')
  await page.getByTestId('password-input').locator('input').fill('demo-password')
  await page.getByTestId('submit').click()
  await expect(page.getByTestId('side-nav')).toBeVisible()
}

test('子系统页：各健康状态、probe_error 具名、多成员表、只读项没有暂停／继续', async ({ page }) => {
  await login(page, '/subsystems')
  await expect(page.getByTestId('health-gatewayd')).toContainText('正常')
  await expect(page.getByTestId('health-checked-gatewayd').locator('time')).toHaveText(/\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} UTC/)
  await expect(page.getByTestId('health-last-fetch')).toContainText('UTC')
  await expect(page.getByTestId('health-pubgatewayd')).toContainText('降级')
  await expect(page.getByTestId('health-reasons-pubgatewayd')).toContainText('redis 中继落后 3 秒')
  await expect(page.getByTestId('health-probe-error-mdsd')).toHaveText('暂不支持健康读口')
  await expect(page.getByTestId('health-probe-error-accountd')).toHaveText('超时')
  await expect(page.getByTestId('health-members-matcherd').locator('tbody tr')).toHaveCount(2)
  await expect(page.getByTestId('health-members-matcherd')).toContainText('不合计')
  await expect(page.getByTestId('ctl-readonly-matcherd')).toContainText('只读（复制状态，控制需走定序）')
  await expect(page.getByTestId('ctl-readonly-riskd')).toBeVisible()
  await expect(page.locator('[data-testid="ctl-pause-matcherd"], [data-testid="ctl-resume-matcherd"], [data-testid="ctl-pause-riskd"], [data-testid="ctl-resume-riskd"]')).toHaveCount(0)
  await expect(page.getByTestId('ctl-pause-gatewayd')).toBeVisible()
})

test('总览：健康矩阵列出已配置子系统，状态条给出降级数', async ({ page }) => {
  await login(page)
  await expect(page.getByTestId('health-row-gatewayd')).toContainText('正常')
  await expect(page.getByTestId('health-row-gatewayd').locator('time')).toContainText('UTC')
  await expect(page.getByTestId('health-last-fetch')).toContainText('UTC')
  await expect(page.getByTestId('health-row-matcherd')).toContainText('2 个成员')
  await expect(page.getByTestId('health-row-pubgatewayd')).toContainText('降级')
  await expect(page.getByTestId('site-matrix')).toContainText('East')
  await expect(page.getByTestId('global-status')).toContainText('2 个子系统降级')
})

for (const [locale, width, message] of [
  ['zh-CN', 1440, '本部署未配置该服务的健康探测或进程控制'],
  ['en', 390, 'This deployment has no health probe or process control configured for this service'],
] as const) {
  test(`service configuration fits the ${locale} view at ${width}px`, async ({ page }, testInfo) => {
    await page.addInitScript(value => localStorage.setItem('admin-web.locale', value), locale)
    await login(page, '/subsystems')
    await page.setViewportSize({ width, height: 850 })
    const card = page.getByTestId('sub-card-relay')
    await expect(card).toContainText(message)
    await expect(page.getByTestId('health-gatewayd')).toBeVisible()
    await card.scrollIntoViewIfNeeded()
    expect(await card.evaluate(el => {
      const rect = el.getBoundingClientRect()
      return rect.left >= 0 && rect.right <= window.innerWidth && el.scrollWidth <= el.clientWidth
    })).toBe(true)
    await page.screenshot({ path: testInfo.outputPath('service-configuration.png') })
  })
}
