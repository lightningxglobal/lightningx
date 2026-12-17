import { ApiError, ERR_FORBIDDEN, UnreachableError, type AdminApi } from '../client.ts'
import type { InstrumentAsset, InstrumentAssetRegisterResponse, InstrumentBootstrapRequest, InstrumentDelistRequest, InstrumentListRequest, InstrumentRegisterRequest, InstrumentRiskSection, InstrumentRiskUpdateRequest, InstrumentsResponse, InstrumentUpdateRequest, InstrumentWriteResponse } from '../generated/adminApi.ts'
import { MOCK_INSTRUMENTS } from './market.ts'
import type { MatcherAddResponse } from '../generated/adminApi.ts'
import { derivedId, err } from './writes.ts'

// 合约目录读口与登记／上币／下币的有状态 mock（对应后端 internal/adminapi/catalog.go；仅 mock 构建引用）。
// 状态机与后端 internal/adminapi/catalogpkg 一致：登记 → registered；上币 → listed（只对 registered 有效）；
// 下币 mode=delisting → delisting（只对 listed 有效）；mode=delisted → delisted（只对 delisting 有效）；mode 的封闭集合是 {delisting, delisted}。
// 拒绝原因词：symbol_exists／invalid_instrument／not_registered／already_listed／symbol_not_found／invalid_mode／not_listed／
// not_delisting／already_delisting／already_delisted（unknown_asset、request_id_conflict、not_bootstrapped、catalog_not_superset、invalid_request
// 要数据库或请求号账本，mock 不模拟；其中 unknown_asset：登记的资产代码是 NOASSET 时拒绝，便于演示）。
// 每次写产生新 release，adopted_by 先为空（待各子系统采用，采用的定序指令是风控侧缺口）。
// 同一个幂等键重放返回已存结果（replayed:true）；同键异体 6002。
// 上币请求带的 risk 原样存下，读口对已上币、下币登记中的合约给出；种子里已上币的合约都带同一组参数（SEED_RISK）。
// 种子：目录里是公共合约表的那些合约（已上币；LINK_USDT 已摘牌）；另有已登记未上币的 REG_USDT（演示『上币』）；
//   登记 BTC_USDT（已存在）→ 409/6006 symbol_exists；base_asset 等于 quote_asset → 409/6006 invalid_instrument；
//   登记 FLAKY_USDT 第一次「结果未知」（9001 catalog_unknown，其实已发布），同键重试收口；
//   上币未登记的合约 → not_registered；重复上币 → already_listed；合约不存在 → symbol_not_found；
//   另有下币中的 OLD_USDT（演示『完成摘牌』）。
// 修改参数（updateInstrument）：只对 registered／listed 有效（其余 not_updatable）；base_revision 与该合约当前修订不符 revision_conflict；
//   listed 必须已暂停（本 mock 以公共合约表里的 HALTED 为准，种子里只有 BNB_USDT；测试可用 deps.halted 覆盖）否则 instrument_not_halted；
//   规则同后端：tick／step 只许更细（新值整除旧值）、min_price 只许降低、max_price 只许升高、最小数量提高只在 registered、最大数量任意；没有值变化 no_change。成功后该合约修订号加一。
// 场景：?scenario=catalog-not-supported｜catalog-unavailable｜catalog-unauthorized｜catalog-unknown｜catalog-not-configured｜catalog-adopted｜catalog-truncated｜catalog-no-funding（已上币合约里只有 BTC_USDT 带资金费，其余没有：演示给先于规则上市的永续补资金费）｜catalog-no-risk（ETH_USDT 已上币但库里没有存风险参数：演示 no_risk_section）｜catalog-empty（目录库还没有任何 release：读口 unavailable／not bootstrapped，写只有初始化可用，成功后进入正常目录；已有 release 时初始化回 already_bootstrapped）

