import { existsSync } from 'node:fs'
import { expect, test } from './helpers'

// 视觉回归（规划第 8 节「基座」）：只比组件样例页——全部基础件与四个版式模板，两套主题。
// 交易页与其余页面的内容是活的，不做自动比对（由收尾走查人工对照）。
//
// 基准图是**用户在设计确认点确认过的那一版**：确认之后跑一次 `npm run e2e:baseline` 生成并提交
// （e2e/visual.spec.ts-snapshots/）。在那之前没有基准，比对这一步跳过并说明原因——不是自动通过；
// 页面能打开、每个区块都在、console 零错误这三样不依赖基准，现在就查。
const SECTIONS = ['tokens', 'buttons', 'inputs', 'tabs', 'numbers', 'notices', 'states', 'overlays', 'templates']

for (const theme of ['dark', 'light'] as const) {
  test(`component samples, ${theme} theme`, async ({ page, problems }, testInfo) => {
    await page.addInitScript((t) => {
      localStorage.setItem('matching.pref.theme', JSON.stringify(t))
      localStorage.setItem('matching.pref.language', JSON.stringify('en'))
      localStorage.setItem('matching.pref.upDown', JSON.stringify('green-up'))
    }, theme)
    await page.goto('/dev/components')
    const samples = page.getByTestId('component-samples')
    await expect(samples).toBeVisible()
    for (const id of SECTIONS) await expect(page.getByTestId(`sample-${id}`)).toBeVisible()
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    // 页面在外壳内部滚动：把视口拉到内容那么高，整页一张图
    const height = await page.evaluate(() => (document.querySelector('.app-main')?.scrollHeight ?? 0) + (document.querySelector('.app-topbar')?.clientHeight ?? 0))
    await page.setViewportSize({ width: 1440, height: Math.ceil(height) + 1 })
    expect(problems, 'console 不该有错误').toEqual([])

    const name = `samples-${theme}.png`
    // 生成基准图时（--update-snapshots）不能跳过，否则永远生成不出来；平时没有基准就跳过并说明
    test.skip(!existsSync(testInfo.snapshotPath(name)) && ['none', 'missing'].includes(testInfo.config.updateSnapshots), `还没有用户确认过的基准图 ${name}：确认外观后跑 npm run e2e:baseline 生成并提交`)
    await expect(page).toHaveScreenshot(name, { animations: 'disabled', caret: 'hide', maxDiffPixelRatio: 0.001 })
  })
}
