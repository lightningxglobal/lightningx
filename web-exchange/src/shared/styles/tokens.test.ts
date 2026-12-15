import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

// 两套主题的对比度由机器量（规划 6.4）：正文与数据 ≥ 4.5:1，次要说明 ≥ 3:1。
// 直接读 tokens.css，所以改色值而不过关会在这里红。
const css = readFileSync('src/shared/styles/tokens.css', 'utf8').replace(/\/\*[\s\S]*?\*\//g, '')

function block(selector: string): Record<string, string> {
  const vars: Record<string, string> = {}
  for (const m of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const selectors = (m[1] ?? '').split(',').map((s) => s.trim())
    if (!selectors.includes(selector)) continue
    for (const d of (m[2] ?? '').matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/g)) vars[d[1] as string] = (d[2] as string).trim()
  }
  return vars
}

function themeVars(theme: 'dark' | 'light', upDown: 'green-up' | 'red-up'): (name: string) => string {
  const vars = { ...block(':root'), ...block(`:root[data-theme='${theme}']`), ...(upDown === 'red-up' ? block(":root[data-updown='red-up']") : {}) }
  const resolve = (name: string): string => {
    const v = vars[name]
    if (v === undefined) throw new Error(`token ${name} is not defined for ${theme}`)
    const ref = /^var\((--[a-z0-9-]+)\)$/.exec(v)
    return ref ? resolve(ref[1] as string) : v
  }
  return resolve
}

const HEX = '0123456789abcdef'

function luminance(hex: string): number {
  if (!/^#[0-9a-f]{6}$/.test(hex)) throw new Error(`not a 6-digit hex colour: ${hex}`)
  const channel = (i: number) => {
    // 颜色分量不是价量，但全站的 eslint 守卫不许用 parseInt：查表
    const v = (HEX.indexOf(hex.charAt(i)) * 16 + HEX.indexOf(hex.charAt(i + 1))) / 255
    return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4
  }
  return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
}

function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number]
  return (hi + 0.05) / (lo + 0.05)
}

const SURFACES = ['--bg-0', '--bg-1', '--bg-2'] // 页面、面板、输入框与表头：文字与数据都可能落在上面
const BODY = ['--text-1', '--text-2', '--up', '--down', '--buy', '--sell', '--accent', '--warn', '--danger']
const FILLS: [string, string][] = [['--up-fill', '--on-up'], ['--down-fill', '--on-down'], ['--buy-fill', '--on-buy'], ['--sell-fill', '--on-sell'], ['--accent-fill', '--on-accent'], ['--warn-fill', '--on-warn'], ['--danger-fill', '--on-danger']]

describe.each(['dark', 'light'] as const)('contrast in the %s theme', (theme) => {
  describe.each(['green-up', 'red-up'] as const)('with %s', (upDown) => {
    const v = themeVars(theme, upDown)
    it.each(BODY.flatMap((fg) => SURFACES.map((bg) => [fg, bg] as const)))('%s on %s is at least 4.5:1', (fg, bg) => {
      expect(contrast(v(fg), v(bg))).toBeGreaterThanOrEqual(4.5)
    })
    it.each(SURFACES)('secondary text (--text-3) on %s is at least 3:1', (bg) => {
      expect(contrast(v('--text-3'), v(bg))).toBeGreaterThanOrEqual(3)
    })
    it.each(['--text-1', '--text-2'])('%s on the hover surface (--bg-3) is at least 4.5:1', (fg) => {
      expect(contrast(v(fg), v('--bg-3'))).toBeGreaterThanOrEqual(4.5)
    })
    it.each(FILLS)('button text %s → %s is at least 4.5:1', (fill, on) => {
      expect(contrast(v(on), v(fill))).toBeGreaterThanOrEqual(4.5)
    })
  })
})

describe('the three independent colour groups (plan 6.4)', () => {
  it.each(['dark', 'light'] as const)('%s: switching to red-up swaps up/down and buy/sell together, and leaves danger, warn and accent alone', (theme) => {
    const green = themeVars(theme, 'green-up')
    const red = themeVars(theme, 'red-up')
    expect(red('--up')).toBe(green('--down'))
    expect(red('--down')).toBe(green('--up'))
    expect(red('--buy')).toBe(red('--up')) // 买入始终与「涨」同色
    expect(red('--sell')).toBe(red('--down'))
    expect(red('--buy-fill')).toBe(green('--sell-fill'))
    for (const fixed of ['--danger', '--danger-fill', '--warn', '--accent']) expect(red(fixed)).toBe(green(fixed))
  })
  it('danger is its own variable, not an alias of down or sell', () => {
    for (const sel of [':root', ":root[data-theme='dark']", ":root[data-theme='light']"]) {
      const b = block(sel)
      for (const name of ['--danger', '--danger-fill']) if (b[name] !== undefined) expect(b[name]).toMatch(/^#/)
    }
  })
})
