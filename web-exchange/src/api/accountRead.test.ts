import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  accountFrameFromWire,
  balanceFromWire,
  decFromWire,
  getBalance,
  getPositions,
  positionsFrameFromWire,
  positionsFromWire,
} from './accountRead'

type Json = Record<string, unknown>

function stubFetch(body: unknown) {
  const fn = vi.fn<typeof fetch>(async () => new Response(JSON.stringify(body), { status: 200 }))
  vi.stubGlobal('fetch', fn)
  return fn
}

afterEach(() => vi.unstubAllGlobals())

// docs/web-api/openapi.yaml:2490（GET /api/v1/balance 的 200 示例 ok）
const balance = (): Json => ({
  account: '2147483649', incarnation: '1', acct_seq: '88', event_time_ns: '1793500000000000000', status: [],
  liquidating: false, stale: false, causes: [{ kind: 'fill', id: '77' }],
  balances: [
    { asset: 'USDT', asset_id: 3, bucket: 'trading_available', amount: '900.000000' },
    { asset: 'USDT', asset_id: 3, bucket: 'trading_reserved', amount: '0.000000' },
    { asset: 'USDT', asset_id: 3, bucket: 'trading_transfer_out', amount: '0.000000' },
    { asset: 'USDT', asset_id: 3, bucket: 'funding_available', amount: '19000.000000' },
    { asset: 'USDT', asset_id: 3, bucket: 'funding_restricted', amount: '0.000000' },
    { asset: 'USDT', asset_id: 3, bucket: 'funding_withdrawing', amount: '0.000000' },
    { asset: 'USDT', asset_id: 3, bucket: 'position_margin', amount: '0.000000' },
  ],
  risk: [{ asset: 'USDT', asset_id: 3, risk_state: 'healthy', cross_equity: '1000.000000', debt: '0.000000',
    cross_maintenance: '325.500000', cross_initial: '651.000000', cross_upl: '100.000000', cross_funding: '0.000000',
    free: '249.000000', margin_ratio: '0.3255' }],
  assets: [{ asset: 'USDT', asset_id: 3,
    funding: { available: '19000.000000', restricted: '0.000000', total: '19000.000000' },
    trading: { wallet_balance: '900.000000', reserved: '0.000000', position_margin: '0.000000', frozen: '0.000000',
      available: '249.000000', cross_used: '651.000000', unrealized_pnl: '100.000000', funding_accrued: '0.000000',
      margin_balance: '1000.000000', debt: '0.000000', risk_state: 'healthy', cross_margin_ratio: '0.3255' },
    total: '19900.000000', equity: '20000.000000' }],
})

// docs/web-api/openapi.yaml:2563（GET /api/v1/positions 的 200 示例 ok）
const positions = (): Json => ({
  account: '2147483649', incarnation: '1', acct_seq: '12', event_time_ns: '1793500000000000000', status: [],
  liquidating: false, stale: false, causes: [{ kind: 'fill', id: '77' }],
  positions: [{ symbol: 'BTC_USDT', instrument_id: 8, settle_asset: 'USDT', mode: 'cross', leverage: 10,
    net: '1.00000000', cost: '65000.000000', realized: '0.000000', isolated_margin: '0.000000', mark: '65100.00000',
    mark_upl: '100.000000', funding: '0.000000', maintenance: '325.500000', initial: '651.000000', equity: '0.000000',
    risk_state: 'healthy', liquidation_price: '58000.00000', entry_price: '65000.00000' }],
})

/** 取出嵌套对象以便改坏其中一个键。 */
const at = (root: Json, ...keys: (string | number)[]): Json =>
  keys.reduce<unknown>((v, k) => (v as Record<string | number, unknown>)[k], root) as Json

const HEAD_KEYS = ['account', 'incarnation', 'acct_seq', 'event_time_ns', 'status', 'liquidating', 'stale', 'causes']

describe('decFromWire', () => {
  it('保留小数位数，负数与整数都可', () => {
    expect(decFromWire('65123.45000', 'x')).toEqual({ value: 6512345000n, scale: 5 })
    expect(decFromWire('-0.500000', 'x')).toEqual({ value: -500000n, scale: 6 })
    expect(decFromWire('7', 'x')).toEqual({ value: 7n, scale: 0 })
  })

  it('指数、空串、多余前导零都拒收，报错带位置', () => {
    for (const bad of ['1e3', '', '01.5', '.5', ' 1']) expect(() => decFromWire(bad, 'a.b')).toThrow(/a\.b/)
  })
})

