// @vitest-environment node
// 每个服务端错误码都必须有本站自己的文案（繁体中文与英文），且不多不少：码表以 internal/apierr/codes.go 为准。
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import en from './locales/en/errors'
import zhHant from './locales/zh-Hant/errors'

// Legacy UI translations from eefa97e3. Rust errors use a separate mapping.
const codes = JSON.parse(readFileSync('testdata/legacy-error-codes.json', 'utf8')) as string[]

const locales: [string, Record<string, string>][] = [
  ['zh-Hant', zhHant.code],
  ['en', en.code],
]
// 只在简体里出现的字：出现就说明文案是从简体逐字搬过来的。
const simplifiedOnly = /[请录单户码为这们时误网络输证验]/

describe('error code copy', () => {
  it('finds the server code table', () => {
    expect(codes.length).toBeGreaterThanOrEqual(40)
    expect(new Set(codes).size).toBe(codes.length)
  })

  describe.each(locales)('%s', (name, copy) => {
    it('has non-empty copy for every server code', () => {
      const missing = codes.filter((c) => !(copy[`c${c}`] ?? '').trim())
      expect(missing).toEqual([])
    })

    it('has no copy for a code the server does not define', () => {
      const known = new Set(codes.map((c) => `c${c}`))
      expect(Object.keys(copy).filter((k) => !known.has(k))).toEqual([])
    })

    it('never puts the code number in the text', () => {
      const offenders = Object.entries(copy).filter(([k, text]) => text.includes(k.slice(1)))
      expect(offenders).toEqual([])
    })

    it.runIf(name === 'zh-Hant')('uses no Simplified-only characters', () => {
      const offenders = Object.entries(copy).filter(([, text]) => simplifiedOnly.test(text))
      expect(offenders).toEqual([])
    })
  })
})
