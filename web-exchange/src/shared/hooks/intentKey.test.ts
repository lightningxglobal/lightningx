import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import { intentKey, isUncertain, resetIntentKeysForTest, settleIntent } from './intentKey'

beforeEach(() => { resetIntentKeysForTest(); vi.useFakeTimers({ toFake: ['Date'] }) })
afterEach(() => vi.useRealTimers())

const err = (code: number) => new ApiError(422, { errCode: code, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: 'r' }, 'x')

describe('intentKey', () => {
  it('the same intent gets the same key until it is settled; different intents get different keys', () => {
    const a = intentKey('isolated|tok|BTC_USDT|5.000000')
    expect(intentKey('isolated|tok|BTC_USDT|5.000000')).toBe(a)
    expect(intentKey('isolated|tok|BTC_USDT|6.000000')).not.toBe(a)
    expect(intentKey('isolated|tok2|BTC_USDT|5.000000')).not.toBe(a) // 另一个账户
    settleIntent('isolated|tok|BTC_USDT|5.000000')
    expect(intentKey('isolated|tok|BTC_USDT|5.000000')).not.toBe(a)
  })
  it('going back to earlier content that was never settled gives the earlier key again', () => {
    const five = intentKey('x|5')
    intentKey('x|6')
    expect(intentKey('x|5')).toBe(five)
  })
  it('a key is not reused after the server stopped holding it (23 hours)', () => {
    const k = intentKey('x|5')
    vi.setSystemTime(Date.now() + 22 * 3_600_000)
    expect(intentKey('x|5')).toBe(k)
    vi.setSystemTime(Date.now() + 2 * 3_600_000)
    expect(intentKey('x|5')).not.toBe(k)
  })
})

describe('isUncertain', () => {
  it('is true only when the command may have gone through: 9001, 9003, or no envelope at all', () => {
    expect(isUncertain(err(9003))).toBe(true)
    expect(isUncertain(err(9001))).toBe(true)
    expect(isUncertain(new Error('boom'))).toBe(true)
    expect(isUncertain(new ApiError(0, null, 'down', 'network'))).toBe(true)
    for (const c of [1001, 1004, 3001, 3002, 6002, 6007, 4012]) expect(isUncertain(err(c))).toBe(false)
  })
})
