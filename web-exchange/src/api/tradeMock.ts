// 交易包的开发用模拟后端：余额、仓位、风险参数、杠杆与保证金模式、下单撤单与委托成交列表，加上私有连接的替身。
// 本地单进程后端没有 balance／positions／risk-params／leverage／margin-mode（404/1017），要看下单区的杠杆设置与风险条的完整效果就打开模拟
// （开关见 features/trade/mock.tsx，规划 8 节「模拟数据」）。按接口合同（docs/web-api/account.md、openapi.yaml）的字段与错误码写；
// 状态放内存，不写任何浏览器存储，整页刷新重置。价量金额全部用 bigint 与定宽字符串，不经过 number（杠杆是线上的 JSON 整数，只当整数比较）。
//
// 模拟令牌（?mock-account=1 登录得到的）真后端不认，所以私有连接也要有替身：登录一律成功，订阅一律接受，不推帧
// （页面在下单、撤单、改杠杆之后会自己重读，不靠推送）。替身只在 mock-account 也开着时装上（features/trade/mock.tsx 决定）。
// 公共行情连接与别的请求原样放行。强平价用的是简化的逐仓公式，不是服务端的算法。
// 与别的模拟层同时开时：外壳按注册先后取第一个匹配的，同一个路径只有先注册的那一组应答。
import { V1 } from '../apiPaths'
import { formatFixed } from '../shared/format/fixed'
import { dateFromNs } from '../shared/format/time'
import { registerMockRoute, type MockReply, type MockRequest } from './mockFetch'

const ok = (body: unknown, status = 200): MockReply => ({ status, body })
const fail = (status: number, code: number, msg: string, retry = 'RETRY_NEVER'): MockReply => ({
  status,
  body: { err_code: code, err_msg: msg, retry, retry_after_ms: '0', request_id: `mock-${code}`, data: null },
})

const pow10 = (n: number): bigint => 10n ** BigInt(n)
const ASSET = 'USDT'
const ASSET_SCALE = 6
const MMR_PER_MILLE = 5n // 维持保证金率 0.5%

interface Contract { symbol: string; priceScale: number; qtyScale: number; tick: bigint; step: bigint; minQty: bigint; mark: bigint; id: number }
const CONTRACTS: Contract[] = [
  { symbol: 'BTC_USDT', priceScale: 5, qtyScale: 8, tick: 1000n, step: 1000000n, minQty: 1000000n, mark: 6510000000n, id: 8 },
  { symbol: 'ETH_USDT', priceScale: 4, qtyScale: 6, tick: 10n, step: 1000n, minQty: 10000n, mark: 32505000n, id: 9 },
]
const contractOf = (symbol: unknown): Contract | undefined => CONTRACTS.find((c) => c.symbol === symbol)

const MAX_LEVERAGE = 100
const DEFAULT_LEVERAGE = 10
const BRACKETS = [{ upTo: '50000.000000', maxLeverage: 100 }, { upTo: '250000.000000', maxLeverage: 50 }, { upTo: '1000000.000000', maxLeverage: 20 }]
const MAX_ORDER_NOTIONAL = '1000000.000000'
const MAX_OPEN_ORDERS = 50

type Mode = 'cross' | 'isolated'
/** iso：逐仓保证金在「按杠杆算的初始保证金」之上的调整累计（追加为正、取回为负；6 位小数）。 */
interface Pos { mode: Mode; leverage: number; net: bigint; entry: bigint; touched: boolean; iso: bigint }
interface Order {
  id: bigint; clientId: string; symbol: string; side: 'SIDE_BUY' | 'SIDE_SELL'; tif: string; price: bigint; qty: bigint; filled: bigint
  status: 'ORDER_STATUS_NEW' | 'ORDER_STATUS_FILLED' | 'ORDER_STATUS_CANCELED' | 'ORDER_STATUS_REJECTED'; errCode: number; errMsg: string; reduceOnly: boolean; tsNs: bigint
}
interface Fill { tradeId: bigint; orderId: bigint; symbol: string; side: 'SIDE_BUY' | 'SIDE_SELL'; price: bigint; qty: bigint; tsNs: bigint }