describe('balanceFromWire', () => {
  it('契约示例解成精确的 bigint 与小数位数', () => {
    const v = balanceFromWire(balance())
    expect(v.account).toBe(2147483649n)
    expect(v.incarnation).toBe(1n)
    expect(v.acctSeq).toBe(88n)
    expect(v.eventTimeNs).toBe(1793500000000000000n)
    expect(v.status).toEqual([])
    expect(v.liquidating).toBe(false)
    expect(v.stale).toBe(false)
    expect(v.causes).toEqual([{ kind: 'fill', id: 77n }])
    expect(v.balances).toHaveLength(7)
    expect(v.balances[3]).toEqual({ asset: 'USDT', assetId: 3, bucket: 'funding_available', amount: { value: 19000000000n, scale: 6 } })
    expect(v.risk).toEqual([{
      asset: 'USDT', assetId: 3, riskState: 'healthy',
      crossEquity: { value: 1000000000n, scale: 6 }, debt: { value: 0n, scale: 6 },
      crossMaintenance: { value: 325500000n, scale: 6 }, crossInitial: { value: 651000000n, scale: 6 },
      crossUpl: { value: 100000000n, scale: 6 }, crossFunding: { value: 0n, scale: 6 },
      free: { value: 249000000n, scale: 6 }, marginRatio: { value: 3255n, scale: 4 },
    }])
    expect(v.assets).toEqual([{
      asset: 'USDT', assetId: 3,
      funding: { available: { value: 19000000000n, scale: 6 }, restricted: { value: 0n, scale: 6 }, total: { value: 19000000000n, scale: 6 } },
      trading: {
        walletBalance: { value: 900000000n, scale: 6 }, reserved: { value: 0n, scale: 6 },
        positionMargin: { value: 0n, scale: 6 }, frozen: { value: 0n, scale: 6 },
        available: { value: 249000000n, scale: 6 }, debt: { value: 0n, scale: 6 }, riskState: 'healthy',
        crossUsed: { value: 651000000n, scale: 6 }, unrealizedPnl: { value: 100000000n, scale: 6 },
        fundingAccrued: { value: 0n, scale: 6 }, marginBalance: { value: 1000000000n, scale: 6 },
        crossMarginRatio: { value: 3255n, scale: 4 },
      },
      total: { value: 19900000000n, scale: 6 }, equity: { value: 20000000000n, scale: 6 },
    }])
  })

  it('超过 2^53 的金额与序号不丢精度；trading_available 可为负', () => {
    const raw = balance()
    raw['acct_seq'] = '9007199254740993'
    at(raw, 'balances', 0)['amount'] = '-9007199254740.993001'
    const v = balanceFromWire(raw)
    expect(v.acctSeq).toBe(9007199254740993n)
    expect(v.balances[0]?.amount).toEqual({ value: -9007199254740993001n, scale: 6 })
  })

  it.each([...HEAD_KEYS, 'balances', 'risk', 'assets'])('顶层必填键 %s 缺失即抛，报错带路径', (key) => {
    const raw = balance()
    delete raw[key]
    expect(() => balanceFromWire(raw)).toThrow(`balance.${key} 缺失`)
  })

  it.each([
    ['balances', ['asset', 'asset_id', 'bucket', 'amount']],
    ['risk', ['asset', 'asset_id', 'risk_state', 'cross_equity', 'debt', 'cross_maintenance', 'cross_initial', 'cross_upl', 'cross_funding', 'free']],
    ['assets', ['asset', 'asset_id', 'funding', 'trading', 'total']],
    ['causes', ['kind', 'id']],
  ] as const)('%s[0] 的每个必填键缺失即抛', (arr, keys) => {
    for (const key of keys) {
      const raw = balance()
      delete at(raw, arr, 0)[key]
      expect(() => balanceFromWire(raw)).toThrow(`balance.${arr}[0].${key} 缺失`)
    }
  })

  it('assets[0].funding / trading 的每个必填键缺失即抛', () => {
    for (const key of ['available', 'restricted', 'total']) {
      const raw = balance()
      delete at(raw, 'assets', 0, 'funding')[key]
      expect(() => balanceFromWire(raw)).toThrow(`balance.assets[0].funding.${key} 缺失`)
    }
    for (const key of ['wallet_balance', 'reserved', 'position_margin', 'frozen', 'available', 'debt', 'risk_state']) {
      const raw = balance()
      delete at(raw, 'assets', 0, 'trading')[key]
      expect(() => balanceFromWire(raw)).toThrow(`balance.assets[0].trading.${key} 缺失`)
    }
  })

  it('契约写明「不出现」的可选项缺失时是 null，不是 0', () => {
    const raw = balance()
    delete at(raw, 'risk', 0)['margin_ratio']
    const t = at(raw, 'assets', 0, 'trading')
    for (const k of ['cross_used', 'unrealized_pnl', 'funding_accrued', 'margin_balance', 'cross_margin_ratio']) delete t[k]
    delete at(raw, 'assets', 0)['equity']
    const v = balanceFromWire(raw)
    expect(v.risk[0]?.marginRatio).toBeNull()
    expect(v.assets[0]?.trading).toMatchObject({ crossUsed: null, unrealizedPnl: null, fundingAccrued: null, marginBalance: null, crossMarginRatio: null })
    expect(v.assets[0]?.equity).toBeNull()
  })

  it('类型不对即抛：金额是 number、编号是字符串、布尔是字符串、数组是 null、可选项是 null', () => {
    const cases: [(r: Json) => void, string][] = [
      [(r) => { at(r, 'balances', 0)['amount'] = 900 }, 'balance.balances[0].amount 应为字符串'],
      [(r) => { at(r, 'balances', 0)['asset_id'] = '3' }, 'balance.balances[0].asset_id 应为整数'],
      [(r) => { r['account'] = 2147483649 }, 'balance.account 应为字符串'],
      [(r) => { r['acct_seq'] = '1.5' }, 'balance.acct_seq'],
      [(r) => { r['stale'] = 'false' }, 'balance.stale 应为布尔值'],
      [(r) => { r['risk'] = null }, 'balance.risk 应为数组'],
      [(r) => { r['status'] = [1] }, 'balance.status[0] 应为字符串'],
      [(r) => { at(r, 'risk', 0)['free'] = '1e3' }, 'balance.risk[0].free'],
      [(r) => { at(r, 'risk', 0)['margin_ratio'] = null }, 'balance.risk[0].margin_ratio 应为字符串'],
      [(r) => { at(r, 'assets', 0)['trading'] = [] }, 'balance.assets[0].trading 应为对象'],
    ]
    for (const [breakIt, message] of cases) {
      const raw = balance()
      breakIt(raw)
      expect(() => balanceFromWire(raw)).toThrow(message)
    }
    expect(() => balanceFromWire(null)).toThrow('balance 应为对象')
  })

  it('risk_state 是封闭枚举：未知值即抛（risk 与 assets[].trading 两处）', () => {
    const a = balance()
    at(a, 'risk', 0)['risk_state'] = 'bankrupt'
    expect(() => balanceFromWire(a)).toThrow('balance.risk[0].risk_state 不是已知枚举名：bankrupt')
    const b = balance()
    at(b, 'assets', 0, 'trading')['risk_state'] = 'bankrupt'
    expect(() => balanceFromWire(b)).toThrow('balance.assets[0].trading.risk_state 不是已知枚举名')
  })

  it('开放集合原样保留：bucket_N、bit_N、cause_N', () => {
    const raw = balance()
    at(raw, 'balances', 0)['bucket'] = 'bucket_9'
    raw['status'] = ['no_trade', 'bit_7']
    raw['causes'] = [{ kind: 'cause_14', id: '90001' }]
    const v = balanceFromWire(raw)
    expect(v.balances[0]?.bucket).toBe('bucket_9')
    expect(v.status).toEqual(['no_trade', 'bit_7'])
    expect(v.causes).toEqual([{ kind: 'cause_14', id: 90001n }])
  })
})

