// 平台状态（规划 5.2、6.2）：GET platform-status 取一次快照，之后只听私有连接的 platform 频道（7.2：有推送的不轮询）。
// 接口与频道都是私有的，所以只在登录后、且有页面要用它的时候才取（usePlatformStatus 的调用方在，才订阅）。
// 全站提示条读这里最近一次知道的状态：PAUSED 时提示；UNKNOWN 只表示「不知道」，不当成暂停。
import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react'
import { getPlatformStatus, platformFrameFromWire, type PlatformState } from '../../api/platform'
import { useCurrentAccount } from '../account/CurrentAccount'
import { useChannels, usePrivateStream } from './Streams'

interface PlatformApi {
  state: PlatformState
  /** 登记一个使用者；返回注销函数。有使用者时才取数与订阅。 */
  watch: () => () => void
}

const PlatformContext = createContext<PlatformApi>({ state: 'UNKNOWN', watch: () => () => undefined })

export function PlatformProvider({ children }: { children: ReactNode }) {
  const account = useCurrentAccount()
  const stream = usePrivateStream()
  const [watchers, setWatchers] = useState(0)
  const [state, setState] = useState<PlatformState>('UNKNOWN')
  const token = account?.token ?? null
  const active = watchers > 0 && token !== null

  useEffect(() => {
    if (!active || token === null) {
      setState('UNKNOWN')
      return
    }
    let alive = true
    // 取不到（网络、9003）就保持 UNKNOWN：订阅后的首帧快照会补上
    getPlatformStatus(token).then((s) => { if (alive) setState(s.state) }, () => undefined)
    return () => { alive = false }
  }, [active, token])

  useChannels(stream, active ? ['platform'] : [], {
    onRaw: (value) => {
      try {
        const frame = platformFrameFromWire(value)
        if (frame !== null) setState(frame.state)
      } catch {
        // 解不开的帧不改变已知状态
      }
    },
  })

  const watch = useCallback(() => {
    setWatchers((n) => n + 1)
    return () => setWatchers((n) => n - 1)
  }, [])
  const value = useMemo(() => ({ state, watch }), [state, watch])
  return <PlatformContext.Provider value={value}>{children}</PlatformContext.Provider>
}

/** 平台状态：RUNNING、PAUSED 或 UNKNOWN。调用它的组件在页面上，基座才去取数与订阅。 */
export function usePlatformStatus(): PlatformState {
  const { state, watch } = useContext(PlatformContext)
  useEffect(() => watch(), [watch])
  return state
}

/** 最近一次知道的平台状态；不触发取数（全站提示条用）。 */
export function useKnownPlatformState(): PlatformState {
  return useContext(PlatformContext).state
}
