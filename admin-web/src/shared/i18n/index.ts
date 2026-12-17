import { createI18n } from 'vue-i18n'
import { en } from './locales/en.ts'
import { zhCN } from './locales/zh-CN.ts'

export type LocaleCode = 'zh-CN' | 'en'
export const LOCALES: readonly LocaleCode[] = ['zh-CN', 'en']
export const DEFAULT_LOCALE: LocaleCode = 'zh-CN'

// 只存语言代码这一个枚举值。
export const LOCALE_STORAGE_KEY = 'admin-web.locale'

function isLocale(v: unknown): v is LocaleCode {
  return v === 'zh-CN' || v === 'en'
}

export function readStoredLocale(): LocaleCode {
  try {
    const v = window.localStorage.getItem(LOCALE_STORAGE_KEY)
    return isLocale(v) ? v : DEFAULT_LOCALE
  } catch {
    return DEFAULT_LOCALE
  }
}

export function createAppI18n() {
  const locale = readStoredLocale()
  document.documentElement.lang = locale
  return createI18n({
    legacy: false,
    locale,
    fallbackLocale: DEFAULT_LOCALE,
    messages: { 'zh-CN': zhCN, en },
  })
}

// locale 是 useI18n().locale 或 i18n.global.locale 这个 ref。
export function setLocale(target: { value: string }, locale: LocaleCode): void {
  target.value = locale
  document.documentElement.lang = locale
  try {
    window.localStorage.setItem(LOCALE_STORAGE_KEY, locale)
  } catch {
    // 存储不可用：语言只在本次页面生效。
  }
}