export const CATALOG_SCENARIOS = ['catalog-not-supported', 'catalog-unavailable', 'catalog-unauthorized', 'catalog-unknown', 'catalog-not-configured', 'catalog-adopted', 'catalog-truncated', 'catalog-empty', 'catalog-no-funding', 'catalog-no-risk'] as const
export type CatalogScenario = (typeof CATALOG_SCENARIOS)[number]

interface Item {
  symbol: string
  // 产品类型：永续上币必须带资金费，交割不许带（与后端 catalogpkg.FundingRule 一致）
  product: 'PERPETUAL' | 'FUTURE'
  status: 'registered' | 'listed' | 'delisting' | 'delisted'
  // 拥有该合约的撮合实例（目录归属表；登记后永不可改，创世的合约都在实例 1）
  matcher_instance: number
  base: string
  quote: string
  tick: string
  step: string
  revision: number
  price_scale: number
  qty_scale: number
  min_price: string
  max_price: string
  limit_tifs: number
  market_tifs: number
  limit: QtyRule
  market: QtyRule
  // 上币时写下的风险参数（读口只对已上币、下币登记中的合约给出）
  risk?: InstrumentRiskSection & { market_ioc_enabled?: boolean }
}

// 种子里已上币合约的风险参数（金额是 USDT 最小单位，精度 5：500000 USDT、2500000 USDT）
const SEED_RISK: InstrumentRiskSection = {
  brackets: [
    { max_notional: '50000000000', im_bps: 50, mm_bps: 25 },
    { max_notional: '250000000000', im_bps: 100, mm_bps: 50 },
  ],
  maker_fee_bps: 2,
  taker_fee_bps: 5,
  protection_band_bps: 500,
  liquidation_fee_bps: 10,
  limit_band_bps: 5000,
  max_open_orders: 200,
  funding: { interval_ms: 28800000, interest: 10000, clamp_band: 50000, impact_margin_notional: '12500000' },
}

// 目录自己记的交易模式（与后端 catalogpkg 一致）：已登记 HALTED，已上币 OPEN，下币登记与已摘牌 CLOSE_ONLY。
// 创世里至少拥有一个合约的撮合实例（后端：登记指定的实例必须在其中，否则 unknown_matcher_instance）。mock 的创世都在实例 1。
const GENESIS_INSTANCES: readonly number[] = [1]

const modeOf = (status: Item['status']): 'OPEN' | 'HALTED' | 'CLOSE_ONLY' => (status === 'registered' ? 'HALTED' : status === 'listed' ? 'OPEN' : 'CLOSE_ONLY')

interface QtyRule {
  step: string
  min: string
  max: string
}

export interface CatalogMockDeps {
  scenario: string
  who: () => { operator: string; permissions: ReadonlySet<string> }
  // 合约在所有风控组都已暂停吗（默认：公共合约表里是 HALTED）
  halted?: (symbol: string) => boolean
}

type Methods = Pick<AdminApi, 'getInstrumentCatalog' | 'getInstrumentAssets' | 'registerInstrumentAsset' | 'bootstrapInstruments' | 'registerInstrument' | 'listInstrument' | 'updateInstrument' | 'updateInstrumentRisk' | 'delistInstrument' | 'addMatcherInstrument'>

interface Stored {
  digest: string
  resp: InstrumentWriteResponse | null
  error: ApiError | null
}

// catalog-adopted 场景里报告采用的子系统（仅 mock；页面不据此判断，只逐个列出 adopted_by 的事实）。
const ADOPTERS = ['riskd', 'matcherd', 'mdsd', 'gatewayd']

// 十进制字符串 → 放大到 18 位小数的整数；格式不对或小数位超过 scale 返回 null（对应后端 invalid_request）
function raw(v: unknown, scale: number): bigint | null {
  if (typeof v !== 'string' || !/^(0|[1-9][0-9]{0,29})(\.[0-9]{1,18})?$/.test(v)) return null
  const [w = '0', f = ''] = v.split('.')
  if (f.length > scale) return null
  return BigInt(w + f.padEnd(18, '0'))
}

