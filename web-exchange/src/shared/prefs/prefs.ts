// 记住的偏好（规划 6.7）：全站唯一读写 localStorage 的地方。
// 键名是白名单（PREFS 的键），每个键有自己的取值校验；存储里读到不认识的值一律当作没存。
// 这里不存任何凭据：令牌、口令、TOTP 种子、恢复码、私钥都不许进浏览器存储（prefs.test.ts 钉住键集合）。
// 存取都包 try/catch——隐私模式或禁用站点数据时 localStorage 会抛，界面照常工作，只是不记住。
import { useSyncExternalStore } from 'react'
import { isIndicatorSettings } from './chartIndicators'

export const LANGUAGES = ['zh-Hant', 'en'] as const
export type Language = (typeof LANGUAGES)[number]
export const THEMES = ['dark', 'light'] as const
export type Theme = (typeof THEMES)[number]
export const UP_DOWN = ['green-up', 'red-up'] as const
export type UpDown = (typeof UP_DOWN)[number]
export const KLINE_INTERVALS = ['1m', '5m', '15m', '1h', '4h', '1d'] as const
export type KlineInterval = (typeof KLINE_INTERVALS)[number]

const oneOf = <T extends string>(all: readonly T[]) => (v: unknown): v is T => typeof v === 'string' && (all as readonly string[]).includes(v)
// 合约名：与服务端的合约代码同形（大写字母、数字、下划线），只是「上次看的合约」，不是凭据。
const isSymbol = (v: unknown): v is string => typeof v === 'string' && /^[A-Z0-9_]{1,32}$/.test(v)
const isBool = (v: unknown): v is boolean => typeof v === 'boolean'

/** 白名单：键 → 取值校验。没有默认值的键（null）表示「用户还没选过」，由调用方按环境决定。 */
const PREFS = {
  language: oneOf(LANGUAGES),
  theme: oneOf(THEMES),
  upDown: oneOf(UP_DOWN),
  lastSymbol: isSymbol,
  klineInterval: oneOf(KLINE_INTERVALS),
  chartIndicators: isIndicatorSettings,
  chartTradeMarkers: isBool,
  confirmOrder: isBool,
  hideAmounts: isBool,
  hideSmallBalances: isBool,
} as const

export type PrefKey = keyof typeof PREFS
export type PrefValue<K extends PrefKey> = (typeof PREFS)[K] extends (v: unknown) => v is infer T ? T : never

export const PREF_KEYS = Object.keys(PREFS) as PrefKey[]
const storageKey = (k: PrefKey) => `matching.pref.${k}`

const listeners = new Set<() => void>()
// useSyncExternalStore 要求快照引用稳定，因此偏好只在首次读取时解析。
const cache = new Map<PrefKey, unknown>()

function read<K extends PrefKey>(key: K): PrefValue<K> | null {
  if (cache.has(key)) return cache.get(key) as PrefValue<K> | null
  let value: PrefValue<K> | null = null
  try {
    const raw = localStorage.getItem(storageKey(key))
    if (raw !== null) {
      const parsed: unknown = JSON.parse(raw)
      if (PREFS[key](parsed)) value = parsed as PrefValue<K>
    }
  } catch {
    // 读不到、内容损坏：当作没存
  }
  cache.set(key, value)
  return value
}

/** 读一项偏好；没存过或存的值不合法返回 null。 */
export function getPref<K extends PrefKey>(key: K): PrefValue<K> | null {
  if (!(key in PREFS)) throw new Error(`not a preference key: ${String(key)}`)
  return read(key)
}

/** 写一项偏好；null 表示清除。键不在白名单或值不合法就抛错（编译期已经拦一次，这里拦绕过类型的调用）。 */
export function setPref<K extends PrefKey>(key: K, value: PrefValue<K> | null): void {
  if (!(key in PREFS)) throw new Error(`not a preference key: ${String(key)}`)
  if (value !== null && !PREFS[key](value)) throw new Error(`invalid value for preference ${key}`)
  cache.set(key, value)
  try {
    if (value === null) localStorage.removeItem(storageKey(key))
    else localStorage.setItem(storageKey(key), JSON.stringify(value))
  } catch {
    // 存不了就只活在内存里
  }
  for (const l of listeners) l()
}

function subscribe(fn: () => void): () => void {
  listeners.add(fn)
  return () => { listeners.delete(fn) }
}

/** 组件里读偏好并在它变化时重渲染。 */
export function usePref<K extends PrefKey>(key: K): PrefValue<K> | null {
  return useSyncExternalStore(subscribe, () => getPref(key), () => null)
}

/** 测试用：丢掉内存缓存（存储由测试自己清）。 */
export function resetPrefsForTest(): void {
  cache.clear()
  listeners.clear()
}
