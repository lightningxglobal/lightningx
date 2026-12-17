import { describe, expect, it } from 'vitest'
import { ACTIONS, ACTION_IDS, type FormValues } from './actions.ts'

const f = (o: Partial<FormValues> = {}): FormValues => ({ ref: 'INC-42', reason: '演练', group: 'all', instrument: 'BTC-PERP', intentId: 'adm-1-g1', ...o })

describe('后端 confirm 的自动填入规则（取自生成枚举）', () => {
  it('暂停全平台（scope=all）才带 HALT-ALL；暂停单合约不带', () => {
    expect(ACTIONS.haltAll.request(f()).body).toEqual({ ref: 'INC-42', reason: '演练', group: 'all', scope: 'all', confirm: 'HALT-ALL' })
    expect(ACTIONS.haltInstrument.request(f()).body).toEqual({ ref: 'INC-42', reason: '演练', group: 'all', scope: 'instrument', instrument: 'BTC-PERP' })
    expect('confirm' in ACTIONS.haltInstrument.request(f()).body).toBe(false)
  })

  it('普通恢复（全平台与单合约）不带 confirm 也不带 to_close_only；只有放松为只许平仓才带 LOOSEN-HALT', () => {
    for (const id of ['resumeAll', 'resumeInstrument'] as const) {
      const b = ACTIONS[id].request(f()).body
      expect('confirm' in b, id).toBe(false)
      expect('to_close_only' in b, id).toBe(false)
    }
    expect(ACTIONS.resumeAll.request(f()).body['scope']).toBe('all')
    const l = ACTIONS.loosenToCloseOnly.request(f()).body
    expect(l).toMatchObject({ scope: 'instrument', instrument: 'BTC-PERP', to_close_only: true, confirm: 'LOOSEN-HALT' })
  })

  it('service/close 永远带 CLOSE-SERVICE（单组也要）；service/open 不带', () => {
    expect(ACTIONS.serviceClose.request(f({ group: '1' })).body['confirm']).toBe('CLOSE-SERVICE')
    expect(ACTIONS.serviceClose.request(f({ group: 'all' })).body['confirm']).toBe('CLOSE-SERVICE')
    expect('confirm' in ACTIONS.serviceOpen.request(f()).body).toBe(false)
  })

  it('close-only 只带合约；方法与路径取自生成的 OPERATIONS', () => {
    const r = ACTIONS.closeOnly.request(f())
    expect(r.body).toEqual({ ref: 'INC-42', reason: '演练', group: 'all', instrument: 'BTC-PERP' })
    expect([r.method, r.path]).toEqual(['POST', '/api/pri/v1/admin/trading/close-only'])
    expect([ACTIONS.haltAll.request(f()).method, ACTIONS.haltAll.request(f()).path]).toEqual(['POST', '/api/pri/v1/admin/trading/halt'])
    expect(ACTIONS.serviceOpen.request(f()).path).toBe('/api/pri/v1/admin/service/open')
  })

  it('取消待办：DELETE，路径带意图号，体只有 ref 与 reason', () => {
    const r = ACTIONS.cancelPending.request(f())
    expect([r.method, r.path]).toEqual(['DELETE', '/api/pri/v1/admin/pending/adm-1-g1'])
    expect(r.body).toEqual({ ref: 'INC-42', reason: '演练' })
  })
})