interface State {
  wallet: bigint
  pos: Map<string, Pos>
  orders: Order[]
  fills: Fill[]
  nextId: bigint
  seq: bigint
  /** 幂等键 → 当时的内容签名与应答：同键同内容重放，同键不同内容得 6002。 */
  replays: Map<string, { sig: string; reply: MockReply }>
  /** 下单、撤单、全撤用掉额度的时刻（毫秒）。 */
  hits: number[]
}

function fresh(): State {
  return {
    wallet: 10_000_000000n,
    pos: new Map([
      ['BTC_USDT', { mode: 'cross', leverage: DEFAULT_LEVERAGE, net: 50000000n, entry: 6500000000n, touched: true, iso: 0n }],
      ['ETH_USDT', { mode: 'cross', leverage: DEFAULT_LEVERAGE, net: 0n, entry: 0n, touched: false, iso: 0n }],
    ]),
    orders: [], fills: [], nextId: 90001n, seq: 88n, replays: new Map(), hits: [],
  }
}
let state = fresh()

/** 测试用：回到初始状态。 */
export function resetTradeMock(): void { state = fresh() }

const abs = (v: bigint): bigint => (v < 0n ? -v : v)
const nowNs = (): bigint => BigInt(Date.now()) * 1_000_000n
/** 数量×价格折成结算资产（6 位小数）：向下取整。 */
const valueOf6 = (c: Contract, qty: bigint, price: bigint): bigint => (qty * price * pow10(ASSET_SCALE)) / pow10(c.qtyScale + c.priceScale)
const ceilDiv = (a: bigint, b: bigint): bigint => (a + b - 1n) / b
const s6 = (v: bigint): string => formatFixed(v, ASSET_SCALE)

const openOrders = (symbol?: string): Order[] => state.orders.filter((o) => o.status === 'ORDER_STATUS_NEW' && (symbol === undefined || o.symbol === symbol))

/** 账户视图：按仓位与挂单现算（改了杠杆，初始保证金、可用、保证金率、强平价都跟着变）。 */
function account() {
  let upl = 0n
  let initial = 0n
  let maintenance = 0n
  let exposure = false
  for (const c of CONTRACTS) {
    const p = state.pos.get(c.symbol)
    if (p === undefined || p.net === 0n) continue
    exposure = true
    const notional = valueOf6(c, abs(p.net), c.mark)
    upl += (p.net * (c.mark - p.entry) * pow10(ASSET_SCALE)) / pow10(c.qtyScale + c.priceScale)
    initial += ceilDiv(notional, BigInt(p.leverage)) + (p.mode === 'isolated' ? p.iso : 0n)
    maintenance += (notional * MMR_PER_MILLE) / 1000n
  }
  let reserved = 0n
  for (const o of openOrders()) {
    if (o.reduceOnly) continue
    const c = contractOf(o.symbol)
    const p = state.pos.get(o.symbol)
    if (c !== undefined && p !== undefined) reserved += ceilDiv(valueOf6(c, o.qty - o.filled, o.price), BigInt(p.leverage))
  }
  const equity = state.wallet + upl
  const free = equity - initial - reserved
  return { upl, initial, maintenance, reserved, equity, free, exposure }
}

const head = () => ({ account: '57755', incarnation: '1', acct_seq: state.seq.toString(), event_time_ns: nowNs().toString(), status: [] as string[], liquidating: false, stale: false, causes: [] as unknown[] })

