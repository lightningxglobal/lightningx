import {read,rust} from './rust/http'
import { V1 } from '../apiPaths'
import type { Dec } from './accountRead'
import { ApiError, request } from './client'

export interface AnalyticsBounds { start: string; end: string }
export interface AnalyticsCoverage {
  state: 'complete' | 'partial' | 'catching_up' | 'unavailable'
  from: string | null
  through: string | null
}

interface PnlAmounts {
  realized: Dec | null
  fees: Dec | null
  funding: Dec | null
  net: Dec | null
}

export interface HistoricalPosition extends PnlAmounts {
  id: string
  symbol: string
  asset: string
  side: 'LONG' | 'SHORT'
  openedAt: string | null
  closedAt: string
  quantity: Dec
  entry: Dec | null
  exit: Dec | null
  closeKind: string
  partial: boolean
}

export interface PositionHistoryPage {
  rows: HistoricalPosition[]
  next: string | null
  coverage: AnalyticsCoverage
}

export interface PnlDay {
  date: string
  funding: Dec | null
  net: Dec | null
  cumulative: Dec | null
  observedRealized: Dec | null
  observedCumulativeRealized: Dec | null
  equity: Dec | null
  returnPercent: Dec | null
  netCashFlow: Dec | null
}

export interface FuturesPnl {
  asset: string
  coverage: { booked: AnalyticsCoverage; equity: AnalyticsCoverage; cashFlows: AnalyticsCoverage }
  totals: PnlAmounts
  days: PnlDay[]
  symbols: (PnlAmounts & { symbol: string | null })[]
}

type WireObject = Record<string, unknown>

function object(value: unknown, label: string): WireObject {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) throw new Error(`Invalid analytics ${label}`)
  return value as WireObject
}

function string(value: unknown, label: string): string {
  if (typeof value !== 'string' || value === '') throw new Error(`Invalid analytics ${label}`)
  return value
}

function nullableString(value: unknown, label: string): string | null {
  return value === null ? null : string(value, label)
}

function validDay(day: string): boolean {
  const midnight = Date.parse(`${day}T00:00:00Z`)
  return /^\d{4}-\d{2}-\d{2}$/.test(day) && Number.isFinite(midnight) && new Date(midnight).toISOString().slice(0, 10) === day
}

function utc(value: unknown, label: string): string {
  const stamp = string(value, label)
  const millis = Date.parse(stamp)
  if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?Z$/.test(stamp) ||
      !Number.isFinite(millis) || new Date(millis).toISOString().slice(0, 19) !== stamp.slice(0, 19)) {
    throw new Error(`Invalid analytics ${label}`)
  }
  return stamp
}

function nullableUtc(value: unknown, label: string): string | null {
  return value === null ? null : utc(value, label)
}

// Analytics amounts can exceed int64 when settlements are added across a date range.
function decimal(value: string, field: string): Dec {
  if (!/^-?(0|[1-9]\d*)(\.\d{1,18})?$/.test(value)) throw new Error(`Invalid analytics ${field}`)
  const dot = value.indexOf('.')
  return { value: BigInt(value.replace('.', '')), scale: dot === -1 ? 0 : value.length - dot - 1 }
}

function amount(row: WireObject, field: string): Dec | null {
  const value = nullableString(row[field], field)
  return value === null ? null : decimal(value, field)
}

function rows<T>(value: unknown, field: string, decode: (row: WireObject) => T): T[] {
  if (!Array.isArray(value)) throw new Error(`Invalid analytics ${field}`)
  return value.map((row: unknown) => decode(object(row, field)))
}

function readCoverage(value: unknown): AnalyticsCoverage {
  const row = object(value, 'coverage')
  const state = row['state']
  if (state !== 'complete' && state !== 'partial' && state !== 'catching_up' && state !== 'unavailable') {
    throw new Error('Invalid analytics coverage state')
  }
  return { state, from: nullableUtc(row['from'], 'from'), through: nullableUtc(row['through'], 'through') }
}

function pnlAmounts(row: WireObject): PnlAmounts {
  return { realized: amount(row, 'realized_pnl'), fees: amount(row, 'fees'), funding: amount(row, 'funding_pnl'), net: amount(row, 'net_pnl') }
}

function position(row: WireObject): HistoricalPosition {
  const side = row['side']
  if (side !== 'LONG' && side !== 'SHORT') throw new Error('Invalid position direction')
  const partial = row['partial']
  if (typeof partial !== 'boolean') throw new Error('Invalid position coverage')
  return {
    ...pnlAmounts(row),
    side,
    partial,
    id: string(row['position_id'], 'position id'),
    asset: string(row['settle_asset'], 'settlement asset'),
    symbol: string(row['symbol'], 'symbol'),
    openedAt: nullableUtc(row['opened_at'], 'opening time'),
    closedAt: utc(row['closed_at'], 'closing time'),
    quantity: decimal(string(row['quantity'], 'quantity'), 'quantity'),
    entry: amount(row, 'entry_price'),
    exit: amount(row, 'exit_price'),
    closeKind: string(row['close_kind'], 'close kind'),
  }
}

