import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { readFileSync } from 'node:fs'
import { ACTIONS } from './actions.ts'
import { UNRESOLVED_KEY, checkKindOf, makeRecord, resetUnresolved, useUnresolved } from './unresolved.ts'

const form = { ref: 'INC-42', reason: '演练', group: 'all', instrument: '', intentId: '' }
const rec = (key = 'k-1', operator = 'mock-emergency-stopper') => makeRecord('haltAll', 'tradingHalt:all', ACTIONS.haltAll.request(form), key, operator, 1_700_000_000_000)

beforeEach(() => {
  sessionStorage.clear()
  resetUnresolved()
})
afterEach(() => vi.restoreAllMocks())

describe('未决请求持久化', () => {
  it('写入 sessionStorage，重新加载（模拟刷新）后读得回；移除后清掉键', () => {
    useUnresolved().add(rec())
    expect(JSON.parse(sessionStorage.getItem(UNRESOLVED_KEY) ?? '[]')).toHaveLength(1)
    resetUnresolved() // 刷新：内存丢失，从存储重读
    const s = useUnresolved()
    expect(s.list.value).toHaveLength(1)
    expect(s.list.value[0]).toMatchObject({ key: 'k-1', method: 'POST', path: '/api/pri/v1/admin/trading/halt', operator: 'mock-emergency-stopper', check: 'replay', specId: 'haltAll' })
    expect(s.forTarget('tradingHalt:all')?.key).toBe('k-1')
    s.remove('k-1')
    expect(sessionStorage.getItem(UNRESOLVED_KEY)).toBeNull()
  })

  it('同一个键再次加入是覆盖，不重复', () => {
    const s = useUnresolved()
    s.add(rec('k'))
    s.add(rec('k'))
    expect(s.list.value).toHaveLength(1)
  })

  it('值里不含令牌：记录只由白名单字段拼装，混进来的字段不会写出去', () => {
    const TOKEN = 'mock:emergency-stopper-REAL-SECRET-TOKEN-9f8e7d'
    const sneaky = { ...rec(), token: TOKEN, authorization: `Bearer ${TOKEN}` } as ReturnType<typeof rec>
    useUnresolved().add(sneaky)
    const stored = sessionStorage.getItem(UNRESOLVED_KEY) ?? ''
    expect(stored).not.toContain(TOKEN)
    expect(stored).not.toContain('Bearer')
    expect(stored).not.toContain('authorization')
    for (let i = 0; i < sessionStorage.length; i++) {
      const k = sessionStorage.key(i) ?? ''
      expect(sessionStorage.getItem(k) ?? '').not.toContain(TOKEN)
    }
  })

  it('存储里被塞进坏数据：丢弃坏的、留好的，不崩', () => {
    sessionStorage.setItem(UNRESOLVED_KEY, JSON.stringify([rec('good'), { key: 1 }, 'x', null, { ...rec('bad'), check: 'nope' }]))
    resetUnresolved()
    expect(useUnresolved().list.value.map((r) => r.key)).toEqual(['good'])
    sessionStorage.setItem(UNRESOLVED_KEY, '{not json')
    resetUnresolved()
    expect(useUnresolved().list.value).toEqual([])
  })

  it('存储不可用：读写都抛错时功能退化为只在内存里，不崩', () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('denied')
    })
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('quota')
    })
    vi.spyOn(Storage.prototype, 'removeItem').mockImplementation(() => {
      throw new Error('denied')
    })
    resetUnresolved()
    const s = useUnresolved()
    expect(() => s.add(rec())).not.toThrow()
    expect(s.list.value).toHaveLength(1) // 本页内仍可用
    expect(() => s.remove('k-1')).not.toThrow()
    expect(s.list.value).toHaveLength(0)
  })

  it('核对方式按 §7.2 的路由分类：带 Control 的意图管线与 freeze 重放（系统账户开通走确定性键，同键重试收口，也是重放）；其余回读', () => {
    for (const op of ['tradingHalt', 'tradingResume', 'tradingCloseOnly', 'serviceOpen', 'serviceClose', 'setMark', 'adjustAccount', 'freezeUser', 'openSystemAccount'] as const) expect(checkKindOf(op), op).toBe('replay')
    for (const op of ['cancelPending', 'unfreezeUser', 'closeFundsRequest'] as const) expect(checkKindOf(op), op).toBe('readback')
    expect(makeRecord('cancelPending', 't', ACTIONS.cancelPending.request({ ...form, intentId: 'x' }), 'k', 'op', 1).check).toBe('readback')
  })

  it('源码守卫：持久化模块不碰会话 store，也不引用令牌', () => {
    const src = readFileSync(`${__dirname}/unresolved.ts`, 'utf8').replace(/\/\/.*$/gm, '')
    expect(src).not.toMatch(/stores\/session/)
    expect(src).not.toMatch(/\btoken\b/i)
  })
})