function balanceWire() {
  const a = account()
  const riskState = !a.exposure ? 'no_exposure' : a.maintenance >= a.equity ? 'liquidate' : 'healthy'
  const ratio = a.exposure && a.equity > 0n ? ceilDiv(a.maintenance * 10000n, a.equity) : 0n
  const marginRatio = a.exposure ? formatFixed(ratio > 99999999n ? 99999999n : ratio, 4) : undefined
  return {
    ...head(),
    balances: [{ asset: ASSET, asset_id: 3, bucket: 'trading_available', amount: s6(a.free > 0n ? a.free : 0n) }, { asset: ASSET, asset_id: 3, bucket: 'trading_reserved', amount: s6(a.reserved) }, { asset: ASSET, asset_id: 3, bucket: 'position_margin', amount: s6(a.initial) }],
    risk: [{
      asset: ASSET, asset_id: 3, risk_state: riskState, cross_equity: s6(a.equity), debt: s6(0n), cross_maintenance: s6(a.maintenance), cross_initial: s6(a.initial),
      cross_upl: s6(a.upl), cross_funding: s6(0n), free: s6(a.free), ...(marginRatio === undefined ? {} : { margin_ratio: marginRatio }),
    }],
    assets: [{
      asset: ASSET, asset_id: 3,
      funding: { available: s6(0n), restricted: s6(0n), total: s6(0n) },
      trading: {
        wallet_balance: s6(state.wallet), reserved: s6(a.reserved), position_margin: s6(a.initial), frozen: s6(0n), available: s6(a.free), debt: s6(0n), risk_state: riskState,
        cross_used: s6(a.initial), unrealized_pnl: s6(a.upl), funding_accrued: s6(0n), margin_balance: s6(a.equity), ...(marginRatio === undefined ? {} : { cross_margin_ratio: marginRatio }),
      },
      total: s6(state.wallet), equity: s6(a.equity),
    }],
  }
}

function positionsWire() {
  const rows = CONTRACTS.flatMap((c) => {
    const p = state.pos.get(c.symbol)
    if (p === undefined || (!p.touched && p.net === 0n)) return []
    const long = p.net > 0n
    const notional = valueOf6(c, abs(p.net), c.mark)
    const initial = p.net === 0n ? 0n : ceilDiv(notional, BigInt(p.leverage))
    const upl = (p.net * (c.mark - p.entry) * pow10(ASSET_SCALE)) / pow10(c.qtyScale + c.priceScale)
    // 强平价（简化）：多头 entry×(1.005L−1)/L，空头 entry×(0.995L+1)/L；到不了（≤0）就不给
    const L = BigInt(p.leverage)
    const liq = p.net === 0n ? 0n : long ? (p.entry * (1005n * L - 1000n)) / (1000n * L) : (p.entry * (995n * L + 1000n)) / (1000n * L)
    return [{
      symbol: c.symbol, instrument_id: c.id, settle_asset: ASSET, mode: p.mode, leverage: p.leverage,
      net: formatFixed(p.net, c.qtyScale), cost: s6(valueOf6(c, abs(p.net), p.entry)), realized: s6(0n), isolated_margin: p.mode === 'isolated' ? s6(p.net === 0n ? 0n : initial + p.iso) : s6(0n),
      mark: formatFixed(c.mark, c.priceScale), mark_upl: s6(upl), funding: s6(0n), maintenance: s6((notional * MMR_PER_MILLE) / 1000n), initial: s6(initial), equity: s6(initial + upl),
      risk_state: p.net === 0n ? 'no_exposure' : 'healthy',
      ...(p.net !== 0n && liq > 0n ? { liquidation_price: formatFixed(liq, c.priceScale) } : {}),
      ...(p.net !== 0n ? { entry_price: formatFixed(p.entry, c.priceScale) } : {}),
    }]
  })
  return { ...head(), positions: rows }
}

function riskParamsWire(symbol: string | null) {
  const items = CONTRACTS.filter((c) => symbol === null || c.symbol === symbol).map((c) => ({
    symbol: c.symbol, limit_band_bps: 500, asset: ASSET, asset_scale: 2, max_order_notional: MAX_ORDER_NOTIONAL, max_open_orders: MAX_OPEN_ORDERS,
    default_leverage: DEFAULT_LEVERAGE, max_leverage: MAX_LEVERAGE, brackets: BRACKETS.map((b) => ({ notional_up_to: b.upTo, max_leverage: b.maxLeverage })),
  }))
  return { release_id: '5', params_hash_prefix: '9f3a1c2b7d44e0a8', account_limits: { max_open_orders: 200 }, hard_max_open_orders_per_side: 65535, items }
}

/** 对所选杠杆，持仓名义额上限是最后一个 max_leverage 不小于它的档位的 notional_up_to（account.md）。 */
function bracketCapOf(leverage: number): bigint | null {
  let cap: bigint | null = null
  for (const b of BRACKETS) if (b.maxLeverage >= leverage) cap = BigInt(b.upTo.replace('.', ''))
  return cap
}

