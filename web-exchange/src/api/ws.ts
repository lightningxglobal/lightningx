import { rust } from './rust/http'
import { dispatchMarket } from './rust/market'
// WS 客户端：订阅/退订、指数退避重连、按 (channel, type) 解帧并分发、连接状态回调。
// 解帧（含「确认帧不是数据帧」）在 fromWire.ts 的 wsFrameFromWire 里，这里只管连接生命周期。
import { MARKET, V1 } from '../apiPaths'
import { wsFrameFromWire } from './fromWire'
import type { WsFrame } from './types'

export type ConnectionStatus = 'connecting' | 'connected' | 'reconnecting'

/** 只列出本客户端用到的 WebSocket 部分，测试里用替身实现它。 */
/** 一条订阅／退订消息最多的频道数；每连接最多的订阅数（公共行情网关的限制，见 docs/web-api/websocket-public.md）。 */
export const MAX_CHANNELS_PER_MESSAGE = 14
export const MAX_SUBSCRIPTIONS = 64

export interface SocketLike {
  onopen: ((ev: unknown) => void) | null
  onmessage: ((ev: { data: unknown }) => void) | null
  onclose: ((ev: unknown) => void) | null
  onerror: ((ev: unknown) => void) | null
  send(data: string): void
  close(): void
}

export interface WsClientOptions {
  /** 每次（重）连都重新取，token 可能变。 */
  url: () => string
  createSocket?: (url: string) => SocketLike
  /**
   * 登录帧要带的令牌，每次（重）连都重新取。可以返回 Promise（令牌快到期要先刷新）：
   * 解析为 null = 登录失败（回登录页）；reject = 暂时取不到（当作一次断线，退避重连，不登出）。
   */
  loginToken?: () => string | null | Promise<string | null>
  /** errCode：服务端登录错误帧里的 err_code（本地就失败、没有令牌时为 undefined）。 */
  onLoginFailed?: (errCode?: number) => void
  onFrame: (frame: WsFrame) => void
  /**
   * 每个数据帧解析成 JSON 之后、解码之前的原值（登录应答与带令牌的 session 续期帧除外）。给 fromWire 不认识的频道用
   * （account、positions、platform 的帧由各自的解码器解，见 api/accountRead.ts、api/platform.ts）。
   */
  onRaw?: (value: unknown) => void
  onStatus: (status: ConnectionStatus) => void
  /** 每次连上（含重连）都会调；重连后调用方要用 REST 补一遍断线期间漏掉的。 */
  onOpen?: (info: { reconnect: boolean }) => void
  /** 收到解不开的帧。不会让连接掉线，也不会当成数据。 */
  onBadFrame?: (err: Error, raw: unknown) => void
  /**
   * 这一次连接没连上就关了（握手被拒或网络不通）。浏览器不给握手的 HTTP 状态：401 与断网看起来一样，
   * 调用方要分辨就自己用 REST 问一次（E29）。重连照常排期，不受它影响。
   */
  onHandshakeFailed?: () => void
  initialDelayMs?: number
  maxDelayMs?: number
}

