import { rust } from '../../api/rust/http'
import { maxBookAgeUs } from '../../api/rust/protocol'
// 交易页里盘口、最新价、最优买卖价的活状态，建在公共行情流（Streams.tsx）之上；经 trade/LegacyLive.tsx 交给行情包的格子。
// 只管公共行情连接上的数据（盘口、成交、最优档）。K 线图与最近成交有各自的取数（features/market/useKlines.ts、useTrades.ts）。委托、成交、账户、仓位与它们的推送反馈归交易包
// （features/trade/tradeData.tsx）；私有连接由 Streams.tsx 持有，这里只读它的状态，用来给出「较差的那个连接状态」。
import { useEffect, useRef, useState } from 'react'
import * as api from '../../api'
import { applyDepthFrame, applyFetchedSnapshot, fetchFailed, initialDepth, type DepthState, type Step } from './depthSync'
import type { TopOfBook, WsFrame } from '../../api/types'
import type { ConnectionStatus } from '../../api/ws'
import { copyForCode } from '../../shared/errors/errors'
import { i18n } from '../../shared/i18n'
import type { Subscription } from './hub'
import { usePrivateStream, usePublicStream } from './Streams'

/** 行情条订阅的统计频道：它们的订阅错误由行情包按能力处理，不进通用错误条。 */
const STATS_CHANNEL = /^(ticker|mark|index|funding)\./

const scopeDeniedMessage = () => i18n.t('live.scopeDenied')

export function describeError(e: unknown): string {
  if (e instanceof api.ApiError) return e.message
  return e instanceof Error ? e.message : String(e)
}

export interface Live {
  status: ConnectionStatus
  depth: DepthState
  /** 最新价：本合约最近一笔成交；还没收到成交时用最近一根 1 分钟 K 线的收盘价打底。 */
  lastPrice: bigint | null
  tob: TopOfBook | null
  /** 最近一次后台请求/解帧的错误；null 表示没有。 */
  error: string | null
}