const idempotent = (req: MockRequest, run: () => MockReply): MockReply => {
  const key = req.headers.get('Idempotency-Key')
  const sig = JSON.stringify(req.body)
  if (key !== null) {
    const hit = state.replays.get(`${req.path}:${key}`)
    if (hit !== undefined) {
      if (hit.sig !== sig) return fail(409, 6002, '请求编号已用于不同的内容', 'RETRY_AFTER_OWN_ACTION')
      return { status: hit.reply.status, body: { ...(hit.reply.body as object), duplicate: true } }
    }
  }
  const reply = run()
  if (key !== null && reply.status === 200) state.replays.set(`${req.path}:${key}`, { sig, reply })
  return reply
}

function setLeverage(req: MockRequest): MockReply {
  return idempotent(req, () => {
    const c = contractOf(req.body['symbol'])
    if (c === undefined) return fail(422, 1004, '未知合约')
    const lev = req.body['leverage']
    if (typeof lev !== 'number' || !Number.isSafeInteger(lev) || lev < 1 || lev > MAX_LEVERAGE) return fail(422, 1001, `杠杆必须是 1 到 ${MAX_LEVERAGE} 的整数`)
    const p = state.pos.get(c.symbol) as Pos
    if (lev === p.leverage) return ok({ sequence: String(state.seq), duplicate: false, acct_seq: state.seq.toString() })
    // 同一结算资产有挂单，或该品种是逐仓且有持仓：不许改杠杆（6004）
    if (openOrders().length > 0 || (p.mode === 'isolated' && p.net !== 0n)) return fail(409, 6004, '有未了结的委托或逐仓持仓，先撤单、平仓再试')
    const cap = bracketCapOf(lev)
    if (cap !== null && valueOf6(c, abs(p.net), c.mark) > cap) return fail(422, 3008, '现有持仓名义额超过该杠杆对应档位的上限')
    // 有全仓持仓时，新杠杆要求的初始保证金必须被可用余额覆盖（account.md）：降杠杆会多占保证金
    const old = p.leverage
    p.leverage = lev
    if (p.mode === 'cross' && p.net !== 0n && account().free < 0n) {
      p.leverage = old
      return fail(422, 3001, '保证金或余额不足')
    }
    p.touched = true
    state.seq += 1n
    return ok({ sequence: String(state.seq), duplicate: false, acct_seq: state.seq.toString() })
  })
}

function setMode(req: MockRequest): MockReply {
  return idempotent(req, () => {
    const c = contractOf(req.body['symbol'])
    if (c === undefined) return fail(422, 1004, '未知合约')
    const mode = req.body['mode']
    if (mode !== 'cross' && mode !== 'isolated') return fail(422, 1001, 'mode 必须是 cross 或 isolated')
    const p = state.pos.get(c.symbol) as Pos
    if (mode === p.mode) return ok({ sequence: String(state.seq), duplicate: false, acct_seq: state.seq.toString() })
    // 有未了结的持仓，或同一结算资产有挂单（与改杠杆同一口径）
    if (p.net !== 0n || openOrders().length > 0) return fail(409, 6004, '有未了结的持仓或委托，先撤单、平仓再试')
    p.mode = mode
    p.touched = true
    state.seq += 1n
    return ok({ sequence: String(state.seq), duplicate: false, acct_seq: state.seq.toString() })
  })
}

