// 多语言机制（规划 6.8）：i18next + react-i18next。
//  - 文案键有类型（i18next.d.ts）：引用不存在的键编译不过。
//  - 语言包按语言懒加载：每个（语言，命名空间）是一个独立的块，只在用到时取。
//  - 加一种语言：在 prefs.ts 的 LANGUAGES 里加一项，再补 locales/<语言>/ 与各功能包 locales/<语言>.ts，
//    不改任何组件。缺文件或缺键由 i18n.test.ts 报出来（en.ts 式的 `typeof zhHant` 声明先在编译期拦一次）。
//  - 命名空间：common、errors 归基座（本目录 locales/<语言>/）；market、trade、assets、account、home 归各功能包
//    （features/<包>/locales/<语言>.ts），各包只动自己的。
import i18next, { type BackendModule, type ResourceKey } from 'i18next'
import { initReactI18next } from 'react-i18next'
import { getPref, LANGUAGES, setPref, usePref, type Language } from '../prefs/prefs'

export const SHARED_NAMESPACES = ['common', 'errors'] as const
export const FEATURE_NAMESPACES = ['market', 'trade', 'assets', 'account', 'home'] as const
export const NAMESPACES = [...SHARED_NAMESPACES, ...FEATURE_NAMESPACES] as const
export type Namespace = (typeof NAMESPACES)[number]

/** 没匹配到浏览器语言、或某条文案缺失时退到的语言（用户 2026-11-14 定：默认英文）。 */
export const FALLBACK_LANGUAGE: Language = 'en'

type Loader = () => Promise<{ default: ResourceKey }>
const loaders = import.meta.glob<{ default: ResourceKey }>(['./locales/*/*.ts', '../../features/*/locales/*.ts'])

export function localePath(lng: string, ns: string): string {
  return (SHARED_NAMESPACES as readonly string[]).includes(ns) ? `./locales/${lng}/${ns}.ts` : `../../features/${ns}/locales/${lng}.ts`
}

/** 首次访问按浏览器语言选：凡是中文（zh 开头，含简体地区）用繁体中文，其余一律英文。 */
export function detectLanguage(browserLanguage: string | undefined): Language {
  return typeof browserLanguage === 'string' && /^zh\b/i.test(browserLanguage) ? 'zh-Hant' : FALLBACK_LANGUAGE
}

export function currentLanguage(): Language {
  return getPref('language') ?? detectLanguage(typeof navigator === 'undefined' ? undefined : navigator.language)
}

const lazyBackend: BackendModule = {
  type: 'backend',
  init: () => undefined,
  read: (lng, ns, done) => {
    const load = loaders[localePath(lng, ns)] as Loader | undefined
    if (load === undefined) {
      done(new Error(`no locale file for ${lng}/${ns}`), false)
      return
    }
    load().then((m) => done(null, m.default), (e: unknown) => done(e instanceof Error ? e : new Error(String(e)), false))
  },
}

export const i18n = i18next

/** 文案里的插值不转义：React 渲染文本节点时自己转义。 */
const baseOptions = {
  fallbackLng: FALLBACK_LANGUAGE,
  supportedLngs: [...LANGUAGES],
  // 当前语言的全部命名空间在启动时一起取（各是一个小块，并行）；别的语言的语言包不取，切过去时才取。
  ns: [...NAMESPACES],
  defaultNS: 'common',
  interpolation: { escapeValue: false },
  returnNull: false,
} as const

/** 应用启动时调一次（main.tsx）；解析后当前语言的语言包已就绪，再渲染。 */
export function initI18n(lng: Language = currentLanguage()): Promise<unknown> {
  if (typeof document !== 'undefined') document.documentElement.lang = lng
  return i18next.use(lazyBackend).use(initReactI18next).init({ ...baseOptions, lng, react: { useSuspense: false } })
}

/** 测试用：语言包同步给全，没有异步加载（见 src/test/setup.ts）。 */
export function initI18nSync(lng: Language, resources: Record<string, Record<string, ResourceKey>>): void {
  void i18next.use(initReactI18next).init({ ...baseOptions, lng, resources, initAsync: false, react: { useSuspense: false } })
}

/** 切换界面语言并记住。 */
export async function setLanguage(lng: Language): Promise<void> {
  setPref('language', lng)
  document.documentElement.lang = lng
  await i18next.changeLanguage(lng)
}

export function useLanguage(): Language {
  return usePref('language') ?? detectLanguage(typeof navigator === 'undefined' ? undefined : navigator.language)
}