// 修改已上币合约的资金费或市价 IOC 设置。
function applyRisk(it: Item | undefined, req: InstrumentRiskUpdateRequest): string | null {
  const f = req.funding
  if (!f && req.market_ioc_enabled === undefined) throw err(422, 1001, 'funding or market_ioc_enabled is required')
  if (f) {
    const ms = f.interval_ms
    if (!Number.isInteger(ms) || ms < 5000 || ms % 1000 !== 0 || 86400000 % ms !== 0 || Math.abs(f.interest) > 1000000 || f.clamp_band < 1 || f.clamp_band > 10000000 || !/^[1-9][0-9]*$/.test(f.impact_margin_notional)) {
      throw err(422, 1001, 'funding is out of range')
    }
  }
  if (!it) return 'symbol_not_found'
  if (f && it.product === 'FUTURE') throw err(422, 1001, 'funding must be left out for a FUTURE instrument')
  if (it.status !== 'listed') return 'not_updatable'
  if (req.base_revision !== String(it.revision)) return 'revision_conflict'
  if (!it.risk) return 'no_risk_section'
  const cur = it.risk.funding
  if (f && cur && cur.interval_ms !== f.interval_ms) return 'funding_interval_fixed'
  const fundingChanged = f && (!cur || cur.interest !== f.interest || cur.clamp_band !== f.clamp_band || cur.impact_margin_notional !== f.impact_margin_notional)
  const active = req.market_ioc_enabled ?? it.risk.market_ioc_enabled ?? false
  if (!fundingChanged && active === (it.risk.market_ioc_enabled ?? false)) return 'no_change'
  if (active && (it.market_tifs & 1) === 0) return 'invalid_request'
  if (f) it.risk.funding = { ...f }
  if (active) it.risk.market_ioc_enabled = true
  else delete it.risk.market_ioc_enabled
  it.revision += 1
  return null
}

// 按后端 catalogpkg/update.go 的规则改一个合约；返回拒绝原因词，成功返回 null（并就地改好、修订号加一）。
function applyUpdate(it: Item, req: InstrumentUpdateRequest, halted: boolean): string | null {
  if (it.status !== 'registered' && it.status !== 'listed') return 'not_updatable'
  if (req.base_revision !== String(it.revision)) return 'revision_conflict'
  if (it.status === 'listed' && !halted) return 'instrument_not_halted'
  const ch = req.changes
  const next: Item = structuredClone(it)
  let changed = false
  const price = (cur: string, v: string | undefined, ok: (n: bigint, c: bigint) => boolean, reason: string): string | null | undefined => {
    if (v === undefined) return undefined
    const n = raw(v, it.price_scale)
    const c = raw(cur, 18)
    if (n === null || c === null || n <= 0n) return 'invalid_request'
    if (!ok(n, c)) return reason
    if (n !== c) changed = true
    return null
  }
  const apply = (r: string | null | undefined): string | null => (r === undefined || r === null ? null : r)
  const rules: [string | undefined, string, (n: bigint, c: bigint) => boolean, string, (v: string) => void][] = [
    [ch.tick_size, it.tick, (n, c) => c % n === 0n, 'tick_not_refinement', (v) => (next.tick = v)],
    [ch.min_price, it.min_price, (n, c) => n <= c, 'price_band_narrowed', (v) => (next.min_price = v)],
    [ch.max_price, it.max_price, (n, c) => n >= c, 'price_band_narrowed', (v) => (next.max_price = v)],
  ]
  for (const [v, cur, ok, reason, set] of rules) {
    const r = apply(price(cur, v, ok, reason))
    if (r !== null) return r
    if (v !== undefined) set(v)
  }
  for (const side of ['limit', 'market'] as const) {
    const c = ch[side]
    if (c === undefined) continue
    const qty = (cur: string, v: string | undefined, ok: (n: bigint, c: bigint) => boolean, reason: string, set: (v: string) => void): string | null => {
      if (v === undefined) return null
      const n = raw(v, it.qty_scale)
      const o = raw(cur, 18)
      if (n === null || o === null || n <= 0n) return 'invalid_request'
      if (!ok(n, o)) return reason
      if (n !== o) changed = true
      set(v)
      return null
    }
    const cur = it[side]
    const r =
      qty(cur.step, c.step, (n, o) => o % n === 0n, 'step_not_refinement', (v) => (next[side].step = v)) ??
      qty(cur.min, c.min, (n, o) => n <= o || it.status === 'registered', 'min_qty_raised', (v) => (next[side].min = v)) ??
      qty(cur.max, c.max, () => true, 'x', (v) => (next[side].max = v))
    if (r !== null) return r
  }
  if (ch.market_tifs !== undefined && it.risk?.market_ioc_enabled && (ch.market_tifs & 1) === 0) return 'invalid_request'
  for (const [k, v, max] of [['limit_tifs', ch.limit_tifs, 15], ['market_tifs', ch.market_tifs, 3]] as const) {
    if (v === undefined) continue
    if (!Number.isInteger(v) || v < 1 || v > max) return 'invalid_request'
    if (v !== it[k]) changed = true
    next[k] = v
  }
  if (!changed) return Object.keys(ch).length === 0 ? 'invalid_request' : 'no_change'
  Object.assign(it, next, { revision: it.revision + 1 })
  return null
}

