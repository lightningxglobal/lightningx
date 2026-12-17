import { afterEach, describe, expect, it, vi } from 'vitest'
import { configuredIdleMs, writeTimeoutMs } from './env.ts'

afterEach(() => vi.unstubAllEnvs())

describe('configuredIdleMs', () => {
  it.each([
    ['', null],
    ['abc', null],
    ['-5', null],
    ['0', null],
    ['60000', 60000],
  ])('VITE_IDLE_TIMEOUT_MS=%j → %j', (v, want) => {
    vi.stubEnv('VITE_IDLE_TIMEOUT_MS', v)
    expect(configuredIdleMs()).toBe(want)
  })
})

describe('refreshConfig', () => {
  it('默认值与覆盖；非法值回默认', async () => {
    const { refreshConfig } = await import('./env.ts')
    expect(refreshConfig()).toEqual({ defaultMs: 10_000, minMs: 2_000, backoffMaxMs: 60_000 })
    vi.stubEnv('VITE_REFRESH_STATE_MS', '5000')
    vi.stubEnv('VITE_REFRESH_MIN_MS', 'abc')
    vi.stubEnv('VITE_REFRESH_BACKOFF_MAX_MS', '-1')
    expect(refreshConfig()).toEqual({ defaultMs: 5_000, minMs: 2_000, backoffMaxMs: 60_000 })
  })
})

describe('writeTimeoutMs', () => {
  it('默认 60000；环境变量覆盖；非法值回默认；不受刷新退避配置影响', () => {
    expect(writeTimeoutMs()).toBe(60_000)
    vi.stubEnv('VITE_WRITE_TIMEOUT_MS', '15000')
    expect(writeTimeoutMs()).toBe(15_000)
    for (const bad of ['abc', '-1', '0', '']) {
      vi.stubEnv('VITE_WRITE_TIMEOUT_MS', bad)
      expect(writeTimeoutMs(), bad).toBe(60_000)
    }
    vi.stubEnv('VITE_WRITE_TIMEOUT_MS', '')
    vi.stubEnv('VITE_REFRESH_BACKOFF_MAX_MS', '5000')
    expect(writeTimeoutMs()).toBe(60_000)
  })
})
