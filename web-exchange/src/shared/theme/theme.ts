// 主题与涨跌配色（规划 6.4）：只做一件事——把偏好落到 <html> 的 data-theme / data-updown 上，
// 颜色本身全在 styles/tokens.css。首次（没存过偏好）按系统设置；用户切换后记住。
import { getPref, setPref, usePref, type Theme, type UpDown } from '../prefs/prefs'

export function systemTheme(): Theme {
  try {
    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function' && window.matchMedia('(prefers-color-scheme: light)').matches) return 'light'
  } catch {
    // 不支持 matchMedia：用默认
  }
  return 'dark' // 默认深色：盯盘用
}

export const currentTheme = (): Theme => getPref('theme') ?? systemTheme()
export const currentUpDown = (): UpDown => getPref('upDown') ?? 'green-up'

/** 把当前主题与涨跌配色写到 <html>；main.tsx 在首次渲染前调一次，之后每次切换都调。 */
export function applyTheme(): void {
  const root = document.documentElement
  root.dataset['theme'] = currentTheme()
  root.dataset['updown'] = currentUpDown()
}

export function setTheme(theme: Theme): void {
  setPref('theme', theme)
  applyTheme()
}

export function setUpDown(v: UpDown): void {
  setPref('upDown', v)
  applyTheme()
}

export function useTheme(): Theme {
  return usePref('theme') ?? systemTheme()
}

export function useUpDown(): UpDown {
  return usePref('upDown') ?? 'green-up'
}

/**
 * 读一个语义变量解析后的值，给只收 JS 色值的库用（K 线图）。取不到（jsdom 不解析样式表）时返回 fallback。
 * 组件自己的样式一律写 var(--x)，不要用这个。
 */
export function cssVar(name: `--${string}`, fallback = ''): string {
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim()
  return v === '' ? fallback : v
}
