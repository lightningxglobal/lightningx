// 资产与记录包的开发用模拟后端：余额、账本流水、历史委托与成交、划转。
// 本地单进程后端没有 balance／ledger／transfer 这些读口（404/1017），完整能力只在带 accounts／ledger 的部署里（规划 8 节「模拟数据」）。
// 按接口合同的字段与错误码写；状态放内存（划转之后余额与账本跟着变），不写任何浏览器存储，整页刷新重置。
// 数据由固定种子生成（同一次打开、同一时间基准下可重现），金额全部用 bigint 与定宽字符串，不经过 number。
import { V1 } from '../apiPaths'
import { formatFixed } from '../shared/format/fixed'
import { dateFromNs } from '../shared/format/time'
import { registerMockRoute, type MockReply, type MockRequest } from './mockFetch'

// ---- 小工具 ----

function rng(seed: number): () => number {
  let a = seed
  return () => {
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

const ok = (body: unknown): MockReply => ({ status: 200, body })
const fail = (status: number, code: number, msg: string, retry = 'RETRY_NEVER'): MockReply => ({
  status,
  body: { err_code: code, err_msg: msg, retry, retry_after_ms: '0', request_id: `mock-${code}`, data: null },
})

const isoNs = (ns: bigint): string => {
  return `${dateFromNs(ns).toISOString().slice(0, 19)}.${(ns % 1_000_000_000n).toString().padStart(9, '0')}Z`
}

// ---- 资产 ----

interface AssetState {
  asset: string
  id: number
  scale: number
  /** 资金账户可用、受限；交易账户钱包余额、挂单预留、仓位保证金、未实现盈亏、待结资金费。 */
  fundingAvail: bigint
  fundingRestricted: bigint
  wallet: bigint
  reserved: bigint
  margin: bigint
  upl: bigint
  fundingAccrued: bigint
  /** 单笔划入上限（整数部分）；0 = 该资产不可划转。 */
  cap: bigint
  /** true：该资产有持仓但缺标记价（演示合同里「缺的值不出现」）。 */
  noMark?: boolean
}

const u = (v: string, scale: number): bigint => BigInt(v.replace('.', '').padEnd((v.indexOf('.') < 0 ? v.length : v.indexOf('.')) + scale, '0'))

function initialAssets(): AssetState[] {
  return [
    { asset: 'USDT', id: 1, scale: 6, fundingAvail: u('18420.5', 6), fundingRestricted: 0n, wallet: u('52310.184215', 6), reserved: u('1250', 6), margin: u('8630.4', 6), upl: u('1284.730018', 6), fundingAccrued: u('-12.4405', 6), cap: 20000n },
    { asset: 'BTC', id: 2, scale: 8, fundingAvail: u('0.4', 8), fundingRestricted: 0n, wallet: u('0.8215', 8), reserved: 0n, margin: u('0.112', 8), upl: u('-0.00312', 8), fundingAccrued: 0n, cap: 5n, noMark: true },
    { asset: 'ETH', id: 3, scale: 8, fundingAvail: u('6.25', 8), fundingRestricted: u('1', 8), wallet: u('12.4', 8), reserved: 0n, margin: 0n, upl: 0n, fundingAccrued: 0n, cap: 100n },
    { asset: 'USDC', id: 4, scale: 6, fundingAvail: u('500', 6), fundingRestricted: 0n, wallet: 0n, reserved: 0n, margin: 0n, upl: 0n, fundingAccrued: 0n, cap: 20000n },
    { asset: 'DOGE', id: 5, scale: 4, fundingAvail: u('0.0021', 4), fundingRestricted: 0n, wallet: 0n, reserved: 0n, margin: 0n, upl: 0n, fundingAccrued: 0n, cap: 0n },
  ]
}

const s = (v: bigint, scale: number): string => formatFixed(v, scale)
const max0 = (v: bigint): bigint => (v < 0n ? 0n : v)

function balanceWire(assets: AssetState[], seq: bigint, nowNs: bigint): unknown {
  const buckets = (a: AssetState) => [
    ['trading_available', a.wallet - a.reserved - a.margin],
    ['trading_reserved', a.reserved],
    ['trading_transfer_out', 0n],
    ['funding_available', a.fundingAvail],
    ['funding_restricted', a.fundingRestricted],
    ['funding_withdrawing', 0n],
    ['position_margin', a.margin],
  ] as const
  return {
    account: '57755', incarnation: '1', acct_seq: seq.toString(), event_time_ns: nowNs.toString(),
    status: [], liquidating: false, stale: false, causes: [],
    balances: assets.flatMap((a) => buckets(a).map(([bucket, amount]) => ({ asset: a.asset, asset_id: a.id, bucket, amount: s(amount, a.scale) }))),
    risk: assets.filter((a) => a.wallet !== 0n || a.margin !== 0n).map((a) => {
      const equity = a.wallet + a.upl + a.fundingAccrued
      const state = a.noMark === true ? 'unknown' : a.margin === 0n ? 'no_exposure' : 'healthy'
      return {
        asset: a.asset, asset_id: a.id, risk_state: state,
        cross_equity: s(a.noMark === true ? a.wallet : equity, a.scale), debt: s(0n, a.scale), cross_maintenance: s(a.margin / 2n, a.scale), cross_initial: s(a.margin, a.scale),
        cross_upl: s(0n, a.scale), cross_funding: s(0n, a.scale),
        // 合同：risk_state 为 unknown（缺标记价）时 free 被置 0
        free: s(a.noMark === true ? 0n : max0(equity - a.reserved - a.margin), a.scale),
        ...(state === 'healthy' ? { margin_ratio: s(a.margin * 10000n / (equity === 0n ? 1n : equity), 4) } : {}),
      }
    }),
    assets: assets.map((a) => {
      const marked = a.noMark !== true
      const marginBalance = a.wallet + a.upl + a.fundingAccrued
      const fundingTotal = a.fundingAvail + a.fundingRestricted
      return {
        asset: a.asset, asset_id: a.id,
        funding: { available: s(a.fundingAvail, a.scale), restricted: s(a.fundingRestricted, a.scale), total: s(fundingTotal, a.scale) },
        trading: {
          wallet_balance: s(a.wallet, a.scale), reserved: s(a.reserved, a.scale), position_margin: s(a.margin, a.scale), frozen: s(a.reserved + a.margin, a.scale),
          available: s(marked ? max0(marginBalance - a.reserved - a.margin) : 0n, a.scale), debt: s(0n, a.scale), risk_state: !marked ? 'unknown' : a.margin === 0n ? 'no_exposure' : 'healthy',
          // 合同：缺标记价时这几项「不出现」，不是 0
          ...(marked ? { cross_used: s(a.margin, a.scale), unrealized_pnl: s(a.upl, a.scale), funding_accrued: s(a.fundingAccrued, a.scale), margin_balance: s(marginBalance, a.scale) } : {}),
          ...(marked && a.margin !== 0n ? { cross_margin_ratio: s(a.margin * 10000n / (marginBalance === 0n ? 1n : marginBalance), 4) } : {}),
        },
        // total = 资金账户合计 + 交易账户现金（不含未实现盈亏）；equity = 资金账户合计 + margin_balance，缺标记价时不出现
        total: s(fundingTotal + a.wallet, a.scale),
        ...(marked ? { equity: s(fundingTotal + marginBalance, a.scale) } : {}),
      }
    }),
  }
}

// ---- 账本 ----

interface LedgerRow { ts: bigint; seq: bigint; idx: bigint; asset: string; account: 'trading' | 'funding'; bucket: string; type: string; amount: bigint; after: bigint | null }

function genLedger(assets: AssetState[], now: bigint): LedgerRow[] {
  const rand = rng(7)
  const usdt = assets[0] as AssetState
  const rows: LedgerRow[] = []
  let bal = usdt.wallet - usdt.reserved - usdt.margin
  let fund = usdt.fundingAvail
  let seq = 412800n
  let ts = now - 60_000_000_000n
  for (let i = 0; i < 220; i++) {
    const r = rand()
    ts -= BigInt(Math.floor(900 + rand() * 7200)) * 1_000_000_000n
    const unit = 1_000_000n
    let type = 'trade'
    let amount = BigInt(Math.floor((rand() - 0.46) * 420 * 1000)) * unit / 1000n
    const account = 'trading' as const
    const bucket = 'trading_available'
    if (i % 24 === 7) { type = 'funding'; amount = BigInt(Math.floor((rand() - 0.55) * 60 * 1000)) * unit / 1000n }
    else if (r > 0.93) { type = 'transfer'; amount = BigInt(Math.floor(200 + rand() * 1800)) * unit }
    else if (r > 0.88) { type = 'order'; amount = -BigInt(Math.floor(50 + rand() * 400)) * unit }
    if (i === 150) type = 'deposit'
    const after = account === 'trading' ? bal : fund
    // balance_after 是「生效后」：新的在前，往旧走时减去本行金额
    const row: LedgerRow = { ts, seq, idx: 0n, asset: 'USDT', account, bucket, type, amount, after: i >= 120 && i < 130 ? null : after }
    rows.push(row)
    bal -= amount
    if (type === 'transfer') {
      // 划转有两条腿：资金账户那边是相反的数
      rows.push({ ts, seq, idx: 1n, asset: 'USDT', account: 'funding', bucket: 'funding_available', type, amount: -amount, after: fund })
      fund += amount
    }
    seq -= 1n
    if (i % 31 === 11) {
      const btc = BigInt(Math.floor((rand() - 0.4) * 3000)) * 1000n
      rows.push({ ts, seq: seq + 1n, idx: 2n, asset: 'BTC', account: 'trading', bucket: 'trading_available', type: 'trade', amount: btc, after: u('0.7', 8) })
    }
  }
  return rows
}

// ---- 委托与成交 ----

interface MockOrder {
  id: bigint; coid: string; symbol: string; side: 'SIDE_BUY' | 'SIDE_SELL'; tif: string; priceS: number; qtyS: number
  price: bigint; qty: bigint; filled: bigint; avg: bigint | null; fee: bigint | null; status: string; errCode: number; ts: bigint
}
interface MockFill { tradeId: bigint; orderId: bigint; symbol: string; side: 'SIDE_BUY' | 'SIDE_SELL'; priceS: number; qtyS: number; price: bigint; qty: bigint; role: string; fee: bigint | null; ts: bigint }

const SYMBOLS = [
  { symbol: 'BTC_USDT', priceS: 5, qtyS: 8, mid: 65123_45000n, step: 1_00000n, qtyUnit: 1_000000n },
  { symbol: 'ETH_USDT', priceS: 4, qtyS: 6, mid: 3120_5000n, step: 1_0000n, qtyUnit: 1_00000n },
  { symbol: 'SOL_USDT', priceS: 3, qtyS: 3, mid: 168_420n, step: 100n, qtyUnit: 1_000n },
]

function genOrders(now: bigint): { orders: MockOrder[]; fills: MockFill[] } {
  const rand = rng(11)
  const orders: MockOrder[] = []
  const fills: MockFill[] = []
  let id = 90600n
  let tid = 71000n
  let ts = now - 20_000_000_000n
  for (let i = 0; i < 180; i++) {
    const sym = SYMBOLS[Math.floor(rand() * SYMBOLS.length)] ?? (SYMBOLS[0] as (typeof SYMBOLS)[number])
    ts -= BigInt(Math.floor(600 + rand() * 5400)) * 1_000_000_000n
    const side = rand() < 0.5 ? 'SIDE_BUY' : 'SIDE_SELL'
    const price = sym.mid + BigInt(Math.floor((rand() - 0.5) * 40)) * sym.step
    const qty = BigInt(1 + Math.floor(rand() * 30)) * sym.qtyUnit
    const roll = rand()
    let status = 'ORDER_STATUS_FILLED'
    let filled = qty
    let errCode = 0
    if (i < 3) { status = i === 0 ? 'ORDER_STATUS_NEW' : 'ORDER_STATUS_PARTIALLY_FILLED'; filled = i === 0 ? 0n : qty / 3n }
    else if (roll < 0.22) { status = 'ORDER_STATUS_CANCELED'; filled = roll < 0.1 ? qty / 4n : 0n }
    else if (roll < 0.27) { status = 'ORDER_STATUS_REJECTED'; filled = 0n; errCode = roll < 0.25 ? 4002 : 3002 }
    // 每隔一阵有一张被风控直接拒绝的委托：服务端给它的 exch_order_id 是 0（接口说明：无法用 before_id 续翻）
    const direct = i % 37 === 20
    if (direct) { status = 'ORDER_STATUS_REJECTED'; filled = 0n; errCode = 4002 }
    const avg = filled === 0n || direct ? null : price
    const fee = filled === 0n || direct ? null : (price * filled / 10n ** BigInt(sym.qtyS)) * 4n / 10000n * 10n ** 6n / 10n ** BigInt(sym.priceS)
    orders.push({ id: direct ? 0n : id, coid: `web-${direct ? '0' : id.toString(36)}-${i}`, symbol: sym.symbol, side, tif: roll > 0.9 ? 'TIME_IN_FORCE_IOC' : 'TIME_IN_FORCE_GTC', priceS: sym.priceS, qtyS: sym.qtyS, price, qty, filled, avg, fee, status, errCode, ts })
    if (filled > 0n && !direct) {
      const parts = filled > sym.qtyUnit * 4n ? 2n : 1n
      for (let k = 0n; k < parts; k++) {
        const q = k === parts - 1n ? filled - (filled / parts) * k : filled / parts
        const f = fee === null ? null : fee * q / filled
        fills.push({ tradeId: tid, orderId: id, symbol: sym.symbol, side, priceS: sym.priceS, qtyS: sym.qtyS, price, qty: q, role: roll < 0.5 ? 'LIQUIDITY_MAKER' : 'LIQUIDITY_TAKER', fee: f, ts: ts + 1_000_000_000n * (k + 1n) })
        tid -= 1n
      }
    }
    if (!direct) id -= 1n
  }
  fills.sort((a, b) => (a.tradeId < b.tradeId ? 1 : -1)) // 新的在前
  return { orders, fills }
}

// ---- 路由 ----

const BAD = (name: string): MockReply => ({
  status: 422,
  body: { err_code: 1001, err_msg: `${name} 不合规`, retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'mock-1001', data: [{ name, value: '' }] },
})

function parseTime(q: URLSearchParams, key: string): bigint | null | 'bad' {
  const v = q.get(key)
  if (v === null) return null
  const ms = Date.parse(v)
  if (!v.endsWith('Z') || Number.isNaN(ms)) return 'bad'
  return BigInt(ms) * 1_000_000n
}

function inWindow(q: URLSearchParams, ts: bigint | null): { ok: true; match: boolean } | { ok: false } {
  const a = parseTime(q, 'start_time')
  const b = parseTime(q, 'end_time')
  if (a === 'bad' || b === 'bad') return { ok: false }
  if (ts === null) return { ok: true, match: a === null && b === null }
  return { ok: true, match: (a === null || ts >= a) && (b === null || ts < b) }
}

/** 模拟「未过期的划出记录数达系统上限」：划出第 6 次起得 3002。 */
const OUT_RECORD_LIMIT = 5
/** 每次发放的数量（整数部分，USDT）与两次申请的最小间隔（毫秒，方便在开发服务器里看倒计时）。 */
const COIN_AMOUNT = 20000n
const COIN_GAP_MS = 20_000n
const COIN_PENDING_NS = 5_000_000_000n
/** 模拟资金发送方（M17）：划入金额（整数部分）不小于它时先回 202 pending，过 PENDING_MS 后读状态才入账；USDC 不小于 100 的划入最后「未执行」（3001），用来看失败的终态。 */
const PENDING_AT = 5000n
const FAILING_ASSET = 'USDC'
const FAILING_AT = 100n
const PENDING_MS = 3500
const KNOWN = new Set(['status', 'limit', 'before_id', 'cursor', 'symbol', 'start_time', 'end_time', 'asset', 'min_acct_seq', 'min_acct_incarnation', 'request_id'])

/** 挂上资产与记录的模拟后端。返回摘除函数。 */
export function installAssetsMock(opts: { delayMs?: number; nowNs?: bigint } = {}): () => void {
  const now = opts.nowNs ?? BigInt(Date.now()) * 1_000_000n
  const assets = initialAssets()
  let acctSeq = 88n
  const { orders, fills } = genOrders(now)
  const ledger = genLedger(assets, now)
  const seen = new Map<string, boolean>()
  const dailyIn = new Map<string, bigint>()
  let outs = 0

  const limitOf = (q: URLSearchParams): bigint | null => {
    const raw = q.get('limit')
    if (raw === null) return 100n
    return /^\d{1,4}$/.test(raw) && BigInt(raw) >= 1n && BigInt(raw) <= 1000n ? BigInt(raw) : null
  }
  const take = <T,>(rows: readonly T[], from: bigint, limit: bigint): T[] => rows.filter((_, i) => BigInt(i) >= from && BigInt(i) < from + limit)

  const handle = (req: MockRequest): MockReply | null => {
    const p = req.path.slice(V1.length)
    if (req.method === 'GET') {
      for (const k of req.query.keys()) if (!KNOWN.has(k)) return fail(422, 1001, `不认识的查询参数：${k}`)
    }
    if (p === '/balance' && req.method === 'GET') return ok(balanceWire(assets, acctSeq, now))
    if (p === '/orders' && req.method === 'GET') return listOrders(req.query)
    if (p === '/fills' && req.method === 'GET') return listFills(req.query)
    if (p === '/ledger' && req.method === 'GET') return listLedger(req.query)
    if (p === '/transfer-quota' && req.method === 'GET') return transferQuota(req.query)
    if (p === '/transfer/status' && req.method === 'GET') return transferStatus(req.query)
    if ((p === '/transfer' || p === '/transfer-out') && req.method === 'POST') return doTransfer(req, p === '/transfer')
    if (p === '/test-coins' && req.method === 'POST') return requestCoins(req)
    if (p === '/test-coins' && req.method === 'GET') return listCoins()
    return null
  }

  // ---- 测试币：每个账户两次申请之间至少隔 COIN_GAP_MS；每第 3 次申请先回 pending（5 秒后读记录时才入账） ----
  const coins: { id: string; key: string; status: 'pending' | 'applied'; ts: bigint }[] = []
  let nextCoinAt = 0n

  function creditCoins(): void {
    const usdt = assets.find((a) => a.asset === 'USDT')
    if (usdt === undefined) return
    usdt.fundingAvail += COIN_AMOUNT * 10n ** BigInt(usdt.scale)
    acctSeq += 1n
    ledger.unshift({ ts: BigInt(Date.now()) * 1_000_000n, seq: (ledger[0]?.seq ?? 412800n) + 1n, idx: 0n, asset: 'USDT', account: 'funding', bucket: 'funding_available', type: 'deposit', amount: COIN_AMOUNT * 10n ** BigInt(usdt.scale), after: usdt.fundingAvail })
  }

  const coinWire = (c: (typeof coins)[number]) => ({ request_id: c.id, status: c.status, asset: 'USDT', amount: formatFixed(COIN_AMOUNT * 10n ** 6n, 6), created_at: isoNs(c.ts).replace(/\.?0+Z$/, 'Z') })

  function requestCoins(req: MockRequest): MockReply {
    const key = req.headers.get('Idempotency-Key')
    if (key === null || key === '') return fail(422, 1001, '需要 1 到 64 个可见 ASCII 字符的 Idempotency-Key')
    if (Object.keys(req.body).length > 0) return fail(422, 1001, '请求体必须为空或空对象 {}')
    const same = coins.find((c) => c.key === key)
    if (same !== undefined) return ok(coinWire(same)) // 同键重发：返回已存在的那条，不再占用次数
    const nowMs = BigInt(Date.now())
    if (nowMs < nextCoinAt) {
      const wait = nextCoinAt - nowMs
      return { status: 429, body: { err_code: 3014, err_msg: '测试币申请过于频繁：到 next_allowed_at 之后才能再申请', retry: 'RETRY_AFTER_WAIT', retry_after_ms: wait.toString(), request_id: 'mock-3014', data: [{ name: 'next_allowed_at', value: dateFromNs(nextCoinAt * 1_000_000n).toISOString().slice(0, 19) + 'Z' }] } }
    }
    nextCoinAt = nowMs + COIN_GAP_MS
    const pending = (coins.length + 1) % 3 === 0
    const c = { id: `tc-${(coins.length + 1).toString(16).padStart(32, '0')}`, key, status: pending ? ('pending' as const) : ('applied' as const), ts: nowMs * 1_000_000n }
    coins.unshift(c)
    if (!pending) creditCoins()
    return ok(coinWire(c))
  }

  function listCoins(): MockReply {
    for (const c of coins) {
      // 账本投影看到入账后，pending 变成 applied（模拟：5 秒后）
      if (c.status === 'pending' && BigInt(Date.now()) * 1_000_000n - c.ts >= COIN_PENDING_NS) { c.status = 'applied'; creditCoins() }
    }
    return ok({ requests: coins.map(coinWire) })
  }

  function listOrders(q: URLSearchParams): MockReply {
    const limit = limitOf(q)
    if (limit === null) return BAD('limit')
    const status = q.get('status')
    if (status !== null && !['open', 'closed', ...['NEW', 'PARTIALLY_FILLED', 'FILLED', 'CANCELED', 'REJECTED'].map((x) => `ORDER_STATUS_${x}`)].includes(status)) return BAD('status')
    const symbol = q.get('symbol')
    const before = q.get('before_id')
    if (before !== null && !/^\d+$/.test(before)) return BAD('before_id')
    const beforeOrder = before === null ? undefined : orders.find((o) => o.id.toString() === before && o.id !== 0n)
    if (before !== null && beforeOrder === undefined) return fail(409, 6010, '分页游标无效：去掉 before_id 从头翻', 'RETRY_AFTER_OWN_ACTION')
    let rows = orders.filter((o) => {
      const w = inWindow(q, o.ts)
      if (!w.ok) return false
      const open = o.status === 'ORDER_STATUS_NEW' || o.status === 'ORDER_STATUS_PARTIALLY_FILLED'
      return w.match && (symbol === null || o.symbol === symbol) && (status === null || (status === 'open' ? open : status === 'closed' ? !open : o.status === status))
    })
    if (parseTime(q, 'start_time') === 'bad' || parseTime(q, 'end_time') === 'bad') return BAD('start_time')
    // 按创建时间降序翻页：before_id 之后 = 比那张委托更早创建的（0 号行也在其中）
    if (beforeOrder !== undefined) rows = rows.filter((o) => o.ts < beforeOrder.ts)
    return ok(take(rows, 0n, limit).map((o) => ({
      exch_order_id: o.id.toString(), client_order_id: o.coid, symbol: o.symbol, side: o.side, type: 'ORDER_TYPE_LIMIT', tif: o.tif,
      price: s(o.price, o.priceS), qty: s(o.qty, o.qtyS), filled_qty: s(o.filled, o.qtyS), remaining_qty: s(o.status === 'ORDER_STATUS_NEW' || o.status === 'ORDER_STATUS_PARTIALLY_FILLED' ? o.qty - o.filled : 0n, o.qtyS),
      status: o.status, err_code: o.errCode, err_msg: '', ts_ns: o.ts.toString(), created_at: isoNs(o.ts), updated_at: isoNs(o.ts),
      avg_price: o.avg === null ? null : s(o.avg, o.priceS), fee: o.fee === null ? null : s(o.fee, 6), fee_asset: o.fee === null ? null : 'USDT',
    })))
  }

  function listFills(q: URLSearchParams): MockReply {
    const limit = limitOf(q)
    if (limit === null) return BAD('limit')
    const symbol = q.get('symbol')
    const before = q.get('before_id')
    if (before !== null && !/^\d+$/.test(before)) return BAD('before_id')
    if (before !== null && !fills.some((f) => f.tradeId.toString() === before)) return fail(409, 6010, '分页游标无效：去掉 before_id 从头翻', 'RETRY_AFTER_OWN_ACTION')
    if (parseTime(q, 'start_time') === 'bad' || parseTime(q, 'end_time') === 'bad') return BAD('start_time')
    let rows = fills.filter((f) => {
      const w = inWindow(q, f.ts)
      return w.ok && w.match && (symbol === null || f.symbol === symbol)
    })
    if (before !== null) rows = rows.filter((f) => f.tradeId < BigInt(before))
    return ok(take(rows, 0n, limit).reverse().map((f) => ({
      trade_id: f.tradeId.toString(), exch_order_id: f.orderId.toString(), symbol: f.symbol, side: f.side, price: s(f.price, f.priceS), qty: s(f.qty, f.qtyS),
      role: f.role, ts_ns: f.ts.toString(), fee: f.fee === null ? null : s(f.fee, 6), fee_asset: f.fee === null ? null : 'USDT',
    })))
  }

  function listLedger(q: URLSearchParams): MockReply {
    const limit = limitOf(q)
    if (limit === null) return BAD('limit')
    const asset = q.get('asset')
    if (asset !== null && !assets.some((a) => a.asset === asset)) return BAD('asset')
    if (parseTime(q, 'start_time') === 'bad' || parseTime(q, 'end_time') === 'bad') return BAD('start_time')
    const cursor = q.get('cursor')
    let from = 0n
    if (cursor !== null) {
      if (!/^c\d{1,6}$/.test(cursor)) return fail(409, 6010, '账本游标无效或已过期：去掉 cursor，从第一页重新翻', 'RETRY_AFTER_OWN_ACTION')
      from = BigInt(cursor.slice(1))
    }
    const all = ledger.filter((r) => {
      const w = inWindow(q, r.ts)
      return w.ok && w.match && (asset === null || r.asset === asset)
    })
    const page = take(all, from, limit)
    const done = from + limit >= BigInt(all.length)
    const unknownBalance = page.some((r) => r.after === null)
    const scaleOf = (a: string): number => assets.find((x) => x.asset === a)?.scale ?? 6
    return ok({
      as_of: { incarnation: '1', seq: ledger[0]?.seq.toString() ?? '0', through_ns: now.toString() },
      complete: !unknownBalance,
      gaps: unknownBalance ? [{ incarnation: '1', from_seq: '100', to_seq: '140' }] : [],
      breaks: [],
      next_cursor: done ? null : `c${(from + limit).toString()}`,
      entries: page.map((r) => ({
        ts: isoNs(r.ts), incarnation: '1', seq: r.seq.toString(), idx: r.idx.toString(), asset: r.asset, account: r.account, bucket: r.bucket, type: r.type,
        amount: s(r.amount, scaleOf(r.asset)), balance_after: r.after === null ? null : s(r.after, scaleOf(r.asset)),
        ref: { type: 'op', id: `7269736b643a${r.seq.toString(16).padStart(20, '0')}`, order_id: null },
      })),
    })
  }

  // ---- 资金发送方：确认中的划入 ----
  interface Slow { readyAt: number; asset: string; amount: bigint; applied: boolean; fails: boolean }
  const slowRecords = new Map<string, Slow>()
  const validUntil = (rec: Slow): string => new Date(rec.readyAt + 600_000).toISOString().replace(/\.\d{3}Z$/, 'Z')

  /** 该单号现在的状态：到点了才落定（入账或未执行）。pending 回 202，其余 200。 */
  function statusReply(key: string, rec: Slow): MockReply {
    const base = { request_id: key, valid_until: validUntil(rec), status_url: `${V1}/transfer/status?request_id=${encodeURIComponent(key)}` }
    if (Date.now() < rec.readyAt) return { status: 202, body: { status: 'pending', ...base, poll_after_ms: 1000 } }
    if (rec.fails) return { status: 200, body: { status: 'not_executed', ...base, err_code: 3001, err_msg: '保证金或余额不足' } }
    if (!rec.applied) {
      const a = assets.find((x) => x.asset === rec.asset)
      if (a !== undefined) applyTransfer(a, true, rec.amount)
      rec.applied = true
    }
    return { status: 200, body: { status: 'completed', ...base } }
  }

  function transferStatus(q: URLSearchParams): MockReply {
    const id = q.get('request_id')
    if (id === null || id === '') return fail(422, 1001, '缺少 request_id')
    const rec = slowRecords.get(id)
    if (rec === undefined) return fail(404, 1017, '对象不存在')
    return { status: 200, body: statusReply(id, rec).body }
  }

  function transferQuota(q: URLSearchParams): MockReply {
    const a = assets.find((x) => x.asset === q.get('asset'))
    if (a === undefined) return fail(422, 1001, 'asset 必填，须为币种表里的币种代码')
    const day = new Date()
    const resetNs = BigInt(Date.UTC(day.getUTCFullYear(), day.getUTCMonth(), day.getUTCDate() + 1)) * 1_000_000n
    const head = { account: '57755', asset: a.asset, reset_at: isoNs(resetNs), as_of_seq: acctSeq.toString() }
    const unit = 10n ** BigInt(a.scale)
    if (a.cap === 0n) return ok({ ...head, status: 'not_configured', remaining: s(0n, a.scale) })
    const limit = a.cap * 3n * unit
    const used = dailyIn.get(a.asset) ?? 0n
    return ok({ ...head, status: 'capped', limit: s(limit, a.scale), used: s(used, a.scale), remaining: s(max0(limit - used), a.scale) })
  }

  /** 划转的资金效果与账本（立即入账的划转与确认后入账的划入共用）。 */
  function applyTransfer(a: AssetState, into: boolean, amount: bigint): void {
    if (into) { a.fundingAvail -= amount; a.wallet += amount } else { a.fundingAvail += amount; a.wallet -= amount }
    acctSeq += 1n
    const ts = BigInt(Date.now()) * 1_000_000n
    const seq = (ledger[0]?.seq ?? 412800n) + 1n
    const after = a.wallet - a.reserved - a.margin
    ledger.unshift(
      { ts, seq, idx: 0n, asset: a.asset, account: 'trading', bucket: 'trading_available', type: 'transfer', amount: into ? amount : -amount, after },
      { ts, seq, idx: 1n, asset: a.asset, account: 'funding', bucket: 'funding_available', type: 'transfer', amount: into ? -amount : amount, after: a.fundingAvail },
    )
  }

  function doTransfer(req: MockRequest, into: boolean): MockReply {
    const key = req.headers.get('Idempotency-Key') ?? (typeof req.body['request_id'] === 'string' ? req.body['request_id'] : null)
    if (key === null) return fail(422, 1001, '缺少幂等键')
    for (const k of Object.keys(req.body)) if (!['asset', 'amount', 'request_id'].includes(k)) return fail(422, 1001, `未知字段：${k}`)
    const a = assets.find((x) => x.asset === req.body['asset'])
    const raw = req.body['amount']
    if (a === undefined || typeof raw !== 'string' || !/^\d+(\.\d+)?$/.test(raw)) return fail(422, 1001, '资产或金额不合规')
    const frac = raw.includes('.') ? raw.length - raw.indexOf('.') - 1 : 0
    if (frac > a.scale) return fail(422, 1001, '金额位数超过资产精度')
    const amount = u(raw, a.scale)
    if (amount <= 0n) return fail(422, 1001, '金额须大于 0')
    const slow = slowRecords.get(key)
    if (slow !== undefined) return statusReply(key, slow)
    if (seen.has(key)) return ok({ sequence: '9', duplicate: true, acct_seq: acctSeq.toString() })
    if (into && (a.cap === 0n || amount > a.cap * 10n ** BigInt(a.scale))) return fail(422, 1001, '划转金额超过单笔上限')
    if (!into && outs >= OUT_RECORD_LIMIT) return fail(422, 3002, '未过期的划出记录数已达系统上限')
    if (into && (dailyIn.get(a.asset) ?? 0n) + amount > a.cap * 3n * 10n ** BigInt(a.scale)) return fail(422, 3002, '超过当日累计划转上限')
    if (into ? amount > a.fundingAvail : a.noMark === true || amount > max0(a.wallet + a.upl - a.reserved - a.margin)) return fail(422, 3001, '保证金或余额不足', 'RETRY_AFTER_OWN_ACTION')
    seen.set(key, true)
    if (into) dailyIn.set(a.asset, (dailyIn.get(a.asset) ?? 0n) + amount)
    else outs += 1
    if (into && amount >= (a.asset === FAILING_ASSET ? FAILING_AT : PENDING_AT) * 10n ** BigInt(a.scale)) {
      // 有资金发送方：先记录、结果确认中；资金在状态读到结果时才入账
      const rec: Slow = { readyAt: Date.now() + PENDING_MS, asset: a.asset, amount, applied: false, fails: a.asset === FAILING_ASSET }
      slowRecords.set(key, rec)
      return statusReply(key, rec)
    }
    applyTransfer(a, into, amount)
    return ok({ sequence: '9', duplicate: false, acct_seq: acctSeq.toString() })
  }

  return registerMockRoute({
    name: 'assets',
    match: (path, method) => (method === 'GET' && [`${V1}/balance`, `${V1}/orders`, `${V1}/fills`, `${V1}/ledger`, `${V1}/transfer-quota`, `${V1}/transfer/status`].includes(path)) || (method === 'POST' && (path === `${V1}/transfer` || path === `${V1}/transfer-out`)) || path === `${V1}/test-coins`,
    delayMs: opts.delayMs ?? 250,
    handle,
  })
}
