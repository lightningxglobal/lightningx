// 页面取数的通用钩子：把一次 HTTP 读取变成数据区的五种状态（规划 6.7、7.4）。
// 取到 → ready；在取 → loading；声明了 capability 且路由不存在（404/1017）→ unavailable；别的失败 → error（本站文案 + 详情 + 重试）；
// 2009（刷新也不认）→ 交给会话回登录页。只取快照——之后的更新来自推送（7.2），不要拿它做定时轮询。
import { useCallback, useEffect, useRef, useState } from 'react'
import { isNotEnabled, markCapability, type Capability } from '../../shared/errors/capability'
import { describeError, isAuthLost } from '../../shared/errors/errors'
import { ErrorDetail, type DataState } from '../../shared/ui'
import { useSession } from '../session/SessionProvider'

export interface Remote<T> {
  /** 最近一次取到的数据；reload 时保留旧的（不闪），依赖变了就清掉。 */
  data: T | null
  /** 画在 Panel / DataTable / StateView 上的状态。 */
  state: DataState
  /** 再取一次（重连后对账、用户点重试）。 */
  reload: () => void
  /** 用推送来的新值替换（resync 帧、增量合并后的结果）。 */
  setData: (next: T | ((prev: T | null) => T | null)) => void
}

export interface RemoteOptions<T = unknown> {
  /**
   * 这次读取需要的能力：得 404/1017 时显示「未开启」并记下来。只给**集合／路由级**的读取用（余额、仓位、账本列表…），
   * 不要给「按编号查一个对象」的读取用——那里的 1017 是「找不到这个对象」。
   */
  capability?: Capability
  /**
   * 取到的结果怎么并进已有的数据（prev 是当前数据，没有为 null）：默认直接替换。
   * 有推送补充同一份数据的读取用它——请求在途期间推来了更新的帧，晚到的旧快照不许盖掉它。
   */
  merge?: (prev: T | null, next: T) => T
  /** 返回 true 表示调用方已处理本次重试。 */
  retryOnError?: (error: unknown) => boolean
  errorMessage?: (error: unknown) => string | undefined
}

/**
 * load 为 null 时不取（比如未登录）。deps 变了重新取，像 useEffect 的依赖。
 * 迟到的旧应答（deps 已经变了、组件已经卸载）会被丢掉。
 */
export function useRemote<T>(load: ((signal: AbortSignal) => Promise<T>) | null, deps: readonly unknown[], options: RemoteOptions<T> = {}): Remote<T> {
  const { authLost } = useSession()
  const [data, setData] = useState<T | null>(null)
  const [state, setState] = useState<DataState>(load === null ? { kind: 'empty' } : { kind: 'loading' })
  const [nonce, setNonce] = useState(0)
  const latest = useRef({ load, authLost, ...options })
  latest.current = { load, authLost, ...options }
  const reload = useCallback(() => setNonce((n) => n + 1), [])
  const lastNonce = useRef(0)
  const enabled = load !== null

  useEffect(() => {
    const { load: run, capability } = latest.current
    if (run === null) {
      setData(null)
      setState({ kind: 'empty' })
      return
    }
    let alive = true
    const controller = new AbortController()
    // 重取同一份（reload：nonce 变了）保留旧数据不闪；依赖变了（换了合约、筛选、游标）旧数据是别的问题的答案，清掉重来
    const sameQuery = lastNonce.current !== nonce
    lastNonce.current = nonce
    if (sameQuery) {
      setState((s) => (s.kind === 'ready' ? s : { kind: 'loading' }))
    } else {
      setData(null)
      setState({ kind: 'loading' })
    }
    run(controller.signal).then(
      (v) => {
        if (!alive) return
        if (capability !== undefined) markCapability(capability, 'available')
        const { merge } = latest.current
        setData((prev) => (merge === undefined ? v : merge(prev, v)))
        setState({ kind: 'ready' })
      },
      (e: unknown) => {
        if (!alive) return
        if (isAuthLost(e)) {
          latest.current.authLost()
          return
        }
        // 404/1017 只有在调用方声明了「这次读取需要某项能力」时才当作未开启；
        // 没声明的（按编号查一张委托、一个对象）1017 就是「找不到」，照常报错
        if (capability !== undefined && isNotEnabled(e)) {
          markCapability(capability, 'unavailable')
          setState({ kind: 'unavailable' })
          return
        }
        const onRetry = () => {
          if (alive && !latest.current.retryOnError?.(e)) reload()
        }
        setState({ kind: 'error', message: describeError(e, latest.current.errorMessage?.(e)).message, detail: <ErrorDetail error={e} />, onRetry })
      },
    )
    return () => {
      alive = false
      controller.abort()
    }
    // deps 由调用方给，像 useEffect
  }, [enabled, nonce, reload, ...deps])

  return { data, state, reload, setData }
}
