import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { normalizeEmail, normalizePhone, validateContact } from './contact'

interface Vector { in: string; out?: string; reject?: boolean }
const vectors = JSON.parse(readFileSync('testdata/contact/normalize.json', 'utf8')) as { email: Vector[]; phone: Vector[] }

describe('contact：与 Go 侧共用 testdata/contact/normalize.json', () => {
  it('邮箱向量逐条一致', () => {
    expect(vectors.email.length).toBeGreaterThan(10)
    for (const v of vectors.email) {
      expect(normalizeEmail(v.in), JSON.stringify(v.in)).toBe(v.reject ? null : v.out)
    }
  })

  it('手机号向量逐条一致', () => {
    expect(vectors.phone.length).toBeGreaterThan(10)
    for (const v of vectors.phone) {
      expect(normalizePhone(v.in), JSON.stringify(v.in)).toBe(v.reject ? null : v.out)
    }
  })

  it('显式转义：开尔文符号不被转成 k；NBSP 与全角空格一律拒绝', () => {
    expect('\u212a'.toLowerCase()).toBe('k')
    expect(normalizeEmail('\u212aelvin@example.com')).toBeNull()
    for (const sp of ['\u00a0', '\u3000']) {
      for (const e of [`a${sp}b@example.com`, `${sp}a@example.com`, `a@example.com${sp}`]) expect(normalizeEmail(e)).toBeNull()
      for (const p of [`+86${sp}13800138000`, `${sp}+8613800138000`, `+8613800138000${sp}`]) expect(normalizePhone(p)).toBeNull()
    }
  })

  it('长度边界：本地部分 64 通过 65 拒绝；超长输入立刻拒绝', () => {
    expect(normalizeEmail('a'.repeat(64) + '@example.com')).not.toBeNull()
    expect(normalizeEmail('a'.repeat(65) + '@example.com')).toBeNull()
    expect(normalizeEmail('a.'.repeat(100000) + '@x.com')).toBeNull()
  })

  it('validateContact：邮箱必填，手机号空串表示不提供，仅空白是错误，提示不回显输入', () => {
    expect(validateContact('', '')).toEqual({ email: 'validate.emailRequired' })
    expect(validateContact('a@x.com', '')).toEqual({})
    expect(validateContact('a@x.com', '+8613800138000')).toEqual({})
    const bad = validateContact('   ', ' ')
    expect(bad.email).toBeDefined()
    expect(bad.phone).toBeDefined()
    const echo = validateContact('leak-me', 'leak-me')
    expect(`${echo.email}${echo.phone}`).not.toContain('leak-me')
  })
})