describe('positionsFromWire', () => {
  it('契约示例解成精确的 bigint 与小数位数', () => {
    const v = positionsFromWire(positions())
    expect(v.acctSeq).toBe(12n)
    expect(v.positions).toEqual([{
      symbol: 'BTC_USDT', instrumentId: 8, settleAsset: 'USDT', mode: 'cross', leverage: 10,
      net: { value: 100000000n, scale: 8 }, cost: { value: 65000000000n, scale: 6 },
      realized: { value: 0n, scale: 6 }, isolatedMargin: { value: 0n, scale: 6 },
      mark: { value: 6510000000n, scale: 5 }, markUpl: { value: 100000000n, scale: 6 },
      funding: { value: 0n, scale: 6 }, maintenance: { value: 325500000n, scale: 6 },
      initial: { value: 651000000n, scale: 6 }, equity: { value: 0n, scale: 6 }, riskState: 'healthy',
      liquidationPrice: { value: 5800000000n, scale: 5 }, entryPrice: { value: 6500000000n, scale: 5 },
    }])
  })

  it('空头净仓为负；超过 2^53 不丢精度', () => {
    const raw = positions()
    at(raw, 'positions', 0)['net'] = '-90071992547.40993001'
    expect(positionsFromWire(raw).positions[0]?.net).toEqual({ value: -9007199254740993001n, scale: 8 })
  })

  it.each([...HEAD_KEYS, 'positions'])('顶层必填键 %s 缺失即抛', (key) => {
    const raw = positions()
    delete raw[key]
    expect(() => positionsFromWire(raw)).toThrow(`positions.${key} 缺失`)
  })

  it.each(['symbol', 'instrument_id', 'settle_asset', 'mode', 'leverage', 'net', 'cost', 'realized', 'isolated_margin',
    'mark', 'mark_upl', 'funding', 'maintenance', 'initial', 'equity', 'risk_state'])('positions[0].%s 缺失即抛', (key) => {
    const raw = positions()
    delete at(raw, 'positions', 0)[key]
    expect(() => positionsFromWire(raw)).toThrow(`positions.positions[0].${key} 缺失`)
  })

  it('没有标记价：衍生值是空字符串 → null；强平价与开仓均价不出现 → null', () => {
    const raw = positions()
    const p = at(raw, 'positions', 0)
    for (const k of ['mark', 'mark_upl', 'funding', 'maintenance', 'initial', 'equity']) p[k] = ''
    p['risk_state'] = 'unknown'
    delete p['liquidation_price']
    delete p['entry_price']
    expect(positionsFromWire(raw).positions[0]).toMatchObject({
      mark: null, markUpl: null, funding: null, maintenance: null, initial: null, equity: null,
      riskState: 'unknown', liquidationPrice: null, entryPrice: null,
    })
  })

  it('类型不对即抛；必填金额不接受空字符串', () => {
    const cases: [string, unknown, string][] = [
      ['net', 1, 'positions.positions[0].net 应为字符串'],
      ['net', '', 'positions.positions[0].net'],
      ['leverage', '10', 'positions.positions[0].leverage 应为整数'],
      ['leverage', 1.5, 'positions.positions[0].leverage 应为整数'],
      ['mark', null, 'positions.positions[0].mark 应为字符串'],
      ['liquidation_price', '', 'positions.positions[0].liquidation_price'],
      ['risk_state', 'bankrupt', 'positions.positions[0].risk_state 不是已知枚举名：bankrupt'],
    ]
    for (const [key, value, message] of cases) {
      const raw = positions()
      at(raw, 'positions', 0)[key] = value
      expect(() => positionsFromWire(raw)).toThrow(message)
    }
  })

  it('mode 是开放集合：mode_N 原样保留', () => {
    const raw = positions()
    at(raw, 'positions', 0)['mode'] = 'mode_3'
    expect(positionsFromWire(raw).positions[0]?.mode).toBe('mode_3')
  })
})

