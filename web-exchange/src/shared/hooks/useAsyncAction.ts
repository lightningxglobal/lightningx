import { useCallback, useEffect, useRef, useState } from 'react'

/**
 * 包一个异步动作（提交、撤单、划转…）：
 *  - 等待态在事件处理里同步置位，不等网络应答（6.7：点击后同一轮渲染就出现等待态）；
 *  - 进行中再点不会发第二次（幂等键之外的第一道闸）；
 *  - 组件卸载后不再 setState。
 * 返回 [run, pending]。run 的返回值是动作的结果；被重复点击挡掉的那次返回 undefined。
 */
export function useAsyncAction<A extends unknown[], R>(action: (...args: A) => Promise<R>): [(...args: A) => Promise<R | undefined>, boolean] {
  const [pending, setPending] = useState(false)
  const busy = useRef(false)
  const alive = useRef(true)
  const latest = useRef(action)
  latest.current = action
  useEffect(() => {
    alive.current = true
    return () => { alive.current = false }
  }, [])
  const run = useCallback(async (...args: A): Promise<R | undefined> => {
    if (busy.current) return undefined
    busy.current = true
    setPending(true)
    try {
      return await latest.current(...args)
    } finally {
      busy.current = false
      if (alive.current) setPending(false)
    }
  }, [])
  return [run, pending]
}
