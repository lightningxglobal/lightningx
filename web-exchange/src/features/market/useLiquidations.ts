import { useState } from 'react'
import type { Dec } from '../../api/market'
import { useChannels, usePublicStream } from '../../app/streams/Streams'
import { parseWireDecimal } from '../../shared/format/fixed'

const LIMIT = 25

export interface Liquidation {
  eventId: string
  side: 'SIDE_BUY' | 'SIDE_SELL'
  qty: Dec
  price: Dec
  tsNs: bigint
}

interface View {
  symbol: string
  rows: Liquidation[]
  status: 'loading' | 'live' | 'stale' | 'off'
  gap: boolean
  wasLive: boolean
}

const emptyView = (symbol: string): View => ({ symbol, rows: [], status: 'loading', gap: false, wasLive: false })

function object(value: unknown): Record<string, unknown> | undefined {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return undefined
  return value as Record<string, unknown>
}

function decimal(value: unknown): Dec | undefined {
  if (typeof value !== 'string' || value.length > 40 || !/^\d+(?:\.\d+)?$/.test(value)) return undefined
  try {
    const parsed = parseWireDecimal(value)
    const dot = value.indexOf('.')
    return parsed > 0n ? { value: parsed, scale: dot < 0 ? 0 : value.length - dot - 1 } : undefined
  } catch {
    return undefined
  }
}

function readLiquidation(value: unknown, symbol: string): Liquidation | undefined {
  const data = object(value)
  if (data === undefined || Object.keys(data).length !== 6 || data.symbol !== symbol) return undefined
  const { event_id: eventId, side, ts_ns: time } = data
  if (typeof eventId !== 'string' || !/^[A-Za-z0-9_-]{1,128}$/.test(eventId) ||
    (side !== 'SIDE_BUY' && side !== 'SIDE_SELL') || typeof time !== 'string' || !/^\d{1,19}$/.test(time)) return undefined
  const price = decimal(data.price)
  const qty = decimal(data.qty)
  const tsNs = BigInt(time)
  if (price === undefined || qty === undefined || tsNs <= 0n || tsNs > 9_223_372_036_854_775_807n) return undefined
  return { eventId, side, qty, price, tsNs }
}

export function useLiquidations(symbol: string): View {
  const stream = usePublicStream()
  const [state, setState] = useState(() => emptyView(symbol))
  const channel = `liquidations.${symbol}`
  const update = (change: (view: View) => View) => {
    setState((view) => change(view.symbol === symbol ? view : emptyView(symbol)))
  }

  useChannels(stream, [channel], {
    onOpen: ({ reconnect }) => {
      if (reconnect) update((view) => view.wasLive ? { ...view, status: 'stale', gap: true } : view)
    },
    onRaw: (value) => {
      const frame = object(value)
      if (frame?.channel !== channel) return
      switch (frame.type) {
        case 'liquidation': {
          const row = readLiquidation(frame.data, symbol)
          if (row === undefined) return
          update((view) => view.rows.some((existing) => existing.eventId === row.eventId)
            ? view
            : { ...view, status: 'live', wasLive: true, rows: [row, ...view.rows].slice(0, LIMIT) })
          break
        }
        case 'stale':
          update((view) => ({ ...view, status: 'stale' }))
          break
        case 'resumed':
          update((view) => ({ ...view, status: 'live', wasLive: true }))
          break
        case 'gap':
          if (object(frame.data)?.reason === 'coverage_lost') update((view) => ({ ...view, gap: true, status: 'stale' }))
          break
        case 'error':
          update((view) => ({ ...view, status: 'off' }))
          break
      }
    },
  })
  if (state.symbol !== symbol) {
    const fresh = emptyView(symbol)
    setState(fresh)
    return fresh
  }
  return stream.status === 'reconnecting' && state.wasLive ? { ...state, status: 'stale' } : state
}
