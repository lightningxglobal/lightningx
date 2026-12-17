import { describe, expect, it } from 'vitest'
import type { GroupState, StateResponse } from '../../api/generated/adminApi.ts'
import { haltView } from './haltView.ts'

const halt = (o: { platform?: boolean; ids?: string[]; overflow?: boolean }) => ({ platform: o.platform ?? false, count: '0', instruments: o.ids ?? [], overflow: o.overflow ?? false, gen: '1', scope: 'instrument' as const })
const g = (n: string, h?: ReturnType<typeof halt>): GroupState => ({ group: n, status: 'ok', ready: true, ...(h ? { trading_halt: h } : {}) })
const st = (...groups: GroupState[]): StateResponse => ({ audit_degraded: false, groups, pending: [] })

describe('haltView：各风控组是否暂停了某个合约（取自状态读口）', () => {
  it('所有组的清单都点名它：halted；整个平台暂停也算', () => {
    expect(haltView(st(g('1', halt({ ids: ['7'] })), g('2', halt({ ids: ['3', '7'] }))), '7')).toBe('halted')
    expect(haltView(st(g('1', halt({ platform: true }))), '7')).toBe('halted')
    expect(haltView(st(g('1', halt({ platform: true }))), undefined)).toBe('halted')
  })
  it('没有组点名它（或没有 trading_halt）：running', () => {
    expect(haltView(st(g('1'), g('2', halt({ ids: ['3'] }))), '7')).toBe('running')
    expect(haltView(st(g('1')), undefined)).toBe('running')
  })
  it('只有部分组暂停了它：mixed', () => {
    expect(haltView(st(g('1', halt({ ids: ['7'] })), g('2')), '7')).toBe('mixed')
  })
  it('不判断（unknown）：没有状态、没有组、任一组读不到、清单溢出而没点名它、不知道合约号却有清单', () => {
    expect(haltView(null, '7')).toBe('unknown')
    expect(haltView(st(), '7')).toBe('unknown')
    expect(haltView(st(g('1', halt({ ids: ['7'] })), { group: '2', status: 'unreachable' }), '7')).toBe('unknown')
    expect(haltView(st(g('1', halt({ ids: ['3'], overflow: true }))), '7')).toBe('unknown')
    expect(haltView(st(g('1', halt({ ids: ['7'], overflow: true }))), '7')).toBe('halted')
    expect(haltView(st(g('1', halt({ ids: ['3'] }))), undefined)).toBe('unknown')
  })
})