function adjustIsolated(req: MockRequest): MockReply {
  for (const k of Object.keys(req.body)) if (!['symbol', 'amount', 'request_id'].includes(k)) return fail(422, 1001, `未知字段：${k}`)
  return idempotent(req, () => {
    const c = contractOf(req.body['symbol'])
    if (c === undefined) return fail(422, 1004, '未知合约')
    const raw = req.body['amount']
    const m = typeof raw === 'string' ? /^(-?)(\d+)(?:\.(\d+))?$/.exec(raw) : null
    if (m === null || (m[3] ?? '').length > ASSET_SCALE) return fail(422, 1001, 'amount 必须是非零的带符号十进制数且不超过结算资产精度')
    const mag = BigInt((m[2] ?? '') + (m[3] ?? '').padEnd(ASSET_SCALE, '0'))
    if (mag === 0n) return fail(422, 1001, 'amount 必须是非零的带符号十进制数且不超过结算资产精度')
    const p = state.pos.get(c.symbol) as Pos
    if (p.mode !== 'isolated' || p.net === 0n) return fail(422, 1001, '该品种不是逐仓模式或没有持仓')
    const delta = m[1] === '-' ? -mag : mag
    const before = account()
    if (delta > 0n && delta > before.free) return fail(422, 3001, '保证金或余额不足', 'RETRY_AFTER_OWN_ACTION')
    const notional = valueOf6(c, abs(p.net), c.mark)
    const total = ceilDiv(notional, BigInt(p.leverage)) + p.iso + delta
    if (delta < 0n && total < (notional * MMR_PER_MILLE) / 1000n) return fail(422, 3001, '取回后剩余保证金不够维持仓位', 'RETRY_AFTER_OWN_ACTION')
    p.iso += delta
    state.seq += 1n
    return ok({ sequence: String(state.seq), duplicate: false, acct_seq: state.seq.toString() })
  })
}

// ---- 下单额度：下单、撤单、全撤共用，10 秒与 60 秒两个窗口（模拟用简单计数，不做滑动估计）----

const QUOTA_WINDOWS = [{ windowMs: 10_000, limit: 10 }, { windowMs: 60_000, limit: 100 }]

function quotaWire() {
  const now = Date.now()
  return {
    tier: 1,
    windows: QUOTA_WINDOWS.map((w) => {
      const inside = state.hits.filter((h) => now - h < w.windowMs)
      const used = inside.length
      return { window_ms: w.windowMs, limit: w.limit, used, remaining: Math.max(0, w.limit - used), reset_ms: inside.length === 0 ? w.windowMs : (inside[0] as number) + w.windowMs - now }
    }),
  }
}

/** 用掉一笔额度；任一窗口用完得 429/3014（读取本身不计数）。 */
function useQuota(): MockReply | null {
  const q = quotaWire()
  const out = q.windows.filter((w) => w.remaining === 0)
  if (out.length > 0) {
    const wait = Math.max(...out.map((w) => w.reset_ms))
    return { status: 429, body: { err_code: 3014, err_msg: '超过账户等级的下单与撤单上限', retry: 'RETRY_AFTER_WAIT', retry_after_ms: String(wait), request_id: 'mock-3014', data: null } }
  }
  state.hits.push(Date.now())
  return null
}

// ---- 委托 ----

const decimalIn = (v: unknown, scale: number): bigint | null => {
  if (typeof v !== 'string' || !/^\d+(\.\d+)?$/.test(v)) return null
  const [i = '', f = ''] = v.split('.')
  if (f.length > scale) return null
  return BigInt(i + f.padEnd(scale, '0'))
}

function applyFill(c: Contract, o: Order, price: bigint): void {
  const p = state.pos.get(c.symbol) as Pos
  const signed = o.side === 'SIDE_BUY' ? o.qty : -o.qty
  const before = p.net
  const after = before + signed
  if (before === 0n || (before > 0n) === (signed > 0n)) {
    // 加仓：开仓均价按数量加权
    p.entry = before === 0n ? price : (p.entry * abs(before) + price * abs(signed)) / (abs(before) + abs(signed))
  } else {
    // 减仓：已平的那部分按价差记入钱包；反向穿过零的部分按新价开仓
    const closed = abs(signed) < abs(before) ? abs(signed) : abs(before)
    const pnl = ((before > 0n ? 1n : -1n) * closed * (price - p.entry) * pow10(ASSET_SCALE)) / pow10(c.qtyScale + c.priceScale)
    state.wallet += pnl
    if (after !== 0n && (after > 0n) !== (before > 0n)) p.entry = price
  }
  p.net = after
  p.touched = true
  o.filled = o.qty
  o.status = 'ORDER_STATUS_FILLED'
  state.fills.push({ tradeId: state.nextId + 1000n, orderId: o.id, symbol: c.symbol, side: o.side, price, qty: o.qty, tsNs: nowNs() })
}