const MAX_PNL_PAGES = 120
const MAX_PNL_ROWS = 20_000
const MAX_PAGE_ROWS = 200
const PNL_TIMEOUT_MS = 30_000

interface Settlement extends PnlAmounts {
  date: string
  symbol: string | null
}

export class FuturesPnlReadError extends Error {
  constructor(readonly reason: 'expired' | 'incomplete', cause?: unknown) {
    super(reason === 'expired' ? 'Futures PnL snapshot changed' : 'Futures PnL page chain is incomplete', { cause })
    this.name = 'FuturesPnlReadError'
  }
}

function settlement(row: WireObject): Settlement {
  const date = string(row['date'], 'date')
  if (!validDay(date)) throw new Error('Invalid analytics date')
  return {
    date, symbol: nullableString(row['symbol'], 'symbol'), realized: amount(row, 'realized_pnl'), fees: amount(row, 'fees'),
    funding: row['funding_pnl'] === undefined ? null : amount(row, 'funding_pnl'),
    net: row['net_pnl'] === undefined ? null : amount(row, 'net_pnl'),
  }
}

function add(a: Dec | null, b: Dec | null): Dec | null {
  if (a === null) return b
  if (b === null) return a
  const scale = Math.max(a.scale, b.scale)
  return { scale, value: a.value * 10n ** BigInt(scale - a.scale) + b.value * 10n ** BigInt(scale - b.scale) }
}

const emptyAmounts: PnlAmounts = { realized: null, fees: null, funding: null, net: null }

function mergePnl(previous: PnlAmounts | undefined, row: PnlAmounts): PnlAmounts {
  if (previous === undefined) {
    return { realized: row.realized, fees: row.fees, funding: row.funding, net: row.net }
  }
  return {
    realized: add(previous.realized, row.realized),
    fees: add(previous.fees, row.fees),
    funding: previous.funding === null || row.funding === null ? null : add(previous.funding, row.funding),
    net: previous.net === null || row.net === null ? null : add(previous.net, row.net),
  }
}

function summarizePnl(asset: string, coverage: FuturesPnl['coverage'], entries: readonly Settlement[]): FuturesPnl {
  let totals: PnlAmounts | undefined
  const dayAmounts = new Map<string, PnlAmounts>()
  const symbolAmounts = new Map<string | null, PnlAmounts>()
  for (const entry of entries) {
    symbolAmounts.set(entry.symbol, mergePnl(symbolAmounts.get(entry.symbol), entry))
    dayAmounts.set(entry.date, mergePnl(dayAmounts.get(entry.date), entry))
    totals = mergePnl(totals, entry)
  }
  let cumulativeRealized: Dec | null = null
  let cumulativeNet: Dec | null = null
  let netInterrupted = false
  const days: PnlDay[] = [...dayAmounts.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([date, amounts]) => {
    cumulativeRealized = add(cumulativeRealized, amounts.realized)
    if (cumulativeNet !== null && amounts.net === null) netInterrupted = true
    if (!netInterrupted) cumulativeNet = add(cumulativeNet, amounts.net)
    return {
      date,
      observedRealized: amounts.realized,
      observedCumulativeRealized: amounts.realized === null ? null : cumulativeRealized,
      funding: amounts.funding,
      net: amounts.net,
      cumulative: netInterrupted || amounts.net === null ? null : cumulativeNet,
      equity: null,
      returnPercent: null,
      netCashFlow: null,
    }
  })
  const symbols = [...symbolAmounts.entries()].sort(([a], [b]) => (a ?? '').localeCompare(b ?? ''))
    .map(([symbol, amounts]) => ({ symbol, ...amounts }))
  return { asset, coverage, totals: totals ?? emptyAmounts, days, symbols }
}

export async function getPositionHistory(token: string, symbol: string | undefined, bounds: AnalyticsBounds, cursor: string | null, signal?: AbortSignal): Promise<PositionHistoryPage> {
  const query = new URLSearchParams({ start_time: bounds.start, end_time: bounds.end, limit: '50' })
  if (symbol !== undefined) query.set('symbol', symbol)
  if (cursor !== null) query.set('cursor', cursor)
  const body = object(await request('GET', `${V1}/positions/history?${query}`, { token, signal }), 'position response')
  return { rows: rows(body['entries'], 'positions', position), next: nullableString(body['next_cursor'], 'cursor'), coverage: readCoverage(body['coverage']) }
}

