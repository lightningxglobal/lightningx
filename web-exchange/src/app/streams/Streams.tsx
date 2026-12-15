// 两个数据流上下文（规划 4.3、7.2）：全站一条公共行情连接、一条私有连接，由这里持有。
// 断线重连、私有连接的登录与令牌续期、握手被拒时的探测，都是从原 useLive 原样搬来的，行为不变。
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import * as api from '../../api'
import { backoffMs, renewToken } from '../../api/session'
import { marketWsUrl, WsClient, wsUrl, type ConnectionStatus } from '../../api/ws'
import { Hub, type StreamApi, type StreamListener, type Subscription } from './hub'

const NOT_PROVIDED: StreamApi = {
  status: null,
  subscribe: () => { throw new Error('stream used outside <StreamsProvider>') },
}
const PublicStreamContext = createContext<StreamApi>(NOT_PROVIDED)
const PrivateStreamContext = createContext<StreamApi>(NOT_PROVIDED)

/** 公共行情流：盘口、成交、最优档、K 线、行情统计、标记价…（不需要登录）。 */
export function usePublicStream(): StreamApi {
  return useContext(PublicStreamContext)
}

/** 私有流：委托、成交回报、账户、仓位、平台状态（当前账户的；未登录时订阅不生效）。 */
export function usePrivateStream(): StreamApi {
  return useContext(PrivateStreamContext)
}

/** 请求层（api/client.ts）得 2009 时已经单飞刷新并重放过一次：还能看到的 2009 = 刷新也不认，真的丢了登录。 */
const isAuthLost = (e: unknown) => e instanceof api.ApiError && e.envelope?.errCode === 2009

function makePrivateHub(token: string, authLost: () => void, onStatus: (s: ConnectionStatus | null) => void): Hub {
  let alive = true
  let probing = false // 同一时刻最多一次令牌询问
  let loginFailures = 0 // 连续被拒的登录帧数；连上就清零
  let retry: ReturnType<typeof setTimeout> | null = null
  const hub: Hub = new Hub((sink) => {
    const recover = async () => {
      // 只在这条连接仍是 Hub 手里的那一条时才继续：订阅者都走了、留守期满，Hub 已经丢掉它，
      // 这时刷新成功也不能把它重新拉起来——那会是一条没人能停的连接
      const mine = () => alive && hub.current() === priv
      for (let attempt = 0; mine(); attempt++) {
        const r = await api.refreshNow()
        if (!mine()) return
        if (r.ok) { priv.start(); return }
        if (r.denied) { authLost(); return }
        await new Promise<void>((resolve) => { retry = setTimeout(resolve, backoffMs(attempt)) })
      }
    }
    const priv = new WsClient({
      url: () => wsUrl(window.location, null),
      // 空闲后重连：访问令牌快到期或已过期就先刷新再登录（刷新暂时不可知 = 一次断线，不登出）。
      loginToken: () => api.tokenForLogin(token),
      // 服务端不认登录帧里的令牌：刷新一次再重连；刷新也不认才回登录页，暂时不可知则退避重试。
      onLoginFailed: (errCode) => {
        if (!alive) return
        // 2015：令牌有效但账户没有读取权限。刷新和重新登录都没用，也不能回登录页；私有连接已停，提示即可。
        if (errCode === api.SCOPE_DENIED) { hub.scopeDenied(); return }
        if (++loginFailures > 1) { authLost(); return } // 刷新成功后仍被拒：别循环
        void recover()
      },
      onStatus: sink.onStatus,
      onOpen: (info) => { loginFailures = 0; sink.onOpen(info) },
      // 握手被 401 拒在浏览器里只是一次关闭，与断网分不开（E29）：用 REST 问一次令牌。
      // 2009 就停掉重连、回登录页；别的失败（断网、网关重启、502）不管，照常重连。
      onHandshakeFailed: () => {
        if (probing) return
        probing = true
        api.checkSession(token).then(
          () => { probing = false },
          (e: unknown) => {
            probing = false
            if (!alive) return
            if (api.isScopeDenied(e)) { // 握手被 403/2015 拒：重连没有用，令牌仍有效
              priv.stop()
              hub.scopeDenied()
              return
            }
            if (!isAuthLost(e)) return
            priv.stop()
            authLost()
          },
        )
      },
      onBadFrame: (e) => sink.onBadFrame(e),
      onRaw: sink.onRaw,
      onFrame: (f) => {
        // 续期帧带着新令牌：在这里用掉，不交给任何订阅者（onRaw 那一路在 api/ws.ts 里已经拦了）
        if (f.kind === 'session') {
          renewToken(token, f.token, f.expiresAt) // token：这条连接所属的那次登录
          return
        }
        sink.onFrame(f)
      },
    })
    return priv
  }, onStatus)
  const dispose = hub.dispose.bind(hub)
  hub.dispose = () => {
    alive = false
    if (retry !== null) clearTimeout(retry)
    dispose()
  }
  return hub
}

