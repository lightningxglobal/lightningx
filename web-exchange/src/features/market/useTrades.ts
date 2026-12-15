// 最近成交（盘口那一格的第二个页签）：REST 取最近 100 笔（仅公共行情网关有，没有就只从订阅之后的推送开始），
// 之后听 trades.{symbol} 的推送，按 trade_id 去重（规划 5.1、market-data.md）。
import { useEffect, useRef, useState } from 'react'
import { getTrades, type PublicTrade } from '../../api/market'
import { useChannels, usePublicStream } from '../../app/streams/Streams'
import { isNotEnabled, withCapability } from '../../shared/errors/capability'
import { backoffAsk, backoffMs } from './backoff'

export const TRADES_SHOWN = 50

export interface TradesView {
  /** 最新在前。 */
  trades: PublicTrade[]
  /** loading 首份历史还没到；ok；off 本环境没有成交历史接口（仍显示推送来的）。 */
  history: 'loading' | 'ok' | 'off' | 'error'
  /** 行情陈旧：期间可能漏了成交。 */
  stale: boolean
}

export const EMPTY_TRADES: TradesView = { trades: [], history: 'loading', stale: false }

/** 合并两份最新在前的成交：按 trade_id 去重、按编号从大到小。 */
export function mergeTrades(a: readonly PublicTrade[], b: readonly PublicTrade[], max = TRADES_SHOWN): PublicTrade[] {
  const seen = new Map<bigint, PublicTrade>()
  for (const t of [...a, ...b]) seen.set(t.tradeId, t)
  return [...seen.values()].sort((x, y) => (x.tradeId < y.tradeId ? 1 : x.tradeId > y.tradeId ? -1 : 0)).slice(0, max)
}

export function useRealTrades(symbol: string, enabled: boolean): TradesView {
  const [view, setView] = useState<TradesView>(EMPTY_TRADES)
  const [reload, setReload] = useState(0)
  const stream = usePublicStream()
  const key = useRef('')
  const retries = useRef(0)

  useEffect(() => {
    if (!enabled) return
    let alive = true
    if (key.current !== symbol) {
      key.current = symbol
      retries.current = 0
      setView(EMPTY_TRADES)
    }
    let timer: ReturnType<typeof setTimeout> | null = null
    withCapability('public-market', () => getTrades(symbol)).then(
      (rows) => { if (alive) { retries.current = 0; setView((v) => ({ ...v, trades: mergeTrades(v.trades, rows), history: 'ok' })) } },
      (e: unknown) => {
        if (!alive) return
        setView((v) => ({ ...v, history: isNotEnabled(e) ? 'off' : 'error' }))
        // 9001（数据源暂时不可用）：按 retry_after_ms 退避后自己重取（页面上同时显示错误状态），最多 5 次
        const ask = backoffAsk(e)
        if (ask !== null && retries.current < 5) {
          timer = setTimeout(() => setReload((n) => n + 1), backoffMs(ask, retries.current))
          retries.current++
        }
      },
    )
    return () => {
      alive = false
      if (timer !== null) clearTimeout(timer)
    }
  }, [symbol, enabled, reload])

  useChannels(stream, enabled ? [`trades.${symbol}`] : [], {
    onFrame: (f) => {
      if (f.kind === 'trade' && f.symbol === symbol) {
        const row: PublicTrade = { tradeId: f.trade.tradeId, price: f.trade.price, qty: f.trade.qty, takerSide: f.trade.takerSide, tsNs: f.event.tsNs }
        setView((v) => ({ ...v, trades: mergeTrades(v.trades, [row]) }))
      }
    },
    onRaw: (v) => {
      // stale / resumed 标记帧：期间可能漏了成交，恢复后重取历史补齐
      if (typeof v !== 'object' || v === null) return
      const o = v as Record<string, unknown>
      if (o['channel'] !== `trades.${symbol}`) return
      if (o['type'] === 'stale') setView((x) => ({ ...x, stale: true }))
      else if (o['type'] === 'resumed') {
        setView((x) => ({ ...x, stale: false }))
        setReload((n) => n + 1)
      }
    },
    onOpen: ({ reconnect }) => { if (reconnect) setReload((n) => n + 1) },
  })
  return view
}