describe('accountFrameFromWire', () => {
  // docs/web-api/websocket-private.md:1485（WsAccount 快照示例；data 与 REST 同形，这里复用其字段）
  const frame = (type = 'snapshot', seq = '1'): Json => ({ channel: 'account', type, seq, data: balance() })

  it.each(['snapshot', 'update', 'resync'] as const)('%s 帧：kind、seq 与完整视图', (type) => {
    const f = accountFrameFromWire(frame(type, '9007199254740993'))
    expect(f?.kind).toBe(type)
    expect(f?.seq).toBe(9007199254740993n)
    expect(f?.view.acctSeq).toBe(88n)
    expect(f?.view.balances).toHaveLength(7)
    expect(f?.view.risk?.[0]?.free).toEqual({ value: 249000000n, scale: 6 })
    expect(f?.view.assets?.[0]?.total).toEqual({ value: 19900000000n, scale: 6 })
  })

  it('估值出错的推送不带 risk 与 assets → null；balances 仍必填', () => {
    const raw = frame('update', '2')
    delete at(raw, 'data')['risk']
    delete at(raw, 'data')['assets']
    const f = accountFrameFromWire(raw)
    expect(f?.view.risk).toBeNull()
    expect(f?.view.assets).toBeNull()
    delete at(raw, 'data')['balances']
    expect(() => accountFrameFromWire(raw)).toThrow('frame.data.balances 缺失')
  })

  it('seq、data 缺失或类型不对即抛', () => {
    const noSeq = frame()
    delete noSeq['seq']
    expect(() => accountFrameFromWire(noSeq)).toThrow('frame.seq 缺失')
    expect(() => accountFrameFromWire({ ...frame(), seq: 1 })).toThrow('frame.seq 应为字符串')
    const noData = frame()
    delete noData['data']
    expect(() => accountFrameFromWire(noData)).toThrow('frame.data 缺失')
    expect(() => accountFrameFromWire({ ...frame(), data: null })).toThrow('frame.data 应为对象')
    expect(() => accountFrameFromWire('x')).toThrow('frame 应为对象')
  })

  it('不是本频道的数据帧返回 null：别的频道、回执、错误帧、未知帧类型', () => {
    expect(accountFrameFromWire({ channel: 'positions', type: 'snapshot', seq: '1', data: positions() })).toBeNull()
    expect(accountFrameFromWire({ type: 'subscribed', channel: 'account' })).toBeNull()
    expect(accountFrameFromWire({ type: 'error', channel: 'account', err_code: 2006 })).toBeNull()
    expect(accountFrameFromWire({ channel: 'account', type: 'resync_required', seq: '3' })).toBeNull()
    expect(accountFrameFromWire({ type: 'session', token: 't' })).toBeNull()
  })
})

