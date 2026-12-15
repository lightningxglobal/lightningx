import { test, expect } from '@playwright/test'

test('Rust routes load in Edge without reference endpoints or simulated data', async ({ page }) => {
  const errors: string[] = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('request', (r) => {
    if (new URL(r.url()).pathname.startsWith('/api/v1/')) errors.push(r.url())
  })
  for (const path of ['/', '/markets', '/trade/BTC_USDT', '/login', '/register']) {
    await page.goto(path)
    await expect(page.locator('.app-brand')).toHaveText('LightningX')
    await expect(page.getByTestId('mock-bar')).toHaveCount(0)
    if (path.startsWith('/trade/')) await expect(page.getByTestId('trade-layout')).toBeVisible()
  }
  expect(errors).toEqual([])
})