describe('键入确认的词（前端护栏，与后端 confirm 是两回事）', () => {
  it('固定词与对象名', () => {
    expect(ACTIONS.haltAll.confirmWord(f())).toBe('HALT-ALL')
    expect(ACTIONS.serviceClose.confirmWord(f())).toBe('CLOSE-SERVICE')
    expect(ACTIONS.loosenToCloseOnly.confirmWord(f())).toBe('LOOSEN-HALT')
    for (const id of ['haltInstrument', 'resumeInstrument', 'closeOnly'] as const) expect(ACTIONS[id].confirmWord(f({ instrument: 'ETH-PERP' })), id).toBe('ETH-PERP')
    // 普通恢复与受理开启没有固定词：键入目标组
    expect(ACTIONS.resumeAll.confirmWord(f({ group: '2' }))).toBe('2')
    expect(ACTIONS.serviceOpen.confirmWord(f({ group: 'all' }))).toBe('all')
  })

  it('每个动作都登记了，且各自对应功能项', () => {
    expect([...ACTION_IDS].sort()).toEqual(Object.keys(ACTIONS).sort())
    expect(ACTIONS.haltAll.feature).toBe('trade.stop')
    expect(ACTIONS.serviceOpen.feature).toBe('trade.resume')
    expect(ACTIONS.cancelPending.feature).toBe('pending.cancel')
  })
})

describe('账户与用户页的四个操作', () => {
  const g = (o: Partial<FormValues> = {}): FormValues => f({ user: '4242', account: '9001', group: '1', flags: ['no-trade'], tier: 'reduce-only', version: '1760000000123', ...o })

  it('冻结／解冻：POST，路径带用户号，体只有 ref 与 reason；确认词与目标都是用户号', () => {
    for (const id of ['freezeUser', 'unfreezeUser'] as const) {
      const r = ACTIONS[id].request(g())
      expect(r.method, id).toBe('POST')
      expect(r.body, id).toEqual({ ref: 'INC-42', reason: '演练' })
      expect(ACTIONS[id].confirmWord(g()), id).toBe('4242')
      expect(ACTIONS[id].feature, id).toBe('user.freeze')
    }
    expect(ACTIONS.freezeUser.request(g()).path).toBe('/api/pri/v1/admin/users/4242/freeze')
    expect(ACTIONS.unfreezeUser.request(g()).path).toBe('/api/pri/v1/admin/users/4242/unfreeze')
    expect(ACTIONS.freezeUser.target(g())).toBe('freezeUser:4242')
    expect(ACTIONS.unfreezeUser.target(g())).toBe('unfreezeUser:4242')
    expect(ACTIONS.freezeUser.target(g({ user: '4243' }))).toBe('freezeUser:4243')
  })

  it('限制标志：PUT，体带 group、flags（整组替换，可空）、version 字符串；确认词与目标是账户号', () => {
    const r = ACTIONS.setAccountStatus.request(g())
    expect([r.method, r.path]).toEqual(['PUT', '/api/pri/v1/admin/accounts/9001/status'])
    expect(r.body).toEqual({ ref: 'INC-42', reason: '演练', group: '1', flags: ['no-trade'], version: '1760000000123' })
    expect(ACTIONS.setAccountStatus.request(g({ flags: [] })).body['flags']).toEqual([])
    expect(ACTIONS.setAccountStatus.confirmWord(g())).toBe('9001')
    expect(ACTIONS.setAccountStatus.target(g())).toBe('setAccountStatus:9001')
    expect(ACTIONS.setAccountStatus.feature).toBe('account.restrict')
  })

  it('处置档位：PUT，体带 tier 与 version；目标与限制标志分开', () => {
    const r = ACTIONS.setAccountDisposition.request(g({ tier: 'full-freeze' }))
    expect([r.method, r.path]).toEqual(['PUT', '/api/pri/v1/admin/accounts/9001/disposition'])
    expect(r.body).toEqual({ ref: 'INC-42', reason: '演练', group: '1', tier: 'full-freeze', version: '1760000000123' })
    expect(ACTIONS.setAccountDisposition.target(g())).toBe('setAccountDisposition:9001')
    expect(ACTIONS.setAccountDisposition.confirmWord(g())).toBe('9001')
  })

  it('两个带 group 的操作要具体组号', () => {
    expect(ACTIONS.setAccountStatus.groupSpecific).toBe(true)
    expect(ACTIONS.setAccountDisposition.groupSpecific).toBe(true)
    expect(ACTIONS.freezeUser.needsGroup).toBe(false)
  })
})