function placeOrder(req: MockRequest): MockReply {
  const limited = useQuota()
  if (limited !== null) return limited
  const b = req.body
  const c = contractOf(b['symbol'])
  if (c === undefined) return fail(422, 1004, '未知合约')
  const clientId = typeof b['client_order_id'] === 'string' ? b['client_order_id'] : ''
  const dup = state.orders.find((o) => clientId !== '' && o.clientId === clientId)
  if (dup !== undefined) return ok({ exch_order_id: dup.id.toString(), client_order_id: dup.clientId, acct_seq: state.seq.toString(), acct_incarnation: '1' }, 202)
  const side = b['side']
  const tif = b['tif']
  const price = decimalIn(b['price'], c.priceScale)
  const qty = decimalIn(b['qty'], c.qtyScale)
  if (b['type'] !== 'ORDER_TYPE_LIMIT') return fail(422, 1001, '暂不支持市价单')
  if (side !== 'SIDE_BUY' && side !== 'SIDE_SELL') return fail(422, 1001, 'side 必须是 proto 枚举名')
  if (typeof tif !== 'string') return fail(422, 1001, '限价单必须显式给出 tif')
  if (price === null || price === 0n || price % c.tick !== 0n) return fail(422, 1013, '价格不是最小变动价位的整数倍')
  if (qty === null || qty < c.minQty) return fail(422, 1020, '低于最小下单量')
  if (qty % c.step !== 0n) return fail(422, 1014, '数量不是步长的整数倍')
  if (valueOf6(c, qty, price) > BigInt(MAX_ORDER_NOTIONAL.replace('.', ''))) return fail(422, 3002, '单笔名义额超限')
  if (openOrders().length >= MAX_OPEN_ORDERS) return fail(422, 3009, '挂单数超限')
  const reduceOnly = b['reduce_only'] === true
  const p = state.pos.get(c.symbol) as Pos
  if (reduceOnly && (p.net === 0n || (p.net > 0n) === (side === 'SIDE_BUY') || qty > abs(p.net))) return fail(422, 4007, '只减仓校验失败')
  // 会增加敞口的单要有足够的可用余额覆盖初始保证金（只减仓不占）
  if (!reduceOnly && account().free < ceilDiv(valueOf6(c, qty, price), BigInt(p.leverage))) return fail(422, 3001, '保证金或余额不足')
  const marketable = side === 'SIDE_BUY' ? price >= c.mark : price <= c.mark
  const order: Order = { id: state.nextId++, clientId, symbol: c.symbol, side, tif, price, qty, filled: 0n, status: 'ORDER_STATUS_NEW', errCode: 0, errMsg: '', reduceOnly, tsNs: nowNs() }
  state.orders.push(order)
  state.seq += 1n
  if (marketable) {
    if (tif === 'TIME_IN_FORCE_POST_ONLY') { order.status = 'ORDER_STATUS_REJECTED'; order.errCode = 4005; order.errMsg = '只挂单的委托会立即成交，被拒绝' } else applyFill(c, order, c.mark)
  } else if (tif === 'TIME_IN_FORCE_IOC' || tif === 'TIME_IN_FORCE_FOK') {
    order.status = 'ORDER_STATUS_CANCELED' // 没有对手价：立即成交剩余撤销
  }
  return ok({ exch_order_id: order.id.toString(), client_order_id: order.clientId, acct_seq: state.seq.toString(), acct_incarnation: '1' }, 202)
}

const orderWire = (o: Order) => {
  const c = contractOf(o.symbol) as Contract
  const iso = dateFromNs(o.tsNs).toISOString()
  return {
    exch_order_id: o.id.toString(), client_order_id: o.clientId, symbol: o.symbol, side: o.side, type: 'ORDER_TYPE_LIMIT', tif: o.tif,
    price: formatFixed(o.price, c.priceScale), qty: formatFixed(o.qty, c.qtyScale), filled_qty: formatFixed(o.filled, c.qtyScale),
    remaining_qty: formatFixed(o.status === 'ORDER_STATUS_NEW' ? o.qty - o.filled : 0n, c.qtyScale), status: o.status, err_code: o.errCode, err_msg: o.errMsg,
    ts_ns: o.tsNs.toString(), created_at: iso, updated_at: iso, avg_price: formatFixed(o.filled > 0n ? o.price : 0n, c.priceScale), fee: null, fee_asset: null,
  }
}

