import { expect, it } from 'vitest'
import { reasonKey, reasonSeverity } from './analyticsModel.ts'

it('uses only known reason codes and elevates unverified history for an unavailable group', () => {
  expect(reasonKey('ledger_gap')).toBe('ledger_gap')
  expect(reasonKey('__proto__')).toBe('other')
  expect(reasonKey('new_reason')).toBe('other')
  expect(reasonSeverity('ledger_gap')).toBe('critical')
  expect(reasonSeverity('history_unverified', 'healthy')).toBe('warn')
  expect(reasonSeverity('history_unverified', 'unavailable')).toBe('error')
})
