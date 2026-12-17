import { describe, expect, it } from 'vitest'
import { DEFAULT_STATE, parseTableState, toQuery } from './urlState.ts'

describe('表格状态 ⇄ URL', () => {
  it('深链接解析', () => {
    expect(parseTableState({ q: 'BTC', sort: 'quote_volume', dir: 'desc', page: '2', size: '50' })).toEqual({ q: 'BTC', sort: 'quote_volume', dir: 'desc', page: 2, size: 50 })
  })
  it('没有参数＝默认；参数非法各自回退默认', () => {
    expect(parseTableState({})).toEqual(DEFAULT_STATE)
    const s = parseTableState({ sort: 'evil', dir: 'up', page: '0', size: '33' })
    expect(s).toEqual(DEFAULT_STATE)
    for (const page of ['-1', '1.5', 'abc', '1e2', '', '0x10']) expect(parseTableState({ page }).page, page).toBe(1)
    for (const size of ['0', '21', '1000', 'x']) expect(parseTableState({ size }).size, size).toBe(20)
    expect(parseTableState({ q: 'x'.repeat(65) }).q).toBe('')
  })
  it('超过 2^53 的页码：钳到最大安全整数（分页再回到最后一页），不当成非法', () => {
    expect(parseTableState({ page: '9007199254740993' }).page).toBe(Number.MAX_SAFE_INTEGER)
    expect(parseTableState({ page: '99999999999999999999999' }).page).toBe(Number.MAX_SAFE_INTEGER)
    expect(parseTableState({ page: '0000000000000000000000002' }).page).toBe(2)
    expect(parseTableState({ page: '000' }).page).toBe(1)
  })
  it('数组形式的参数取第一个', () => {
    expect(parseTableState({ q: ['ETH', 'BTC'], page: ['3'] })).toMatchObject({ q: 'ETH', page: 3 })
  })
  it('toQuery：默认值省略，保留表格以外的参数', () => {
    expect(toQuery(DEFAULT_STATE, { scenario: 'market-empty', page: '9' })).toEqual({ scenario: 'market-empty' })
    expect(toQuery({ q: 'A', sort: 'last', dir: 'desc', page: 3, size: 100 })).toEqual({ q: 'A', sort: 'last', dir: 'desc', page: '3', size: '100' })
  })
  it('往返一致', () => {
    const s = { q: 'ETH', sort: 'trade_count' as const, dir: 'asc' as const, page: 4, size: 50 }
    expect(parseTableState(toQuery(s))).toEqual(s)
  })
})
