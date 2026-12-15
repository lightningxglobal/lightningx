// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { getPref, LANGUAGES, resetPrefsForTest } from '../prefs/prefs'
import { currentLanguage, detectLanguage, FALLBACK_LANGUAGE, i18n, localePath, NAMESPACES, setLanguage } from './index'

beforeEach(() => {
  localStorage.clear()
  resetPrefsForTest()
})
afterEach(async () => {
  await i18n.changeLanguage('en')
})

type Tree = { [k: string]: string | Tree }

function flatten(tree: Tree, prefix = ''): Map<string, string> {
  const out = new Map<string, string>()
  for (const [k, v] of Object.entries(tree)) {
    if (typeof v === 'string') out.set(prefix + k, v)
    else for (const [kk, vv] of flatten(v, `${prefix}${k}.`)) out.set(kk, vv)
  }
  return out
}
const placeholders = (s: string) => [...s.matchAll(/\{\{\s*(\w+)\s*\}\}/g)].map((m) => m[1]).sort()
const bundle = (lng: string, ns: string) => flatten(i18n.getResourceBundle(lng, ns) as Tree)

describe('language choice', () => {
  it('any Chinese browser language (including Simplified regions) gets Traditional Chinese; everything else gets English', () => {
    for (const zh of ['zh', 'zh-TW', 'zh-HK', 'zh-CN', 'zh-Hans-CN', 'ZH-hant']) expect(detectLanguage(zh)).toBe('zh-Hant')
    for (const other of ['en-US', 'ja', 'fr-FR', 'zhx', '', undefined]) expect(detectLanguage(other)).toBe('en')
    expect(FALLBACK_LANGUAGE).toBe('en')
  })

  it('a remembered choice wins over the browser language, and switching updates the page language and the stored preference', async () => {
    expect(getPref('language')).toBeNull()
    await setLanguage('zh-Hant')
    expect(getPref('language')).toBe('zh-Hant')
    expect(currentLanguage()).toBe('zh-Hant')
    expect(document.documentElement.lang).toBe('zh-Hant')
    expect(i18n.t('nav.markets')).toBe('行情')
    await setLanguage('en')
    expect(i18n.t('nav.markets')).toBe('Markets')
  })
})

describe('language packs', () => {
  it('shared namespaces live under shared/i18n/locales/<lang>/, package namespaces under features/<package>/locales/', () => {
    expect(localePath('en', 'common')).toBe('./locales/en/common.ts')
    expect(localePath('zh-Hant', 'errors')).toBe('./locales/zh-Hant/errors.ts')
    expect(localePath('zh-Hant', 'trade')).toBe('../../features/trade/locales/zh-Hant.ts')
  })

  // 编译期 `typeof zhHant` 已经拦一次；这里再拦一次，并且多查「空串」与「插值参数对不上」——类型看不出这两样。
  it.each(NAMESPACES.flatMap((ns) => LANGUAGES.map((lng) => [lng, ns] as const)))('%s/%s has exactly the keys of the reference language, none empty, same placeholders', (lng, ns) => {
    const reference = bundle('zh-Hant', ns)
    const actual = bundle(lng, ns)
    expect([...actual.keys()].sort()).toEqual([...reference.keys()].sort())
    for (const [key, text] of actual) {
      expect(text.trim(), `${lng}/${ns}:${key} is empty`).not.toBe('')
      expect(placeholders(text), `${lng}/${ns}:${key} placeholders`).toEqual(placeholders(reference.get(key) as string))
    }
  })

  it('the Traditional Chinese pack is not Simplified text: none of the commonest Simplified-only characters appear', () => {
    const simplifiedOnly = /[们这为来时会过说对开关东车见长门问间马鱼鸟龙选择设录账户订单价数据确认错误请输册验证码额资产记页网络档买卖涨仓阅连续线]/
    for (const ns of NAMESPACES) for (const [key, text] of bundle('zh-Hant', ns)) expect(simplifiedOnly.test(text), `zh-Hant/${ns}:${key} = ${text}`).toBe(false)
  })
})
