import { afterEach, describe, expect, it } from 'vitest'
import { i18n } from '../i18n'
import { formatAmount, formatCompact, formatPercent, groupThousands, parseCompactUnits, truncateScale } from './number'
import { dateFromNs, formatLocalDateTime, formatLocalDateTimeMs, formatLongDate, formatTimeUtc, formatUtcDateTime, zoneLabel } from './time'

afterEach(async () => { await i18n.changeLanguage('en') })

describe('numbers: decimal strings and bigint only', () => {
  it('groups thousands in the integer part and leaves the fraction alone', () => {
    expect(['0', '999', '1000', '1234567.50', '-1234567.5000', '0.123456', '-0.5'].map(groupThousands)).toEqual(['0', '999', '1,000', '1,234,567.50', '-1,234,567.5000', '0.123456', '-0.5'])
  })

  it('amounts keep full precision beyond 2^53', () => {
    expect(formatAmount(9007199254740993123456n, 6)).toBe('9,007,199,254,740,993.123456')
    expect(formatAmount(-150n, 2)).toBe('-1.50')
  })

  it('the number format is the same in both languages; only the compact unit changes', async () => {
    const volume = 123456789012n // 1,234,567.89012 with scale 5
    expect(formatAmount(volume, 5)).toBe('1,234,567.89012')
    expect(formatCompact(volume, 5)).toBe('1.23M')
    await i18n.changeLanguage('zh-Hant')
    expect(formatAmount(volume, 5)).toBe('1,234,567.89012')
    expect(formatCompact(volume, 5)).toBe('123.45萬')
    expect(formatCompact(250000000000000n, 5)).toBe('25.00億')
  })

  it('compact: picks the largest unit that fits, truncates instead of rounding, leaves small values whole', () => {
    expect(formatCompact(1999999n, 0, '9:B,6:M,3:K')).toBe('1.99M')
    expect(formatCompact(999n, 0, '9:B,6:M,3:K')).toBe('999')
    expect(formatCompact(1500n, 0, '9:B,6:M,3:K')).toBe('1.50K')
    expect(formatCompact(-2500000000n, 0, '9:B,6:M,3:K')).toBe('-2.50B')
    expect(formatCompact(12345678n, 4, '9:B,6:M,3:K')).toBe('1.23K')
    expect(formatCompact(123456n, 4, '9:B,6:M,3:K')).toBe('12.34')
    expect(formatCompact(1234567000000000000000000n, 0, '9:B,6:M,3:K')).toBe('1,234,567,000,000,000.00B')
  })

  it('a malformed unit list in a language pack is an error, not a silent fallback', () => {
    expect(parseCompactUnits('8:億,4:萬')).toEqual([{ power: 100000000n, suffix: '億' }, { power: 10000n, suffix: '萬' }])
    expect(() => parseCompactUnits('M:6')).toThrow(/bad compact unit/)
    expect(() => parseCompactUnits('6:')).toThrow(/bad compact unit/)
  })

  it('truncateScale and formatPercent truncate toward zero', () => {
    expect(truncateScale(123456n, 4, 2)).toBe(1234n)
    expect(truncateScale(-123456n, 4, 2)).toBe(-1234n)
    expect(truncateScale(12n, 1, 3)).toBe(1200n)
    expect(formatPercent(12599n, 6)).toBe('1.25%')
    expect(formatPercent(-8000n, 6, 1)).toBe('-0.8%')
    expect(formatPercent(1n, 0)).toBe('100.00%')
  })
})

describe('time: local zone on screen, UTC on hover', () => {
  const ns = 1_791_378_193_971_207_000n // 2026-10-07T… UTC

  it('formatTimeUtc is pure bigint and keeps microseconds', () => {
    expect(formatTimeUtc(ns)).toMatch(/^\d{2}:\d{2}:\d{2}\.971207$/)
    expect(formatTimeUtc(0n)).toBe('00:00:00.000000')
  })

  it('UTC date-time is fixed width and independent of the machine zone', () => {
    expect(formatUtcDateTime(0n)).toBe('1970-01-01 00:00:00')
    expect(formatUtcDateTime(ns)).toBe(dateFromNs(ns).toISOString().slice(0, 19).replace('T', ' '))
  })

  it('millisecond local date-time keeps ms digits, truncates (never rounds) and keeps the zone offset of the seconds form', () => {
    const base = 1_795_495_796_000_000_000n
    expect(formatLocalDateTimeMs(base + 123_000_000n)).toBe(`${formatLocalDateTime(base)}.123`)
    expect(formatLocalDateTimeMs(base + 123_999_999n * 1n)).toMatch(/\.123$/) // 123.999999 ms -> .123
    expect(formatLocalDateTimeMs(base + 999_999n)).toMatch(/\.000$/) // 0.999999 ms rounds DOWN
    expect(formatLocalDateTimeMs(base + 999_000_000n)).toMatch(/\.999$/)
    expect(formatLocalDateTimeMs(0n)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.\d{3}$/)
    expect(formatLocalDateTimeMs(base + 5_000_000n).slice(0, 19)).toBe(formatLocalDateTime(base + 5_000_000n))
    // 午夜：本地 00:00:00.001 之后进位不会提前
    const d = new Date(2026, 10, 24, 0, 0, 0, 1)
    expect(formatLocalDateTimeMs(BigInt(d.getTime()) * 1_000_000n + 999_999n)).toBe('2026-11-24 00:00:00.001')
  })

  it('local date-time differs from UTC by exactly the zone offset that zoneLabel names', () => {
    const d = dateFromNs(ns)
    const local = formatLocalDateTime(ns)
    expect(local).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    const shifted = new Date(d.getTime() - d.getTimezoneOffset() * 60_000).toISOString().slice(0, 19).replace('T', ' ')
    expect(local).toBe(shifted)
  })

  it('zone labels', () => {
    expect([0, -480, 300, 210, -345].map(zoneLabel)).toEqual(['UTC', 'UTC+8', 'UTC-5', 'UTC-3:30', 'UTC+5:45'])
    expect(zoneLabel()).toMatch(/^UTC([+-]\d{1,2}(:\d{2})?)?$/)
  })

  it('the long date follows the language', () => {
    expect(formatLongDate(86_400_000_000_000n * 365n, 'en')).toMatch(/1971/)
    expect(formatLongDate(86_400_000_000_000n * 365n, 'zh-Hant')).toMatch(/1971年/)
  })
})