export interface StreamsProviderProps {
  /** 当前账户的令牌句柄（登录时的令牌）；未登录为 null。 */
  token: string | null
  /** 私有连接确认登录已失效（2009 且刷新也不认）。 */
  onAuthLost: () => void
  children: ReactNode
}

export function StreamsProvider({ token, onAuthLost, children }: StreamsProviderProps) {
  const [publicStatus, setPublicStatus] = useState<ConnectionStatus | null>(null)
  const [privateStatus, setPrivateStatus] = useState<ConnectionStatus | null>(null)
  const authLostRef = useRef(onAuthLost)
  authLostRef.current = onAuthLost

  // Hub 在第一次订阅时才建（子组件的 effect 先于这里的 effect 跑，所以不能等到这里的 effect 再建）；
  // 卸载或换登录时断开并丢掉——之后再订阅会建新的（开发模式下 StrictMode 会把 effect 卸了重挂一次）。
  const publicHub = useRef<Hub | null>(null)
  const privateHub = useRef<{ token: string; hub: Hub } | null>(null)

  const subscribePublic = useCallback<StreamApi['subscribe']>((channels, listener) => {
    publicHub.current ??= new Hub((sink) => new WsClient({ url: () => marketWsUrl(window.location), ...sink }), setPublicStatus)
    return publicHub.current.subscribe(channels, listener)
  }, [])
  const subscribePrivate = useCallback<StreamApi['subscribe']>((channels, listener) => {
    if (token === null) return { setChannels: () => undefined, close: () => undefined }
    if (privateHub.current?.token !== token) {
      privateHub.current?.hub.dispose()
      privateHub.current = { token, hub: makePrivateHub(token, () => authLostRef.current(), setPrivateStatus) }
    }
    return privateHub.current.hub.subscribe(channels, listener)
  }, [token])

  useEffect(() => () => {
    publicHub.current?.dispose()
    publicHub.current = null
  }, [])
  useEffect(() => () => {
    privateHub.current?.hub.dispose()
    privateHub.current = null
    setPrivateStatus(null)
  }, [token])

  const publicApi = useMemo<StreamApi>(() => ({ status: publicStatus, subscribe: subscribePublic }), [publicStatus, subscribePublic])
  const privateApi = useMemo<StreamApi>(() => ({ status: token === null ? null : privateStatus, subscribe: subscribePrivate }), [token, privateStatus, subscribePrivate])

  return (
    <PublicStreamContext.Provider value={publicApi}>
      <PrivateStreamContext.Provider value={privateApi}>{children}</PrivateStreamContext.Provider>
    </PublicStreamContext.Provider>
  )
}

/** 两条连接里较差的那个状态；null = 当前页面没有用到实时连接。顶栏的连接指示与全站提示条读它。 */
export function useConnectionStatus(): ConnectionStatus | null {
  const statuses = [usePublicStream().status, usePrivateStream().status].filter((s): s is ConnectionStatus => s !== null)
  if (statuses.length === 0) return null
  if (statuses.includes('reconnecting')) return 'reconnecting'
  if (statuses.includes('connecting')) return 'connecting'
  return 'connected'
}

/**
 * 订阅一条流上的若干频道，组件卸载时退订；channels 变了只发差量。listener 可以每次渲染都是新对象，取最新的。
 * 用法见 web/README-features.md「如何订阅频道」。
 */
export function useChannels(stream: StreamApi, channels: readonly string[], listener: StreamListener): void {
  const latest = useRef(listener)
  latest.current = listener
  const sub = useRef<Subscription | null>(null)
  const key = channels.join('\n')
  const subscribe = stream.subscribe
  // 订阅跟着 subscribe 走（换登录时它会变）；频道变了只发差量；频道为空就不占着连接
  useEffect(() => () => {
    sub.current?.close()
    sub.current = null
  }, [subscribe])
  useEffect(() => {
    const wanted = key === '' ? [] : key.split('\n')
    if (wanted.length === 0) {
      sub.current?.close()
      sub.current = null
    } else if (sub.current === null) {
      sub.current = subscribe(wanted, {
        onFrame: (f) => latest.current.onFrame?.(f),
        onRaw: (v) => latest.current.onRaw?.(v),
        onOpen: (i) => latest.current.onOpen?.(i),
        onBadFrame: (e) => latest.current.onBadFrame?.(e),
        onScopeDenied: () => latest.current.onScopeDenied?.(),
      })
    } else {
      sub.current.setChannels(wanted)
    }
  }, [subscribe, key])
}
