import { describe, expect, it } from 'vitest'
import { parseDurationMs } from './parseDuration.ts'

describe('parseDurationMs', () => {
  it.each([
    ['0', 0],
    ['1500', 1500],
    ['007', 7],
  ])('%j → %j', (raw, want) => expect(parseDurationMs(raw)).toBe(want))
  it.each(['0x10', '1e3', ' 5', '5 ', '-1', '1.5', '', 'abc', '99999999999999999999', undefined, null])('%j → null', (raw) =>
    expect(parseDurationMs(raw)).toBeNull(),
  )
})
