import { describe, expect, it } from 'vitest'
import { assetScaleOf, checkAmount, checkAsset, checkCloseInstrument, checkCloseQty, checkOptionalAccount, checkPrice, checkRequestId, checkSysAcct, priceScaleOf, sysAcctKey } from './writeChecks.ts'
import { MOCK_INSTRUMENTS } from '../../api/mock/market.ts'

describe('价格与金额校验（字符串，不经 Number）', () => {
  it('价格：必填、正数、规范写法、不超精度', () => {
    expect(checkPrice('', 2)).toBe('price_required')
    expect(checkPrice('0', 2)).toBe('price_positive')
    expect(checkPrice('0.00', 2)).toBe('price_positive')
    expect(checkPrice('-1', 2)).toBe('amount_format')
    expect(checkPrice('01', 2)).toBe('amount_format')
    expect(checkPrice('1e3', 2)).toBe('amount_format')
    expect(checkPrice('1.234', 2)).toBe('amount_scale')
    expect(checkPrice('65000.12', 2)).toBeNull()
    expect(checkPrice('65000.123456789', null)).toBeNull()
  })
  it('大数不失真：超过 2^53 的整数部分照样按字符串判', () => {
    expect(checkPrice('9007199254740993.12', 2)).toBeNull()
    expect(checkAmount('-9007199254740993', 6, true)).toBeNull()
  })
  it('金额：带符号可选、非零、不超精度', () => {
    expect(checkAmount('-12.5', 6, true)).toBeNull()
    expect(checkAmount('-12.5', 6, false)).toBe('amount_format_unsigned')
    expect(checkAmount('+5', 6, true)).toBe('amount_format')
    expect(checkAmount('0', 6, true)).toBe('amount_nonzero')
    expect(checkAmount('-0.000', 6, true)).toBe('amount_nonzero')
    expect(checkAmount('1.1234567', 6, true)).toBe('amount_scale')
    expect(checkAmount('', 6, true)).toBe('amount_required')
  })
  it('资产、请求号、账户号', () => {
    expect(checkAsset('')).toBe('asset_required')
    expect(checkAsset('US DT')).toBe('asset_format')
    expect(checkAsset('USDT')).toBeNull()
    expect(checkRequestId('')).toBe('request_required')
    expect(checkRequestId('x'.repeat(129))).toBe('request_invalid')
    expect(checkRequestId('REQ-1')).toBeNull()
    expect(checkOptionalAccount('')).toBeNull()
    expect(checkOptionalAccount('0')).toBe('account_invalid')
    expect(checkOptionalAccount('9001')).toBeNull()
  })
  it('精度来自合约表；查不到时为 null', () => {
    expect(priceScaleOf(MOCK_INSTRUMENTS, 'BTC_USDT')).toBe(2)
    expect(priceScaleOf(MOCK_INSTRUMENTS, 'NOPE')).toBeNull()
    expect(assetScaleOf(MOCK_INSTRUMENTS, 'USDT')).toBe(6)
    expect(assetScaleOf(MOCK_INSTRUMENTS, 'BTC')).toBe(8)
    expect(assetScaleOf(MOCK_INSTRUMENTS, 'XYZ')).toBeNull()
  })
})

describe('系统账户', () => {
  const ok = { kind: 'internal', purpose: 'ops', riskGroup: '1', label: 'ops-main', seq: '1' }
  it('字段校验', () => {
    expect(checkSysAcct(ok)).toEqual([])
    expect(checkSysAcct({ ...ok, kind: '' })).toContain('kind_required')
    expect(checkSysAcct({ ...ok, riskGroup: '0' })).toContain('risk_group_invalid')
    expect(checkSysAcct({ ...ok, riskGroup: '65536' })).toContain('risk_group_invalid')
    expect(checkSysAcct({ ...ok, label: 'x'.repeat(65) })).toContain('label_long')
    expect(checkSysAcct({ ...ok, purpose: ' ' })).toContain('purpose_required')
    expect(checkSysAcct({ ...ok, seq: '0' })).toContain('seq_invalid')
  })
  it('确定性幂等键：同字段同键、改任一字段或序号换键、不超 64 字节', () => {
    const k = sysAcctKey(ok)
    expect(sysAcctKey({ ...ok })).toBe(k)
    expect(sysAcctKey({ ...ok, label: ' ops-main ' })).toBe(k)
    expect(sysAcctKey({ ...ok, seq: '2' })).not.toBe(k)
    expect(sysAcctKey({ ...ok, label: 'ops-2' })).not.toBe(k)
    expect(sysAcctKey({ ...ok, riskGroup: '2' })).not.toBe(k)
    expect(new TextEncoder().encode(sysAcctKey({ ...ok, seq: '999999' })).length).toBeLessThanOrEqual(64)
    expect(k).toMatch(/^sysacct-[0-9a-f]{32}-1$/)
  })
})

describe('手工平仓的合约号与数量', () => {
  it('合约号：十进制 u32，不得为 0、不是符号', () => {
    expect(checkCloseInstrument('')).toBe('close_instrument_required')
    for (const s of ['0', '01', 'BTC_USDT', '4294967296', '-1', '1.5']) expect(checkCloseInstrument(s), s).toBe('close_instrument_invalid')
    expect(checkCloseInstrument('4294967295')).toBeNull()
  })
  it('数量："all" 或正的十进制；有持仓时按持仓精度与上限；不经浮点', () => {
    expect(checkCloseQty('all', null)).toBeNull()
    expect(checkCloseQty('', null)).toBe('close_qty_required')
    expect(checkCloseQty('0', null)).toBe('close_qty_positive')
    expect(checkCloseQty('-1', null)).toBe('close_qty_format')
    expect(checkCloseQty('1e3', null)).toBe('close_qty_format')
    expect(checkCloseQty('0.1234567', '2.000000')).toBe('close_qty_scale')
    expect(checkCloseQty('0.001', '-0.02000000')).toBeNull()
    expect(checkCloseQty('0.02000000', '-0.02000000')).toBeNull()
    expect(checkCloseQty('0.02000001', '-0.02000000')).toBe('close_qty_exceeds')
    expect(checkCloseQty('0.000000001', '-0.02000000')).toBe('close_qty_scale')
    expect(checkCloseQty('2.000001', '2.000000')).toBe('close_qty_exceeds')
    expect(checkCloseQty('9007199254740993', '9007199254740992')).toBe('close_qty_exceeds')
    expect(checkCloseQty('9007199254740992.5', null)).toBeNull()
    expect(checkCloseQty('2', '2.000000')).toBeNull()
  })
})
