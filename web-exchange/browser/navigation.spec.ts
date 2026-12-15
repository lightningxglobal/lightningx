import { test, expect } from '@playwright/test'

test('LightningX shell and product routes in the development preview', async ({ page }) => {
  const errors: string[] = []
  page.on('pageerror', e => errors.push(e.message))
  for (const path of ['/', '/markets', '/trade/BTC_USDT', '/login', '/register']) {
    await page.goto(path + '?mock-market=1')
    await expect(page.locator('.app-brand')).toHaveText('LightningX')
    await expect(page.locator('.app-main')).not.toBeEmpty()
    await expect(page).toHaveURL(new RegExp(path + '\\?mock-market=1$'))
    await expect(page.getByTestId('mock-bar')).toBeVisible()
    if (path === '/trade/BTC_USDT') {
      await expect(page).toHaveTitle(/BTC\/USDT/)
      await expect(page.getByTestId('trade-layout')).toBeVisible()
      await expect(page.locator('.trade-chart canvas').first()).toBeVisible()
      await expect(page.locator('.trade-book')).toContainText(/\d/)
    }
  }
  expect(errors).toEqual([])
})