/** 一页的条数：1 到 1000，默认 500（不是这个形状就按默认）。 */
function limitOf(q: URLSearchParams): number {
  const raw = q.get('limit')
  const n: unknown = raw !== null && /^[0-9]{1,4}$/.test(raw) ? JSON.parse(raw) : 500
  return typeof n === 'number' ? Math.min(1000, Math.max(1, n)) : 500
}

function listOrders(q: URLSearchParams): MockReply {
  const status = q.get('status')
  const symbol = q.get('symbol')
  const before = q.get('before_id')
  const cursor = q.get('cursor')
  if (before !== null && cursor !== null) return fail(422, 1001, 'cursor and before_id are mutually exclusive')
  const limit = limitOf(q)
  let rows = state.orders.filter((o) => symbol === null || o.symbol === symbol)
  if (status === 'open') rows = rows.filter((o) => o.status === 'ORDER_STATUS_NEW')
  else if (status === 'closed') rows = rows.filter((o) => o.status !== 'ORDER_STATUS_NEW')
  else if (status !== null) rows = rows.filter((o) => o.status === status)
  rows = [...rows].sort((a, b) => (a.id < b.id ? 1 : -1))
  if (before !== null && /^\d+$/.test(before)) rows = rows.filter((o) => o.id < BigInt(before))
  if (cursor !== null) {
    const offset = rows.findIndex((o) => `mock-order:${o.id}` === cursor)
    if (offset === -1) return fail(409, 6010, 'order cursor is no longer valid', 'RETRY_AFTER_OWN_ACTION')
    rows = rows.slice(offset + 1)
  }
  const page = rows.slice(0, limit)
  const reply = ok(page.map(orderWire))
  const last = page.at(-1)
  if (last !== undefined && page.length === limit) reply.headers = { 'X-Next-Cursor': `mock-order:${last.id}` }
  return reply
}

function lookupOrder(q: URLSearchParams): MockReply {
  const id = q.get('order_id')
  const clientId = q.get('client_order_id')
  const order = state.orders.find((o) => id !== null ? o.id.toString() === id : o.clientId === clientId)
  return order === undefined ? fail(404, 1017, '委托不存在') : ok(orderWire(order))
}

function listFills(q: URLSearchParams): MockReply {
  const symbol = q.get('symbol')
  const limit = limitOf(q)
  const rows = state.fills.filter((f) => symbol === null || f.symbol === symbol).slice(-limit)
  return ok(rows.map((f) => {
    const c = contractOf(f.symbol) as Contract
    return { trade_id: f.tradeId.toString(), exch_order_id: f.orderId.toString(), symbol: f.symbol, side: f.side, price: formatFixed(f.price, c.priceScale), qty: formatFixed(f.qty, c.qtyScale), role: 'LIQUIDITY_TAKER', ts_ns: f.tsNs.toString(), fee: null, fee_asset: null }
  }))
}

function cancelOne(q: URLSearchParams): MockReply {
  const limited = useQuota()
  if (limited !== null) return limited
  const id = q.get('order_id')
  const o = id !== null && /^\d+$/.test(id) ? state.orders.find((x) => x.id === BigInt(id) && x.status === 'ORDER_STATUS_NEW') : undefined
  if (o === undefined) return fail(404, 1017, '委托不存在或已了结')
  o.status = 'ORDER_STATUS_CANCELED'
  state.seq += 1n
  return ok({ exch_order_id: o.id.toString(), client_order_id: o.clientId }, 202)
}

function cancelAll(q: URLSearchParams): MockReply {
  const limited = useQuota()
  if (limited !== null) return limited
  const symbol = q.get('symbol')
  if (symbol === null || contractOf(symbol) === undefined) return fail(422, 1001, '必须给出 symbol 或 all=true')
  const mine = openOrders(symbol)
  for (const o of mine) o.status = 'ORDER_STATUS_CANCELED'
  state.seq += 1n
  return ok({ accepted: String(mine.length), skipped: '0', failed: '0', more: false })
}

