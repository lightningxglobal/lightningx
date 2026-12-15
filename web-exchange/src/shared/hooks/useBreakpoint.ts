import { useSyncExternalStore } from 'react'

/** 三个断点（规划 6.6）：wide ≥1280 完整布局；medium 768–1279 两列；narrow <768 手机。 */
export type Breakpoint = 'wide' | 'medium' | 'narrow'

export const NARROW_QUERY = '(max-width: 767px)'
export const MEDIUM_QUERY = '(max-width: 1279px)'

function read(): Breakpoint {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return 'wide'
  if (window.matchMedia(NARROW_QUERY).matches) return 'narrow'
  if (window.matchMedia(MEDIUM_QUERY).matches) return 'medium'
  return 'wide'
}

function subscribe(fn: () => void): () => void {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return () => undefined
  const lists = [window.matchMedia(NARROW_QUERY), window.matchMedia(MEDIUM_QUERY)]
  for (const l of lists) l.addEventListener('change', fn)
  return () => { for (const l of lists) l.removeEventListener('change', fn) }
}

/**
 * 当前断点。布局本身由 CSS 媒体查询决定；这个钩子只用在「某个断点才渲染的元素」上
 * （手机的底部分区栏、收起的导航菜单）。没有 matchMedia 的环境（jsdom）按 wide。
 */
export function useBreakpoint(): Breakpoint {
  return useSyncExternalStore(subscribe, read, () => 'wide')
}
