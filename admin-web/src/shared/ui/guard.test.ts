import { describe, expect, it } from 'vitest'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

// 守卫：价量字段不经 JS number。扫描 src/shared/ui 的非测试源码。
const FORBIDDEN = [/\bNumber\(/, /\bparseFloat\(/, /\bparseInt\(/]
const dir = __dirname

function sources(): string[] {
  return readdirSync(dir).filter((f) => /\.(vue|ts)$/.test(f) && !f.endsWith('.test.ts'))
}

describe('src/shared/ui 源码守卫', () => {
  it('扫描到了组件源码（防止空扫描）', () => {
    expect(sources().length).toBeGreaterThan(20)
  })
  it.each(FORBIDDEN.map((r) => [r.source, r] as const))('不出现 %s', (_n, re) => {
    const hits = sources().filter((f) => re.test(readFileSync(join(dir, f), 'utf8')))
    expect(hits).toEqual([])
  })
  it('不含十六进制色值（样式只用令牌变量）', () => {
    const hits = sources().filter((f) => /#[0-9a-fA-F]{3,8}\b/.test(readFileSync(join(dir, f), 'utf8')))
    expect(hits).toEqual([])
  })
  it('守卫自身能识别违规（反向验证）', () => {
    expect(FORBIDDEN.some((r) => r.test('const x = Number(a)'))).toBe(true)
    expect(FORBIDDEN.some((r) => r.test('x = parseFloat(a)'))).toBe(true)
    expect(FORBIDDEN.some((r) => r.test('x = parseInt(a)'))).toBe(true)
    expect(FORBIDDEN.some((r) => r.test('isNumber(a)'))).toBe(false)
  })
})
