// 一条连接、多个订阅者：页面按频道订阅、离开时退订（规划 7.2）。连接生命周期在 api/ws.ts 的 WsClient 里，
// 这里只管「谁订了哪些频道」与「把帧分给谁」。
//  - 第一个订阅者出现才建连接（没人用实时数据的页面不连）；
//  - 最后一个订阅者离开后连接再留一小会儿（LINGER_MS）：换页面不至于断了又连；
//  - 每个订阅者都收到这条连接上的全部帧，自己按频道、合约挑（现有代码就是这样写的）；
//  - 后来的订阅者：连接已经连上时立刻收到一次 onOpen；它要的频道若已被别人订着，服务端不会再推首帧快照，
//    所以首份数据要在 onOpen 里用 HTTP 取（见 README-features.md 第 7 节）。
import type { ConnectionStatus, WsClient } from '../../api/ws'
import type { WsFrame } from '../../api/types'

export interface StreamListener {
  /** fromWire 认识的帧（盘口、成交、最优档、委托、成交回报、错误…）。 */
  onFrame?: (frame: WsFrame) => void
  /** 帧的原始 JSON 值：account、positions、platform 这些频道用各自的解码器解。 */
  onRaw?: (value: unknown) => void
  /** 每次连上（含重连）。重连后要不要用 HTTP 对账见规划 7.2。 */
  onOpen?: (info: { reconnect: boolean }) => void
  onBadFrame?: (err: Error) => void
  /** 私有连接：令牌有效但账户没有读取权限（2015），连接已停。 */
  onScopeDenied?: () => void
}

export interface Subscription {
  /** 换一组频道（切合约、切周期）：只发差量。 */
  setChannels: (channels: readonly string[]) => void
  /** 退订并不再收帧。 */
  close: () => void
}

export interface StreamApi {
  /** 连接状态；null = 现在没人用这条连接（或未登录）。 */
  status: ConnectionStatus | null
  subscribe: (channels: readonly string[], listener: StreamListener) => Subscription
}

export const LINGER_MS = 3000

/** 建连接用的回调：Hub 把 WsClient 的事件接到自己的分发上。 */
export interface HubSink {
  onFrame: (frame: WsFrame) => void
  onRaw: (value: unknown) => void
  onOpen: (info: { reconnect: boolean }) => void
  onBadFrame: (err: Error) => void
  onStatus: (status: ConnectionStatus) => void
}

export class Hub {
  private readonly entries = new Map<object, { channels: readonly string[]; listener: StreamListener }>()
  private client: WsClient | null = null
  private linger: ReturnType<typeof setTimeout> | null = null
  private disposed = false
  /** 连接最近一次报的状态；没有连接时为 null。新来的订阅者要靠它知道连接现在怎样。 */
  private last: ConnectionStatus | null = null
  /** 这条连接因权限不足（2015）停了：后来的订阅者也要被告知，否则它只会一直看到「连接中」。 */
  private denied = false
  private readonly make: (sink: HubSink) => WsClient
  private readonly onStatus: (status: ConnectionStatus | null) => void

  /** make：建一个还没 start 的 WsClient；onStatus：状态变化（null = 不再使用）。 */
  constructor(make: (sink: HubSink) => WsClient, onStatus: (status: ConnectionStatus | null) => void) {
    this.make = make
    this.onStatus = onStatus
  }

  subscribe(channels: readonly string[], listener: StreamListener): Subscription {
    const key = {}
    const entry = { channels, listener }
    if (this.disposed) return { setChannels: () => undefined, close: () => undefined }
    this.entries.set(key, entry)
    if (this.linger !== null) {
      clearTimeout(this.linger)
      this.linger = null
    }
    if (this.client === null) {
      this.client = this.make({
        onFrame: (f) => this.each((l) => l.onFrame?.(f)),
        onRaw: (v) => this.each((l) => l.onRaw?.(v)),
        onOpen: (info) => this.each((l) => l.onOpen?.(info)),
        onBadFrame: (e) => this.each((l) => l.onBadFrame?.(e)),
        // 没有订阅者（连接只是在留守）时不往外报：没用实时数据的页面不该看到「重连中」
        onStatus: (s) => {
          this.last = s
          if (!this.disposed && this.entries.size > 0) this.onStatus(s)
        },
      })
      this.client.setChannels(this.union())
      this.client.start()
    } else {
      this.client.setChannels(this.union())
      // 接上一条已有的连接（别人在用，或刚退订还在留守）：把它现在的状态补报出来，
      // 并且已经连上的话给这个订阅者补一次 onOpen——它据此去取自己的首份数据
      if (this.last !== null) this.onStatus(this.last)
      if (this.last === 'connected') listener.onOpen?.({ reconnect: false })
      if (this.denied) listener.onScopeDenied?.()
    }
    return {
      setChannels: (next) => {
        if (!this.entries.has(key)) return
        entry.channels = next
        this.client?.setChannels(this.union())
      },
      close: () => {
        if (!this.entries.delete(key) || this.disposed) return
        this.client?.setChannels(this.union())
        if (this.entries.size === 0) {
          this.onStatus(null)
          this.linger = setTimeout(() => this.stop(), LINGER_MS)
        }
      },
    }
  }

  /** 通知全部订阅者：权限不足，连接已停。 */
  scopeDenied(): void {
    this.denied = true
    this.each((l) => l.onScopeDenied?.())
  }

  /** 当前的连接（私有连接的登录失败处理要直接停、启它）。 */
  current(): WsClient | null {
    return this.client
  }

  private stop(): void {
    if (this.linger !== null) clearTimeout(this.linger)
    this.linger = null
    this.client?.stop()
    this.client = null
    this.last = null
    this.denied = false
  }

  /** 提供者卸载、或换了登录：立刻断开，之后的订阅与退订都不再起作用。 */
  dispose(): void {
    this.disposed = true
    this.stop()
    this.entries.clear()
  }

  private union(): string[] {
    const all = new Set<string>()
    for (const e of this.entries.values()) for (const c of e.channels) all.add(c)
    return [...all]
  }

  private each(fn: (l: StreamListener) => void): void {
    // 分发途中订阅者可能退订：先拷一份
    for (const e of [...this.entries.values()]) fn(e.listener)
  }
}