export function createCatalogMock(deps: CatalogMockDeps): Methods {
  const seed = (symbol: string, status: Item['status'], base: string, quote: string, tick: string, step: string, ps: number, qs: number): Item => ({
    symbol,
    product: 'PERPETUAL',
    status,
    matcher_instance: 1,
    base,
    quote,
    tick,
    step,
    revision: 1,
    price_scale: ps,
    qty_scale: qs,
    min_price: tick,
    max_price: '1000000',
    limit_tifs: 15,
    market_tifs: 3,
    limit: { step, min: step, max: '1000' },
    market: { step, min: step, max: '100' },
  })
  const items: Item[] = MOCK_INSTRUMENTS.map((i) => seed(i.symbol, i.symbol === 'LINK_USDT' ? 'delisted' : 'listed', i.base_asset ?? '', i.quote_asset ?? '', i.tick_size, i.step_size, i.price_scale, i.qty_scale))
  for (const it of items) if (it.status === 'listed') it.risk = structuredClone(SEED_RISK)
  if (deps.scenario === 'catalog-no-risk') for (const it of items) if (it.symbol === 'ETH_USDT') delete it.risk
  if (deps.scenario === 'catalog-no-funding') for (const it of items) if (it.risk && it.symbol !== 'BTC_USDT') delete it.risk.funding
  items.push(seed('REG_USDT', 'registered', 'REG', 'USDT', '0.01', '0.001', 2, 3))
  items.push(seed('OLD_USDT', 'delisting', 'OLD', 'USDT', '0.01', '0.001', 2, 3))
  const isHalted = deps.halted ?? ((symbol: string) => MOCK_INSTRUMENTS.some((i) => i.symbol === symbol && i.trading_state === 'HALTED'))
  let seq = 41
  let publishedAt = '2026-11-20T08:00:00Z'
  const releaseId = () => `rel-${String(seq).padStart(4, '0')}`
  const hashOf = () => `${(seq * 2654435761 >>> 0).toString(16).padStart(8, '0')}${'ab12cd34'.repeat(7)}`
  const seen = new Map<string, Stored>()
  const hung = new Set<string>()
  const need = (p: string): void => {
    if (!deps.who().permissions.has(p)) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
  }
  let bootstrapped = deps.scenario !== 'catalog-empty'
  const assets: InstrumentAsset[] = bootstrapped
    ? [...new Set(items.flatMap((item) => [item.base, item.quote]))].map((code, index) => ({ id: String(index + 1), code, amount_scale: code === 'USDT' ? '5' : '8' }))
    : []
  const assetReceipts = new Map<string, { digest: string; response: InstrumentAssetRegisterResponse }>()
  const matcherReceipts = new Map<string, { digest: string; response: MatcherAddResponse }>()
  const refused = (reason: string): ApiError => err(409, 6006, `the catalog refused the write: ${reason}`, { data: [{ name: 'reason', value: reason }] })
  const named = (): Pick<InstrumentsResponse, 'status' | 'unavailable'> | null => {
    switch (deps.scenario) {
      case 'catalog-not-supported':
        return { status: 'not_supported' }
      case 'catalog-unauthorized':
        return { status: 'unauthorized' }
      case 'catalog-unknown':
        return { status: 'unknown' }
      case 'catalog-not-configured':
        return { status: 'not_configured' }
      case 'catalog-unavailable':
        return { status: 'unavailable', unavailable: 'warming_up' }
      default:
        return bootstrapped ? null : { status: 'unavailable', unavailable: 'not bootstrapped' }
    }
  }
  // catalog-empty：还没有任何 release（初始化之前）；初始化成功后清零，之后和别的场景一样
  const adoptedBy = (): { subsystem: string; release_id: string }[] => (deps.scenario === 'catalog-adopted' ? ADOPTERS.map((s) => ({ subsystem: s, release_id: releaseId() })) : [])

  async function write(op: 'bootstrap' | 'register' | 'list' | 'update' | 'risk' | 'delist', target: string, body: InstrumentBootstrapRequest | InstrumentRegisterRequest | InstrumentListRequest | InstrumentUpdateRequest | InstrumentRiskUpdateRequest | InstrumentDelistRequest, o: { idempotencyKey: string }): Promise<InstrumentWriteResponse> {
    need(op === 'risk' ? 'instrument.update' : `instrument.${op}`)
    if (deps.scenario === 'write-down') throw new UnreachableError()
    const digest = JSON.stringify([op, target, body])
    const derived = derivedId(`${deps.who().operator}|${op}Instrument|${target}|${o.idempotencyKey}`)
    const prior = seen.get(derived)
    if (prior) {
      if (prior.digest !== digest) throw err(409, 6002, 'this Idempotency-Key was used with a different request', { retry: 'RETRY_AFTER_OWN_ACTION' })
      if (prior.error) throw prior.error
      return { ...(prior.resp as InstrumentWriteResponse), replayed: true }
    }
    const done = (resp: InstrumentWriteResponse): InstrumentWriteResponse => {
      seen.set(derived, { digest, resp, error: null })
      return resp
    }
    const fail = (e: ApiError): never => {
      seen.set(derived, { digest, resp: null, error: e })
      throw e
    }
    if (deps.scenario === 'catalog-not-supported') {
      return done({ replayed: false, derived_request_id: derived, ref: body.ref, applied: false, result: 'not_supported', message: '合约目录服务暂不支持登记／上币／下币' })
    }
    if (op === 'bootstrap') {
      const b = body as InstrumentBootstrapRequest
      if (bootstrapped) fail(refused('already_bootstrapped'))
      const codes = new Map(b.assets.map((a) => [a.code, a]))
      for (const inst of b.instruments) {
        if (![inst.base_asset, inst.quote_asset, inst.settle_asset].every((c) => codes.has(c))) fail(refused('unknown_asset'))
        if (inst.base_asset === inst.quote_asset) fail(refused('invalid_instrument'))
      }
      items.length = 0
      for (const inst of b.instruments) {
        items.push({
          ...seed(inst.symbol, 'registered', inst.base_asset, inst.quote_asset, inst.tick_size, inst.step_size, inst.price_scale, inst.qty_scale),
          matcher_instance: inst.matcher_instance,
          limit: { step: inst.step_size, min: inst.min_qty, max: inst.max_qty_limit },
          market: { step: inst.step_size, min: inst.min_qty, max: inst.max_qty_market },
        })
      }
      assets.splice(0, assets.length, ...b.assets.map((asset) => ({ ...asset, id: String(asset.id), amount_scale: String(asset.amount_scale) })))
      bootstrapped = true
    } else if (op === 'register') {
      const inst = (body as InstrumentRegisterRequest).instrument
      if (!GENESIS_INSTANCES.includes(inst.matcher_instance)) fail(refused('unknown_matcher_instance'))
      if (items.some((i) => i.symbol === inst.symbol)) fail(refused('symbol_exists'))
      if ([inst.base_asset, inst.quote_asset, inst.settle_asset].includes('NOASSET')) fail(refused('unknown_asset'))
      if (inst.base_asset === inst.quote_asset) fail(refused('invalid_instrument'))
      items.push({
        ...seed(inst.symbol, 'registered', inst.base_asset, inst.quote_asset, inst.tick_size, inst.step_size, inst.price_scale, inst.qty_scale),
        matcher_instance: inst.matcher_instance,
        product: inst.product === 'FUTURE' ? 'FUTURE' : 'PERPETUAL',
        limit: { step: inst.step_size, min: inst.min_qty, max: inst.max_qty_limit },
        market: { step: inst.step_size, min: inst.min_qty, max: inst.max_qty_market },
      })
    } else if (op === 'update') {
      const req = body as InstrumentUpdateRequest
      const it = items.find((i) => i.symbol === target)
      if (!it) fail(refused('symbol_not_found'))
      else {
        const msg = applyUpdate(it, req, isHalted(target))
        if (msg !== null) fail(refused(msg))
      }
    } else if (op === 'risk') {
      const msg = applyRisk(items.find((i) => i.symbol === target), body as InstrumentRiskUpdateRequest)
      if (msg !== null) fail(refused(msg))
    } else if (op === 'list') {
      const it = items.find((i) => i.symbol === target)
      if (!it) fail(refused('symbol_not_found'))
      else if (it.status === 'registered') {
        const risk = (body as InstrumentListRequest).risk
        if (it.product === 'PERPETUAL' && !risk.funding) throw err(422, 1001, 'risk.funding is required for a PERPETUAL instrument')
        if (it.product === 'FUTURE' && risk.funding) throw err(422, 1001, 'risk.funding must be left out for a FUTURE instrument')
        it.status = 'listed'
        it.risk = structuredClone(risk)
      }
      else if (it.status === 'listed') fail(refused('already_listed'))
      else fail(refused('not_registered'))
    } else {
      const mode = (body as InstrumentDelistRequest).mode
      const it = items.find((i) => i.symbol === target)
      if (mode !== 'delisting' && mode !== 'delisted') fail(refused('invalid_mode'))
      else if (!it) fail(refused('symbol_not_found'))
      else if (it.status === 'registered') fail(refused('not_listed'))
      else if (it.status === 'delisted') fail(refused('already_delisted'))
      else if (mode === 'delisting' && it.status === 'delisting') fail(refused('already_delisting'))
      else if (mode === 'delisted' && it.status !== 'delisting') fail(refused('not_delisting'))
      else it.status = mode
    }
    seq += 1
    publishedAt = new Date().toISOString()
    const resp = done({ replayed: false, derived_request_id: derived, ref: body.ref, applied: true, result: 'applied', release_id: releaseId(), content_hash: hashOf(), published: true, adopted_by: adoptedBy() })
    // 结果未知：其实已发布，第一次回 9001；同键重放收口（返回已存结果）。
    if (op === 'register' && target === 'FLAKY_USDT' && !hung.has(target)) {
      hung.add(target)
      throw err(503, 9001, 'the catalog gave no usable answer and the write may have been applied; repeat with the same Idempotency-Key', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'catalog_unknown' })
    }
    return resp
  }

  return {
    async addMatcherInstrument(b, o) {
      need('instrument.list')
      // AVAX 的合约号在目录侧已分配，公共行情 mock 暂未对外提供。
      const symbol = MOCK_INSTRUMENTS.find((i) => i.instrument === b.instrument_id)?.symbol ?? (b.instrument_id === 12 ? 'AVAX_USDT' : undefined)
      const item = items.find((i) => i.symbol === symbol)
      if (!item) throw err(404, 1017, 'unknown_instrument', { data: [{ name: 'reason', value: 'unknown_instrument' }] })
      if (item.status !== 'listed') throw refused('instrument_not_addable')
      if (item.matcher_instance !== b.instance || b.confirm !== `${symbol}:${b.instrument_id}`) throw err(422, 1001, 'matcher owner or confirmation does not match')
      const key = `${deps.who().operator}|matcherAdd|${o.idempotencyKey}`
      const digest = JSON.stringify(b)
      const prior = matcherReceipts.get(key)
      if (prior) {
        if (prior.digest !== digest) throw err(409, 6002, 'Idempotency-Key already used')
        return { ...prior.response, replayed: true }
      }
      const response: MatcherAddResponse = {
        replayed: false, derived_request_id: derivedId(key), ref: b.ref, action: 'matcher_add', result: 'applied', event_recorded: false,
        matcher: { instance: String(b.instance), instrument_id: String(b.instrument_id), outcome: 'queued', message: 'the command was queued for sending' },
      }
      matcherReceipts.set(key, { digest, response })
      return response
    },
    async getInstrumentCatalog(): Promise<InstrumentsResponse> {
      need('state.read')
      const n = named()
      if (n) return { ...n, ...(n.status === 'unavailable' ? { as_of: '8812001', source: 'catalog-dev' } : {}) }
      const cut = deps.scenario === 'catalog-truncated'
      return {
        status: 'ok',
        release_id: releaseId(),
        content_hash: hashOf(),
        published_at: publishedAt,
        as_of: '8812001',
        source: 'catalog-dev',
        limit_max: cut ? '5' : '1000',
        truncated: cut,
        adopted_by: adoptedBy(),
        items: structuredClone(cut ? items.slice(0, 5) : items).map(({ risk, ...i }) => ({ ...i, revision: String(i.revision), trading_mode: modeOf(i.status), ...(risk && (i.status === 'listed' || i.status === 'delisting') ? { risk } : {}) })),
      }
    },
    async getInstrumentAssets() {
      need('state.read')
      return { status: 'ok', items: structuredClone(assets) }
    },
    async registerInstrumentAsset(body, o) {
      need('instrument.asset.register')
      const derived = derivedId(`${deps.who().operator}|registerInstrumentAsset|${o.idempotencyKey}`)
      const digest = JSON.stringify(body)
      const existing = assetReceipts.get(derived)
      if (existing) {
        if (existing.digest !== digest) throw err(409, 6002, 'Idempotency-Key was already used')
        return { ...existing.response, replayed: true }
      }
      if (!bootstrapped) throw refused('not_bootstrapped')
      if (assets.some((asset) => asset.code === body.code)) throw refused('asset_exists')
      const lastId = assets.reduce((largest, asset) => {
        const id = BigInt(asset.id)
        return id > largest ? id : largest
      }, 0n)
      const asset = { id: String(lastId + 1n), code: body.code, amount_scale: String(body.amount_scale) }
      assets.push(asset)
      const response: InstrumentAssetRegisterResponse = { result: 'applied', applied: true, replayed: false, derived_request_id: derived, ref: body.ref, asset }
      assetReceipts.set(derived, { digest, response })
      return response
    },
    bootstrapInstruments: (body, o) => write('bootstrap', 'catalog', body, o),
    registerInstrument: (body, o) => write('register', body.instrument.symbol, body, o),
    listInstrument: (symbol, body, o) => write('list', symbol, body, o),
    updateInstrument: (symbol, body, o) => write('update', symbol, body, o),
    updateInstrumentRisk: (symbol, body, o) => write('risk', symbol, body, o),
    delistInstrument: (symbol, body, o) => write('delist', symbol, body, o),
  }
}
