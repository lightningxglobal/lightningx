import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { BRAND, brandMarkSvg, faviconDataUri, pageTitle } from './brand'

describe('brand configuration: one place for the name, the mark and the tab icon', () => {
  it('page titles put the detail first and the site name last', () => {
    expect(pageTitle()).toBe(BRAND.name)
    expect(pageTitle('')).toBe(BRAND.name)
    expect(pageTitle('65124.50 BTC/USDT')).toBe(`65124.50 BTC/USDT · ${BRAND.name}`)
  })

  it('the favicon is the same mark, inlined (no request for /favicon.ico)', () => {
    expect(brandMarkSvg()).toContain(`fill='${BRAND.mark.background}'`)
    expect(brandMarkSvg().match(/<rect /g)).toHaveLength(1 + BRAND.mark.bars.length)
    expect(decodeURIComponent(faviconDataUri())).toBe(`data:image/svg+xml,${brandMarkSvg()}`)
  })

  it('index.html carries placeholders, not a hard-coded name or icon, and the build config fills them from here', () => {
    const html = readFileSync('index.html', 'utf8')
    expect(html).toContain('<title>%BRAND_NAME%</title>')
    expect(html).toContain('href="%BRAND_ICON%"')
    const config = readFileSync('vite.config.ts', 'utf8')
    expect(config).toContain("replaceAll('%BRAND_NAME%', BRAND.name)")
    expect(config).toContain("replaceAll('%BRAND_ICON%', faviconDataUri())")
  })

  it('no component spells the site name itself', () => {
    for (const file of ['src/app/shell/Shell.tsx', 'src/features/account/Login.tsx', 'src/app/routes.tsx']) {
      expect(readFileSync(file, 'utf8'), file).not.toContain(`'${BRAND.name}'`)
      expect(readFileSync(file, 'utf8'), file).not.toMatch(new RegExp(`>\\s*${BRAND.name}\\s*<`))
    }
  })
})