function validLoginExpiry(value: string): boolean {
  const match = /^(\d{4}-\d{2}-\d{2})T([01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/.exec(value)
  if (!match) return false
  // A calendar-impossible date (02-30) either fails to parse or rolls over to another day.
  const day = Date.parse(`${match[1]}T00:00:00Z`)
  if (!Number.isFinite(day) || new Date(day).toISOString().slice(0, 10) !== match[1]) return false
  const expires = Date.parse(value)
  return Number.isFinite(expires) && expires > Date.now()
}

export class WsClient {
  private readonly opts: WsClientOptions
  private socket: SocketLike | null = null
  private timer: ReturnType<typeof setTimeout> | null = null
  private attempt = 0
  private stopped = true
  private everOpened = false
  private wanted = new Set<string>()
  private sent = new Set<string>()

  constructor(opts: WsClientOptions) {
    this.opts = opts
  }

  start(): void {
    if (!this.stopped) return
    this.stopped = false
    this.everOpened = false
    this.attempt = 0
    this.opts.onStatus('connecting')
    this.open()
  }

  stop(): void {
    this.stopped = true
    if (this.timer !== null) clearTimeout(this.timer)
    this.timer = null
    const s = this.socket
    this.socket = null
    if (s) {
      s.onopen = s.onmessage = s.onclose = s.onerror = null
      s.close()
    }
    this.sent.clear()
  }

  /** 设定想要的频道全集；已连上时只发差量。 */
  setChannels(channels: string[]): void {
    const next = new Set(channels)
    const drop = [...this.wanted].filter((c) => !next.has(c))
    if (rust) {
      const mapped = channels.filter(c => /^(depth|ticker|trades|kline|mark|index|funding)\./.test(c)).map(c => c.replace(/^(mark|index)\./, 'prices.').replace(/^(kline\.[^.]+)\.1m$/, '$1'))
      next.clear()
      for (const name of mapped) next.add(name)
      drop.splice(0, drop.length, ...[...this.wanted].filter(c => !next.has(c)))
    }
    this.wanted = next
    if (this.isOpen()) {
      const gone = drop.filter((c) => this.sent.has(c))
      for (const c of gone) this.sent.delete(c)
      this.sendBatched('unsubscribe', gone)
      this.flushSubscribe()
    }
  }

  private isOpen(): boolean {
    return this.socket !== null && this.opened
  }
  private opened = false

  private open(): void {
    const create = this.opts.createSocket ?? ((u: string) => new WebSocket(u) as unknown as SocketLike)
    const s = create(this.opts.url())
    this.socket = s
    if (rust && s instanceof WebSocket) s.binaryType = 'arraybuffer'
    this.opened = false
    let transportOpen = false
    s.onopen = () => {
      if (s !== this.socket || this.stopped) return
      transportOpen = true
      if (this.opts.loginToken) {
        const got = this.opts.loginToken()
        if (typeof got === 'string' || got === null) this.sendLogin(s, got)
        else got.then(
          (token) => this.sendLogin(s, token),
          () => {
            if (s !== this.socket || this.stopped) return
            s.onopen = s.onmessage = s.onclose = s.onerror = null
            s.close()
            this.lost()
          },
        )
        return
      }
      this.connected()
    }
    s.onmessage = (ev) => { if (s === this.socket && !this.stopped) {
      if (!rust) this.handle(ev.data)
      else try { dispatchMarket(ev.data as ArrayBuffer,this.opts) }
      catch (e) { this.opts.onBadFrame?.(e as Error,ev.data) }
    } }
    s.onclose = () => {
      if (s !== this.socket || this.stopped) return
      const failed = !transportOpen
      this.lost()
      if (failed && !this.stopped) this.opts.onHandshakeFailed?.()
    }
    // onerror 之后浏览器必定再触发 onclose，重连只在 onclose 里做，避免重复排期
    s.onerror = () => undefined
  }

  private sendLogin(s: SocketLike, token: string | null): void {
    if (s !== this.socket || this.stopped) return
    if (!token) { this.stop(); this.opts.onLoginFailed?.(); return }
    s.send(JSON.stringify({ op: 'login', req_id: 'login', token }))
  }

  private connected(): void {
    this.opened = true
    const reconnect = this.everOpened
    this.everOpened = true
    this.attempt = 0
    this.sent.clear()
    this.opts.onStatus('connected')
    this.flushSubscribe()
    this.opts.onOpen?.({ reconnect })
  }

  private handle(raw: unknown): void {
    let frame: WsFrame
    try {
      if (typeof raw !== 'string') throw new Error('收到非文本帧')
      const value: unknown = JSON.parse(raw)
      if (this.opts.loginToken && !this.opened && value !== null && typeof value === 'object') {
        const msg = value as Record<string, unknown>
        if (msg.op === 'login' && msg.req_id === 'login') {
          if (msg.type === 'error') { this.stop(); this.opts.onLoginFailed?.(typeof msg.err_code === 'number' ? msg.err_code : undefined); return }
          if (msg.type === 'ack' && msg.data !== null && typeof msg.data === 'object') {
            const data = msg.data as Record<string, unknown>
            if (typeof data.account === 'string' && data.account !== '' && typeof data.expires_at === 'string' && validLoginExpiry(data.expires_at)) { this.connected(); return }
          }
        }
      }
      // 续期帧带着新令牌：只交给连接的持有者（经 onFrame 的 session 帧），不散给各个订阅者
      if (!(value !== null && typeof value === 'object' && (value as Record<string, unknown>).type === 'session')) this.opts.onRaw?.(value)
      frame = wsFrameFromWire(value)
    } catch (e) {
      this.opts.onBadFrame?.(e instanceof Error ? e : new Error(String(e)), raw)
      return
    }
    this.opts.onFrame(frame)
  }

  private lost(): void {
    if (this.stopped) return
    this.socket = null
    this.opened = false
    this.sent.clear()
    this.opts.onStatus('reconnecting')
    const base = this.opts.initialDelayMs ?? 500
    const max = this.opts.maxDelayMs ?? 5000
    const delay = Math.min(max, base * 2 ** this.attempt)
    this.attempt += 1
    this.timer = setTimeout(() => {
      this.timer = null
      if (!this.stopped) this.open()
    }, delay)
  }

  /**
   * 把想要而还没订的频道发出去。服务端的限制（websocket-public.md）：一条订阅消息最多 14 个频道（超出整条被拒），
   * 每连接最多 64 个订阅。所以：每条消息最多 MAX_CHANNELS_PER_MESSAGE 个，已订的总数不超过 MAX_SUBSCRIPTIONS；
   * 放不下的留在 wanted 里，等别的频道退订腾出名额（setChannels 里的退订之后）再发。
   */
  private flushSubscribe(): void {
    const room = Math.max(0, MAX_SUBSCRIPTIONS - this.sent.size)
    const fresh = [...this.wanted].filter((c) => !this.sent.has(c)).slice(0, room)
    if (fresh.length === 0) return
    for (const c of fresh) this.sent.add(c)
    this.sendBatched('subscribe', fresh)
  }

  private sendBatched(op: 'subscribe' | 'unsubscribe', channels: string[]): void {
    for (let i = 0; i < channels.length; i += MAX_CHANNELS_PER_MESSAGE) this.sendOp(op, channels.slice(i, i + MAX_CHANNELS_PER_MESSAGE))
  }

  private sendOp(op: 'subscribe' | 'unsubscribe', channels: string[]): void {
    this.socket?.send(JSON.stringify(rust ? { type:op, channels } : { op, channels }))
  }
}

/**
 * 私有连接（orders、fills）：连私有网关。浏览器 WebSocket 连接后用登录帧认证。
 * 路径相对当前页面，dev 由 Vite 代理。
 */
export function wsUrl(loc: { protocol: string; host: string }, token: string | null): string {
  const scheme = loc.protocol === 'https:' ? 'wss' : 'ws'
  void token
  return `${scheme}://${loc.host}${V1}/ws`
}

/**
 * 行情连接（depth、trades、tob）：连公共行情网关，不带 token。路径与私有连接分开，
 * 部署时按路径把它分到公共行情网关（MDS 计划 M3）；单进程 matchd 两条路径都提供。
 */
export function marketWsUrl(loc: { protocol: string; host: string }): string {
  const scheme = loc.protocol === 'https:' ? 'wss' : 'ws'
  return rust ? `${scheme}://${loc.host}/api/pub/v1/ws` : `${scheme}://${loc.host}${MARKET}/ws`
}