/** token 为 null = 未登录：只连行情连接，不取委托与成交（行情不登录可看，规划 6.1）。 */
export function useLive(token: string | null, symbol: string, onAuthLost: () => void): Live {
  const [depth, setDepth] = useState<DepthState>(initialDepth)
  const [seedPrice, setSeedPrice] = useState<bigint | null>(null)
  const [tradeLast, setTradeLast] = useState<bigint | null>(null)
  const [tob, setTob] = useState<TopOfBook | null>(null)
  const [error, setError] = useState<string | null>(null)

  const symbolRef = useRef(symbol)
  const depthRef = useRef<DepthState>(depth)
  const marketSub = useRef<Subscription | null>(null) // the market data subscription
  const publicStream = usePublicStream()
  const privateStream = usePrivateStream()
  const subscribePublic = publicStream.subscribe
  const authLostRef = useRef(onAuthLost)
  authLostRef.current = onAuthLost
  const actionsRef = useRef({ refreshAll: () => {} })

  useEffect(() => {
    let alive = true

    // 请求层（api.ts）得 2009 时已经单飞刷新并重放过一次：还能抛到这里的 2009 = 刷新也不认，真的丢了登录。
    const isAuthLost = (e: unknown) => e instanceof api.ApiError && e.envelope?.errCode === 2009
    const fail = (e: unknown) => {
      if (!alive) return
      if (isAuthLost(e)) {
        authLostRef.current()
        return
      }
      if (api.isScopeDenied(e)) { // 令牌有效：不刷新、不登出，只提示
        setError(scopeDeniedMessage())
        return
      }
      setError(describeError(e))
    }
    const run = (p: Promise<void>) => {
      p.catch(fail)
    }

    // 打底的最新价：连上（含重连）和换合约时取一次最近一根 1 分钟 K 线的收盘价，之后的最新价来自成交帧
    const loadSeed = async () => {
      const sym = symbolRef.current
      // 不带时间参数时取最新的 limit 根（market-data.md）：只要最后一根
      const ks = await api.getKlines(sym, '1m', { limit: 1 })
      if (!alive || symbolRef.current !== sym) return
      setSeedPrice(ks.at(-1)?.close ?? null)
    }
    // 深度：初始盘口靠订阅后服务端推的快照；REST 快照只用于断档重同步，
    // 由 depthSync 保证同一时刻最多一个在飞，且拉取期间到达的增量会被缓冲重放而不是丢弃。
    const commit = (step: Step) => {
      if (step.state !== depthRef.current) {
        depthRef.current = step.state
        setDepth(step.state)
      }
      if (step.fetch) run(fetchDepth(symbolRef.current))
    }
    let expire: ReturnType<typeof setTimeout> | undefined
    const applyDepth = (f: Extract<WsFrame, { kind: 'depth' }>) => {
      if (f.symbol !== symbolRef.current) return
      commit(applyDepthFrame(depthRef.current, f))
      if (rust) {
        clearTimeout(expire)
        const bid=f.delta.bids[0],ask=f.delta.asks[0]
        setTob({symbol:f.symbol,bidPrice:bid?.price??0n,bidQty:bid?.qty??0n,askPrice:ask?.price??0n,askQty:ask?.qty??0n,depthSeq:f.depthSeq,tsNs:f.event.tsNs})
        expire=setTimeout(()=>{
          setTob(null)
          depthRef.current=initialDepth()
          setDepth(depthRef.current)
        },Math.max(0, globalThis.Number((f.depthSeq+maxBookAgeUs)/1000n)-Date.now()))
      }
    }
    const fetchDepth = async (sym: string) => {
      try {
        const f = await api.getDepth(sym)
        if (!alive || symbolRef.current !== sym) return
        commit(applyFetchedSnapshot(depthRef.current, f))
      } catch (e) {
        if (alive && symbolRef.current === sym) {
          depthRef.current = fetchFailed(depthRef.current)
          setDepth(depthRef.current)
        }
        throw e
      }
    }

    actionsRef.current = {
      refreshAll: () => run(loadSeed()),
    }

    const onFrame = (f: WsFrame) => {
      switch (f.kind) {
        case 'depth':
          applyDepth(f)
          break
        case 'trade':
          if (f.symbol === symbolRef.current) {
            setTradeLast(f.trade.price)
          }
          break
        case 'tob':
          if (f.symbol === symbolRef.current) setTob(f.tob)
          break
        case 'error':
          // 行情条自己的四个频道（行情包按 7.4 处理「没开」）不进这里；别的错误显示本站文案，服务端原文不直接显示
          if (f.channel !== null && STATS_CHANNEL.test(f.channel)) break
          setError(`${copyForCode(f.envelope.errCode) ?? i18n.t('errors:generic')}（${f.envelope.errCode}${f.channel ? ` · ${f.channel}` : ''}）`)
          break
        // 委托、成交、下单失败这些私有流的帧不会到这里（私有流不归本钩子订阅）；列在这里是为了 switch 穷尽
        case 'sendFailed':
        case 'order':
        case 'fill':
        case 'session':
          break
        case 'subscribed':
        case 'unsubscribed':
        case 'unknown':
          break
      }
    }
    const onBadFrame = (e: Error) => alive && setError(i18n.t('live.badFrame', { message: e.message }))
    // Two connections (MDS plan M3): market data from the public gateway, orders and fills from the
    // private gateway. Both are owned by the stream contexts; this hook subscribes to the market channels only.
    const market = subscribePublic(marketChannelsFor(symbolRef.current), {
      // 每次连上（含重连）都重取打底价；深度由订阅后的快照帧重同步
      onOpen: () => run(loadSeed()),
      onBadFrame,
      onFrame,
    })
    marketSub.current = market

    return () => {
      alive = false
      clearTimeout(expire)
      market.close()
      marketSub.current = null
    }
  }, [token, subscribePublic])

  useEffect(() => {
    symbolRef.current = symbol
    const fresh = initialDepth()
    depthRef.current = fresh
    setDepth(fresh)
    setSeedPrice(null)
    setTradeLast(null)
    setTob(null)
    marketSub.current?.setChannels(marketChannelsFor(symbol))
    actionsRef.current.refreshAll()
  }, [symbol])

  // The status shown is the worse of the two connections; without a login there is no private one.
  const statuses: ConnectionStatus[] = [publicStream.status ?? 'connecting', token === null ? 'connected' : privateStream.status ?? 'connecting']
  const status: ConnectionStatus = statuses.includes('reconnecting') ? 'reconnecting' : statuses.includes('connecting') ? 'connecting' : 'connected'
  return {
    status,
    depth,
    lastPrice: tradeLast ?? seedPrice,
    tob,
    error,
  }
}

/** The market data channels of a symbol, on the public gateway connection. */
export function marketChannelsFor(symbol: string): string[] {
  return [`depth.${symbol}`, `trades.${symbol}`, `tob.${symbol}`]
}