async function getPnlPage(token: string, query: URLSearchParams, signal: AbortSignal): Promise<unknown> {
  const path = `${V1}/account/pnl?${query}`
  try {
    return await request('GET', path, { token, signal })
  } catch (error) {
    const envelope = error instanceof ApiError ? error.envelope : null
    if (envelope?.errCode !== 3014 || envelope.retry !== 'RETRY_AFTER_WAIT') throw error
    if (envelope.retryAfterMs >= BigInt(PNL_TIMEOUT_MS)) throw new FuturesPnlReadError('incomplete', error)
    signal.throwIfAborted()
    const delay = Math.max(1, JSON.parse(envelope.retryAfterMs.toString()) as number)
    await new Promise<void>((resolve, reject) => {
      const onAbort = () => {
        clearTimeout(timer)
        reject(signal.reason)
      }
      const timer = setTimeout(() => {
        signal.removeEventListener('abort', onAbort)
        resolve()
      }, delay)
      signal.addEventListener('abort', onAbort, { once: true })
    })
    return request('GET', path, { token, signal })
  }
}

export async function getFuturesPnl(token: string, asset: string, bounds: AnalyticsBounds, cancellation?: AbortSignal): Promise<FuturesPnl> {
  if(rust){
    if(asset!=='USDT')throw new Error('Unsupported settlement asset')
    const query=new URLSearchParams({start:bounds.start,end:bounds.end})
    const rows=await read<WireObject[]>('futures-pnl?'+query,token,undefined,cancellation)
    const missing:AnalyticsCoverage={state:'unavailable',from:null,through:null}
    return summarizePnl(asset,{booked:{state:'partial',from:bounds.start,through:bounds.end},cashFlows:missing,equity:missing},rows.map(settlement))
  }
  const timeout = AbortSignal.timeout(PNL_TIMEOUT_MS)
  const signal = cancellation === undefined ? timeout : AbortSignal.any([cancellation, timeout])
  const query = new URLSearchParams({ asset, start_time: bounds.start, end_time: bounds.end, limit: String(MAX_PAGE_ROWS) })
  const startDay = bounds.start.slice(0, 10)
  const endDay = bounds.end.slice(0, 10)
  const entries: Settlement[] = []
  const seenEntries = new Set<string>()
  const seenCursors = new Set<string>()
  let snapshot: string | undefined
  let coverage: FuturesPnl['coverage'] | undefined

  for (let page = 0; page < MAX_PNL_PAGES; page++) {
    try {
      signal.throwIfAborted()
      const body = object(await getPnlPage(token, query, signal), 'PnL response')
      signal.throwIfAborted()
      if (body['asset'] !== asset) throw new Error('PnL settlement asset differs from the request')
      const asOf = object(body['as_of'], 'snapshot')
      const version = string(asOf['version'], 'snapshot version')
      const postingThrough = nullableUtc(asOf['posting_through'], 'posting cutoff')
      const cut = JSON.stringify([version, postingThrough])
      if (snapshot !== undefined && cut !== snapshot) throw new FuturesPnlReadError('expired')
      snapshot = cut

      const coverageFields = object(body['coverage'], 'coverage')
      const pageCoverage = {
        booked: readCoverage(coverageFields['booked']),
        equity: readCoverage(coverageFields['equity']),
        cashFlows: readCoverage(coverageFields['cash_flows']),
      }
      if (coverage !== undefined && JSON.stringify(coverage) !== JSON.stringify(pageCoverage)) throw new FuturesPnlReadError('expired')
      coverage = pageCoverage
      const pageEntries = body['entries']
      if (!Array.isArray(pageEntries) || pageEntries.length > MAX_PAGE_ROWS || entries.length + pageEntries.length > MAX_PNL_ROWS) {
        throw new FuturesPnlReadError('incomplete')
      }
      for (const entry of rows(pageEntries, 'settlements', settlement)) {
        if (entry.date < startDay || entry.date >= endDay) {
          throw new FuturesPnlReadError('incomplete')
        }
        const key = JSON.stringify([entry.date, entry.symbol])
        if (seenEntries.has(key)) throw new FuturesPnlReadError('incomplete')
        seenEntries.add(key)
        entries.push(entry)
      }

      const cursor = nullableString(body['next_cursor'], 'cursor')
      if (cursor === null) return summarizePnl(asset, coverage, entries)
      if (seenCursors.has(cursor) || entries.length === MAX_PNL_ROWS) throw new FuturesPnlReadError('incomplete')
      seenCursors.add(cursor)
      query.set('cursor', cursor)
    } catch (error) {
      cancellation?.throwIfAborted()
      if (error instanceof FuturesPnlReadError) throw error
      const code = error instanceof ApiError ? error.envelope?.errCode : undefined
      if (code === 6010) throw new FuturesPnlReadError('expired', error)
      if (timeout.aborted || (page > 0 && code !== 2009)) throw new FuturesPnlReadError('incomplete', error)
      throw error
    }
  }
  throw new FuturesPnlReadError('incomplete')
}
