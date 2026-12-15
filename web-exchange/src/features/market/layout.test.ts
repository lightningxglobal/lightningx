// 版面规则的守卫（样式表在 jsdom 里不会真的排版，所以读样式表文本钉住规则；真排版由截图与 e2e 看）：
// 平板（768–1279）与手机上 K 线周期按钮不小于 44 像素、行情条的说明图标不浮在数据上、交易页撑满视口不留空白。
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

const market = readFileSync('src/features/market/market.css', 'utf8')
const app = readFileSync('src/app/app.css', 'utf8')

/** 取 `@media (max-width: <w>px) { ... }` 块（块内不含更深的花括号嵌套之外的东西）。 */
function media(css: string, width: number): string[] {
  const out: string[] = []
  const re = new RegExp(`@media \\(max-width: ${width}px\\) \\{`, 'g')
  for (let m = re.exec(css); m !== null; m = re.exec(css)) {
    let depth = 1
    let i = m.index + m[0].length
    const start = i
    while (depth > 0 && i < css.length) {
      if (css[i] === '{') depth++
      else if (css[i] === '}') depth--
      i++
    }
    out.push(css.slice(start, i - 1))
  }
  return out
}

describe('tablet and phone layout rules', () => {
  it('interval buttons are at least 44px (the touch token) wide and tall up to 1279px', () => {
    const blocks = media(market, 1279).join('\n')
    expect(blocks).toMatch(/\.chart-intervals \.ui-tab\s*\{[^}]*min-width:\s*var\(--h-touch\)[^}]*min-height:\s*var\(--h-touch\)/)
  })

  it('the ticker note icon is in the flow (static, first) up to 1279px, so it never covers the stats', () => {
    expect(market).toMatch(/\.tk-notes\s*\{[^}]*position:\s*sticky/) // 桌面：贴右
    const blocks = media(market, 1279).join('\n')
    expect(blocks).toMatch(/\.tk-notes\s*\{[^}]*position:\s*static[^}]*order:\s*-1/)
  })

  it('the trade page fills the viewport on tablets: the chart/book row takes the spare height, no blank block below', () => {
    const blocks = media(app, 1279).join('\n')
    expect(blocks).toMatch(/\.trade\s*\{[^}]*flex:\s*1 0 auto/)
    expect(blocks).toMatch(/grid-template-rows:\s*var\(--h-ticker\) minmax\(var\(--h-trade-mid\), 1fr\)/)
  })

  it('on phones the candle readout is in the flow above the chart instead of floating over the price axis', () => {
    expect(media(market, 767).join('\n')).toMatch(/\.chart-legend\s*\{[^}]*position:\s*static/)
  })
})
