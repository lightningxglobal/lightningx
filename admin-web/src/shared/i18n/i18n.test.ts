import { afterEach, describe, expect, it, vi } from 'vitest'
import { DEFAULT_LOCALE, LOCALE_STORAGE_KEY, createAppI18n, readStoredLocale, setLocale } from './index.ts'
import { en } from './locales/en.ts'
import { zhCN, type Messages } from './locales/zh-CN.ts'
import { NAV } from '../../app/nav.ts'
import { ANALYTICS_TABLES } from '../../api/types.ts'
import { READ_ERROR_KEYS, REASON_SEVERITIES, REGISTRATION_PILLS, STATE_PILLS } from '../../features/analytics/analyticsModel.ts'
import { COLUMN_KEYS } from '../../features/overview/columns.ts'
import { REFRESH_ERROR_KINDS, SOURCE_STATUSES } from '../refresh/dataSource.ts'

function keys(o: object, prefix = ''): string[] {
  return Object.entries(o).flatMap(([k, v]) => (typeof v === 'object' && v !== null ? keys(v, `${prefix}${k}.`) : [`${prefix}${k}`]))
}

afterEach(() => {
  localStorage.clear()
  vi.restoreAllMocks()
})

describe('i18n', () => {
  it('默认 zh-CN；en 与 zh-CN 键集一致、占位符一致（类型之外的运行期核对）', () => {
    expect(DEFAULT_LOCALE).toBe('zh-CN')
    expect(createAppI18n().global.locale.value).toBe('zh-CN')
    expect(keys(en)).toEqual(keys(zhCN))
    const flat = (o: object) => Object.fromEntries(keys(o).map((k) => [k, k.split('.').reduce<unknown>((x, p) => (x as Record<string, unknown>)[p], o) as string]))
    const fz = flat(zhCN)
    const fe = flat(en)
    const ph = (s: string) => (s.match(/\{\w+\}/g) ?? []).sort().join()
    for (const k of Object.keys(fz)) expect(ph(fe[k] ?? ''), k).toBe(ph(fz[k] ?? ''))
  })

  it('语言选择读写 localStorage；非法值回默认', () => {
    const i = createAppI18n()
    setLocale(i.global.locale, 'en')
    expect(localStorage.getItem(LOCALE_STORAGE_KEY)).toBe('en')
    expect(createAppI18n().global.locale.value).toBe('en')
    localStorage.setItem(LOCALE_STORAGE_KEY, 'fr')
    expect(readStoredLocale()).toBe('zh-CN')
  })

  it('存储抛错时不崩', () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('x')
    })
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('x')
    })
    expect(readStoredLocale()).toBe('zh-CN')
    const i = createAppI18n()
    expect(() => setLocale(i.global.locale, 'en')).not.toThrow()
    expect(i.global.locale.value).toBe('en')
  })

  it('数字按语言用 Intl 格式化', () => {
    const i = createAppI18n()
    setLocale(i.global.locale, 'en')
    expect(i.global.n(1234567)).toBe('1,234,567')
  })
})

describe('动态 i18n 键两个语言都有', () => {
  const has = (o: object, path: string) => path.split('.').reduce<unknown>((x, p) => (x as Record<string, unknown> | undefined)?.[p], o) !== undefined
  const dynamic: string[] = [
    ...NAV.flatMap((g) => [`nav.groups.${g.key}`, ...g.items.map((i) => `pages.${i.key}`)]),
    ...SOURCE_STATUSES.map((s) => `refresh.status.${s}`),
    ...REFRESH_ERROR_KINDS.map((k) => `refresh.errors.${k}`),
    ...COLUMN_KEYS.map((c) => `overview.columns.${c}`),
    ...READ_ERROR_KEYS.map((key) => `analytics.errors.${key}`),
    ...Object.keys(REASON_SEVERITIES).map((r) => `analytics.reasons.${r}`),
    ...Object.keys(REGISTRATION_PILLS).map((s) => `analytics.registration.${s}`),
    ...Object.keys(STATE_PILLS).map((s) => `analytics.states.${s}`),
    ...ANALYTICS_TABLES.map((name) => `analytics.tables.${name}`),
  ]
  it.each(['zh-CN', 'en'] as const)('%s：NAV 的每个键与每个动态键都存在', (code) => {
    const msgs = code === 'en' ? en : zhCN
    const missing = dynamic.filter((k) => !has(msgs, k))
    expect(missing).toEqual([])
  })
  it('检查本身有效：不存在的键会被查出', () => {
    expect(has(en, 'pages.__nope__')).toBe(false)
  })
})

describe('en 缺键编译不过（由 vue-tsc 在 npm run check 里验证）', () => {
  it('缺 app.title 的对象不能赋给 Messages["app"]；若类型约束失效，下面的 ts-expect-error 会让 tsc 报「未使用」', () => {
    const withoutTitle = { loading: '' }
    // @ts-expect-error 缺键：这行必须是类型错误
    const bad: Messages['app'] = withoutTitle
    void bad
    const full: Messages['app'] = { title: '', loading: '', brand: '', brandMark: '' }
    expect(Object.keys(full)).toEqual(Object.keys(zhCN.app))
  })
})
