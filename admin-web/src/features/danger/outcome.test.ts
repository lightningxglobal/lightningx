import { describe, expect, it } from 'vitest'
import { combineChannels, rowsFromIntents, rowsFromResults, slowUsed } from './outcome.ts'

describe('结果模型：按通道保存', () => {
  it('今天只有 fast；slow 恒为不适用并隐藏', () => {
    const rows = rowsFromResults([{ group: '1', intent_id: 'a', outcome: 'applied', attempts: '1', elapsed_ms: '1' }])
    expect(rows[0]?.channels).toEqual({ fast: 'applied', slow: 'na' })
    expect(slowUsed(rows)).toBe(false)
  })

  it('不认识的 outcome 归为 unknown，不崩', () => {
    const rows = rowsFromResults([{ group: '1', intent_id: 'a', outcome: 'weird' as 'applied', attempts: '1', elapsed_ms: '1' }])
    expect(rows[0]?.outcome).toBe('unknown')
  })

  it('综合结论：任一通道 applied＝已生效；快路失败慢路入队＝待生效；两路都失败＝失败', () => {
    expect(combineChannels({ fast: 'failed', slow: 'applied' })).toBe('applied')
    expect(combineChannels({ fast: 'failed', slow: 'pending' })).toBe('pending')
    expect(combineChannels({ fast: 'failed', slow: 'failed' })).toBe('failed')
    expect(combineChannels({ fast: 'pending', slow: 'na' })).toBe('pending')
    expect(slowUsed([{ ...rowsFromResults([{ group: '1', intent_id: 'a', outcome: 'failed', attempts: '1', elapsed_ms: '1' }])[0]!, channels: { fast: 'failed', slow: 'pending' } }])).toBe(true)
  })

  it('意图读口的行带 late', () => {
    const rows = rowsFromIntents([
      { intent_id: 'i', derived_request_id: 'd', group: '1', kind: 'k', resource: 'r', operator: 'o', permission: 'p', state: 'applied', attempts: '2', last_error: 'timeout', uncertain: false, created_at: '', final_at: '', late: 'late_applied', ref: '', reason: '', source: '' },
    ])
    expect(rows[0]).toMatchObject({ late: 'late_applied', reason: 'timeout', attempts: '2' })
  })
})
