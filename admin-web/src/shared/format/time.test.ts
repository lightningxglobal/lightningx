import { describe, expect, it } from 'vitest'
import { formatClock, formatInstant, formatUtcInstant } from './time.ts'

describe('时间格式化', () => {
  it('按语言用 Intl；解析不了的原样返回', () => {
    const ms = Date.UTC(2026, 10, 22, 6, 3, 21)
    expect(formatClock(ms, 'zh-CN')).toMatch(/^\d{2}:\d{2}:\d{2}$/)
    expect(formatInstant('2026-11-22T06:03:21.000Z', 'en')).toMatch(/2026/)
    expect(formatInstant('2026-11-22T06:03:21.000Z', 'zh-CN')).toMatch(/2026/)
    expect(formatInstant('not-a-time', 'en')).toBe('not-a-time')
  })
  it('按 UTC 显示带时区的探测时间和毫秒时间戳', () => {
    expect(formatUtcInstant('2026-12-07T11:04:05.123+11:00')).toBe('2026-12-07 00:04:05 UTC')
    expect(formatUtcInstant(Date.UTC(2026, 11, 7, 0, 4, 5))).toBe('2026-12-07 00:04:05 UTC')
    expect(formatUtcInstant('2026-12-07T11:04:05')).toBeNull()
    expect(formatUtcInstant('unknown')).toBeNull()
    expect(formatUtcInstant(undefined)).toBeNull()
    expect(formatUtcInstant(null)).toBeNull()
  })
})
