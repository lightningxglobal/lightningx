import { computed, readonly, ref } from 'vue'

export type ThemePreference = 'light' | 'dark' | 'system'

// 只存偏好这一个枚举值；令牌与任何敏感信息绝不入存储。
export const THEME_STORAGE_KEY = 'admin-web.theme'

const preference = ref<ThemePreference>('system')

function isPreference(v: unknown): v is ThemePreference {
  return v === 'light' || v === 'dark' || v === 'system'
}

function readStored(): ThemePreference {
  try {
    const v = window.localStorage.getItem(THEME_STORAGE_KEY)
    return isPreference(v) ? v : 'system'
  } catch {
    return 'system'
  }
}

function writeStored(p: ThemePreference): void {
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, p)
  } catch {
    // 存储不可用（隐私模式、被禁用）：偏好只在本次页面生效，页面照常。
  }
}

// system 时不设 data-theme，由 CSS 的 prefers-color-scheme 跟随系统。
function apply(p: ThemePreference): void {
  const el = document.documentElement
  if (p === 'system') delete el.dataset['theme']
  else el.dataset['theme'] = p
}

// 系统当前是否深色：只在偏好是 system 时用来判定「现在显示的是哪一档」。没有 matchMedia（jsdom）按浅色。
const systemDark = ref(false)
let watching = false
function watchSystem(): void {
  if (watching || typeof window === 'undefined' || typeof window.matchMedia !== 'function') return
  watching = true
  const mq = window.matchMedia('(prefers-color-scheme: dark)')
  systemDark.value = mq.matches
  mq.addEventListener('change', (e) => {
    systemDark.value = e.matches
  })
}

// 当前实际显示的主题（system 时取系统）。
const effective = computed<'light' | 'dark'>(() => (preference.value === 'system' ? (systemDark.value ? 'dark' : 'light') : preference.value))

// 浅色↔深色切换；从 system 点一下切到与当前显示相反的一档（之后偏好是显式值，仍只存枚举）。
export function toggleTheme(): void {
  setTheme(effective.value === 'dark' ? 'light' : 'dark')
}

export function setTheme(p: ThemePreference): void {
  preference.value = p
  apply(p)
  writeStored(p)
}

export function initTheme(): ThemePreference {
  watchSystem()
  preference.value = readStored()
  apply(preference.value)
  return preference.value
}

export function useTheme() {
  watchSystem()
  return { preference: readonly(preference), effective, setTheme, toggleTheme, initTheme }
}
