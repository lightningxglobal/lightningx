// 游标翻页的通用钩子（历史委托、历史成交、账本）：接口是「给一个游标，回这一页与下一页的游标」，没有总页数。
import { useCallback, useState } from 'react'
import type { Capability } from '../../shared/errors/capability'
import type { DataState } from '../../shared/ui'
import { useRemote } from './useRemote'

export interface Page<R, C> {
  rows: R[]
  /** 下一页的游标；null = 到底了。 */
  next: C | null
}

export interface CursorPages<R, P = unknown> {
  data: P | null
  rows: R[]
  state: DataState
  /** 从 1 起。 */
  page: number
  hasPrev: boolean
  hasNext: boolean
  prev: () => void
  next: () => void
  reload: () => void
}

/**
 * fetchPage(null) 取第一页。deps 变了（换了筛选条件）回到第一页。
 * 配 shared/ui 的 DataTable 与 Pagination 用：`<Pagination page={p.page} hasPrev={p.hasPrev} hasNext={p.hasNext} onPrev={p.prev} onNext={p.next} />`。
 */
export function useCursorPages<R, C, P extends Page<R, C> = Page<R, C>>(fetchPage: ((cursor: C | null, signal: AbortSignal) => Promise<P>) | null, deps: readonly unknown[], options: { capability?: Capability; resetOnError?: (error: unknown) => boolean } = {}): CursorPages<R, P> {
  // 走过的游标：trail[i] 是第 i+1 页的游标（第一页是 null）
  const [trail, setTrail] = useState<{ deps: readonly unknown[]; cursors: (C | null)[] }>({ deps, cursors: [null] })
  const sameDeps = trail.deps.length === deps.length && trail.deps.every((d, i) => Object.is(d, deps[i]))
  if (!sameDeps) setTrail({ deps, cursors: [null] }) // 渲染期同步：筛选变了回第一页
  const cursors = sameDeps ? trail.cursors : [null]
  const cursor = cursors[cursors.length - 1] ?? null
  const remote = useRemote(fetchPage === null ? null : (signal) => fetchPage(cursor, signal), [cursor, ...deps], {
    ...options,
    retryOnError: (error) => {
      if (cursor === null || !options.resetOnError?.(error)) return false
      setTrail((t) => ({ ...t, cursors: [null] }))
      return true
    },
  })
  const nextCursor = remote.state.kind === 'ready' ? remote.data?.next ?? null : null
  const prev = useCallback(() => setTrail((t) => (t.cursors.length > 1 ? { ...t, cursors: t.cursors.slice(0, -1) } : t)), [])
  const next = useCallback(() => {
    if (nextCursor !== null) setTrail((t) => ({ ...t, cursors: [...t.cursors, nextCursor] }))
  }, [nextCursor])
  return {
    data: remote.data,
    rows: remote.data?.rows ?? [],
    state: remote.state,
    page: cursors.length,
    hasPrev: cursors.length > 1,
    hasNext: nextCursor !== null,
    prev,
    next,
    reload: remote.reload,
  }
}
