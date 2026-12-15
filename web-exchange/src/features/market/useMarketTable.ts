// /markets 的数据（真数据）：首屏 REST 取一次全部合约的 24 小时行情，之后听 ticker.{symbol} 的推送，不轮询（7.2）。
// 订阅受公共行情网关限制：一条消息最多 14 个频道（api/ws.ts 已按 14 分批发送），每连接最多 64 个订阅。
// 规则：合约不多（每个合约 3 个频道：ticker、mark、funding，合计不超过 MAX_TABLE_CHANNELS）时全订，标记价与资金费率列才有数据；
// 合约多时只订前 MAX_TABLE_CHANNELS 个合约的 ticker，其余合约只有首屏 REST 的快照、不随推送更新；标记价、资金费率列「有数据才显示」所以此时不出现。
import { useEffect, useMemo, useRef, useState } from 'react'
import { rust } from '../../api/rust/http'
import { getAllTickers, marketFrameFromWire, type MarketKind } from '../../api/market'
import type { SymbolInfo } from '../../api/types'
import { useChannels, usePublicStream } from '../../app/streams/Streams'
import { isChannelNotEnabled, isNotEnabled, markCapability, useCapability, withCapability } from '../../shared/errors/capability'
import { initialStats, type MarketStats, type Part } from './useMarketStats'

/** 市场列表最多占用的订阅数（每连接上限 64，留出余量给同一连接上别的订阅）。 */
export const MAX_TABLE_CHANNELS = 48

export function channelsForTable(symbols: readonly SymbolInfo[], withTicker: boolean, markAndFunding = true): string[] {
  const all = markAndFunding && symbols.length * 3 <= MAX_TABLE_CHANNELS
  const kinds: MarketKind[] = all ? ['ticker', 'mark', 'funding'] : ['ticker']
  const shown = all ? symbols : symbols.slice(0, MAX_TABLE_CHANNELS)
  return shown.flatMap((s) => kinds.filter((k) => k !== 'ticker' || withTicker).map((k) => `${k}.${s.symbol}`))
}

const OFF: Part<never> = { status: 'off' }
const STALE: Part<never> = { status: 'stale' }

/** markAndFunding：要不要订标记价与资金费率（只有显示这两列的页面才要；首页只要 ticker 就传 false）。 */
export function useRealMarketTable(symbols: readonly SymbolInfo[], enabled: boolean, markAndFunding = true): Map<string, MarketStats> {
  const [table, setTable] = useState<Map<string, MarketStats>>(new Map())
  const stream = usePublicStream()
  const publicMarket = useCapability('public-market')
  // 每个合约的 ticker 推送计数：快照比推送晚到时，只有那个合约的快照作废，别的照收
  const pushed = useRef(new Map<string, number>())
  const names = symbols.map((s) => s.symbol).join(',')

  const put = (symbol: string, kind: MarketKind, p: Part<never> | Part<unknown>) =>
    setTable((m) => {
      const next = new Map(m)
      next.set(symbol, { ...(m.get(symbol) ?? initialStats()), [kind]: p } as MarketStats)
      return next
    })

  useEffect(() => {
    if (!enabled || symbols.length === 0) return
    let alive = true
    const seen = new Map(pushed.current)
    withCapability('public-market', () => getAllTickers()).then(
      (rows) => {
        if (!alive) return
        for (const r of rows) {
          if ((pushed.current.get(r.symbol) ?? 0) !== (seen.get(r.symbol) ?? 0)) continue
          put(r.symbol, 'ticker', r.ticker === null ? STALE : { status: 'ok', value: r.ticker })
        }
      },
      (e: unknown) => {
        if (!alive) return
        for (const s of symbols) put(s.symbol, 'ticker', isNotEnabled(e) ? OFF : STALE)
      },
    )
    return () => { alive = false }
  }, [names, enabled])

  const expiries = useRef(new Map<string, ReturnType<typeof setTimeout>>())
  useEffect(() => () => {
    for (const id of expiries.current.values()) clearTimeout(id)
    expiries.current.clear()
  }, [])
  const channels = enabled ? channelsForTable(symbols, publicMarket !== 'unavailable', markAndFunding) : []
  useEffect(() => {
    const visible = new Set(symbols.map((s) => s.symbol))
    const subscribed = new Set(channels)
    for (const [key, timer] of expiries.current) {
      if (!subscribed.has(key)) {
        clearTimeout(timer)
        expiries.current.delete(key)
      }
    }
    setTable((previous) => {
      const next = new Map<string, MarketStats>()
      for (const [symbol, stats] of previous) {
        if (visible.has(symbol)) next.set(symbol, subscribed.has('funding.' + symbol) ? stats : { ...initialStats(), ticker: stats.ticker })
      }
      return next
    })
  }, [enabled, names, markAndFunding])
  useChannels(stream, channels, {
    onRaw: (v) => {
      let f
      try { f = marketFrameFromWire(v) } catch { return }
      if (f === null || !symbols.some((s) => s.symbol === f.symbol)) return
      if (rust && (f.kind === 'mark' || f.kind === 'funding')) {
        const { symbol, kind } = f
        const key = kind + '.' + symbol
        clearTimeout(expiries.current.get(key))
        expiries.current.set(key, setTimeout(() => {
          if (kind === 'mark') put(symbol, 'index', STALE)
          put(symbol, kind, STALE)
        }, 3000))
      }
      if (f.kind === 'ticker') pushed.current.set(f.symbol, (pushed.current.get(f.symbol) ?? 0) + 1)
      put(f.symbol, f.kind, f.stale ? STALE : f.value === null ? STALE : { status: 'ok', value: f.value })
    },
    onFrame: (f) => {
      if (f.kind !== 'error' || f.channel === null) return
      for (const s of symbols) {
        for (const k of ['ticker', 'mark', 'funding'] as const) {
          if (!isChannelNotEnabled(f, `${k}.${s.symbol}`)) continue
          if (k === 'ticker') markCapability('public-market', 'unavailable')
          put(s.symbol, k, OFF)
        }
      }
    },
  })
  return useMemo(() => table, [table])
}