function handle(req: MockRequest): MockReply | null {
  const route = `${req.method.toUpperCase()} ${req.path}`
  switch (route) {
    case `GET ${V1}/balance`: return ok(balanceWire())
    case `GET ${V1}/positions`: return ok(positionsWire())
    case `GET ${V1}/risk-params`: {
      const symbol = req.query.get('symbol')
      if (symbol !== null && contractOf(symbol) === undefined) return fail(422, 1004, '未知合约')
      return ok(riskParamsWire(symbol))
    }
    case `GET ${V1}/platform-status`: return ok({ state: 'RUNNING' })
    case `POST ${V1}/leverage`: return setLeverage(req)
    case `POST ${V1}/margin-mode`: return setMode(req)
    case `POST ${V1}/isolated-margin`: return adjustIsolated(req)
    case `GET ${V1}/order-quota`: return ok(quotaWire())
    case `POST ${V1}/orders`: return placeOrder(req)
    case `GET ${V1}/orders`: return listOrders(req.query)
    case `GET ${V1}/order`: return lookupOrder(req.query)
    case `DELETE ${V1}/orders`: return cancelAll(req.query)
    case `DELETE ${V1}/order`: return cancelOne(req.query)
    case `GET ${V1}/fills`: return listFills(req.query)
    default: return null
  }
}

const PATHS = new Set([`${V1}/balance`, `${V1}/positions`, `${V1}/risk-params`, `${V1}/platform-status`, `${V1}/leverage`, `${V1}/margin-mode`, `${V1}/isolated-margin`, `${V1}/order-quota`, `${V1}/orders`, `${V1}/order`, `${V1}/fills`])

// ---- 私有连接的替身 ----

class FakePrivateSocket {
  onopen: ((ev: unknown) => void) | null = null
  onmessage: ((ev: { data: unknown }) => void) | null = null
  onclose: ((ev: unknown) => void) | null = null
  onerror: ((ev: unknown) => void) | null = null
  readyState = 0
  private closed = false
  constructor() {
    setTimeout(() => { if (!this.closed) { this.readyState = 1; this.onopen?.({}) } }, 0)
  }
  send(data: string): void {
    const m = JSON.parse(data) as { op?: string; req_id?: string; channels?: string[] }
    // 登录得 ack；订阅每个频道得一帧 subscribed（真网关的样子），退订不回
    const replies: unknown[] = m.op === 'login'
      ? [{ type: 'ack', op: 'login', req_id: m.req_id, data: { account: '57755', expires_at: new Date(Date.now() + 8 * 3_600_000).toISOString() } }]
      : m.op === 'subscribe' ? (m.channels ?? []).map((channel) => ({ channel, type: 'subscribed' })) : []
    setTimeout(() => { if (!this.closed) for (const r of replies) this.onmessage?.({ data: JSON.stringify(r) }) }, 0)
  }
  close(): void { this.closed = true; this.readyState = 3 }
}

function installPrivateSocket(): () => void {
  const Real = window.WebSocket
  const isPrivate = (url: string) => /\/api\/v1\/ws$/.test(url.split('?')[0] ?? '')
  const Facade = function (this: unknown, url: string | URL, protocols?: string | string[]) {
    const u = String(url)
    return isPrivate(u) ? new FakePrivateSocket() : new Real(u, protocols)
  } as unknown as typeof WebSocket
  Object.assign(Facade, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 })
  window.WebSocket = Facade
  return () => { if (window.WebSocket === Facade) window.WebSocket = Real }
}

/** 装上模拟（外壳路由＋私有连接替身），返回摘除函数。 */
export function installTradeMock(opts: { delayMs?: number; privateSocket?: boolean } = {}): () => void {
  const off = registerMockRoute({ name: 'trade', match: (path) => PATHS.has(path), handle, delayMs: opts.delayMs ?? 120 })
  // 私有连接的替身只有在模拟令牌登录时才需要（真后端不认模拟令牌）；用真账号登录时不替身，真下单走真后端
  const offWs = opts.privateSocket === false ? () => undefined : installPrivateSocket()
  return () => { off(); offWs() }
}