describe('positionsFrameFromWire', () => {
  // docs/web-api/websocket-private.md:1680（WsPositions 快照示例）
  const frame = (type = 'snapshot', seq = '1'): Json => ({ channel: 'positions', type, seq, data: { ...positions(), acct_seq: '88' } })

  it.each(['snapshot', 'update', 'resync'] as const)('%s 帧：kind、seq 与完整视图', (type) => {
    const f = positionsFrameFromWire(frame(type, '5'))
    expect(f?.kind).toBe(type)
    expect(f?.seq).toBe(5n)
    expect(f?.view.acctSeq).toBe(88n)
    expect(f?.view.positions[0]?.entryPrice).toEqual({ value: 6500000000n, scale: 5 })
  })

  it('data.positions 缺失即抛；别的频道与回执返回 null', () => {
    const raw = frame()
    delete at(raw, 'data')['positions']
    expect(() => positionsFrameFromWire(raw)).toThrow('frame.data.positions 缺失')
    expect(positionsFrameFromWire({ channel: 'account', type: 'snapshot', seq: '1', data: balance() })).toBeNull()
    expect(positionsFrameFromWire({ type: 'subscribed', channel: 'positions' })).toBeNull()
  })
})

describe('读取函数的请求形状', () => {
  it('getBalance：GET /api/v1/balance，带 Bearer 令牌', async () => {
    const f = stubFetch(balance())
    const v = await getBalance('tok-1')
    expect(v.acctSeq).toBe(88n)
    const [url, init] = f.mock.calls[0] ?? []
    expect(url).toBe('/api/v1/balance')
    expect(init?.method).toBe('GET')
    expect(init?.headers).toHaveProperty('Authorization', 'Bearer tok-1')
    expect(init?.body).toBeUndefined()
  })

  it('getPositions：GET /api/v1/positions，带 Bearer 令牌', async () => {
    const f = stubFetch(positions())
    const v = await getPositions('tok-2')
    expect(v.positions).toHaveLength(1)
    const [url, init] = f.mock.calls[0] ?? []
    expect(url).toBe('/api/v1/positions')
    expect(init?.method).toBe('GET')
    expect(init?.headers).toHaveProperty('Authorization', 'Bearer tok-2')
  })

  it('响应不合契约时读取函数抛解码错误，不返回半个视图', async () => {
    stubFetch({ ...balance(), risk: undefined })
    await expect(getBalance('tok-1')).rejects.toThrow('balance.risk 缺失')
  })
})
