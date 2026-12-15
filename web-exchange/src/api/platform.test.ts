import { afterEach, describe, expect, it, vi } from 'vitest'
import { getPlatformStatus, platformFrameFromWire, platformStatusFromWire } from './platform'

function stubFetch(body: unknown) {
  const fn = vi.fn<typeof fetch>(async () => new Response(JSON.stringify(body), { status: 200 }))
  vi.stubGlobal('fetch', fn)
  return fn
}

afterEach(() => vi.unstubAllGlobals())

describe('platformStatusFromWire', () => {
  // docs/web-api/openapi.yaml:2981-2989（GET /api/v1/platform-status 的三个 200 示例）
  it.each(['RUNNING', 'PAUSED', 'UNKNOWN'] as const)('%s 原样解出', (state) => {
    expect(platformStatusFromWire({ state })).toEqual({ state })
  })

  // docs/web-api/openapi.yaml 的 PlatformStatus.state：「遇到本表以外的取值按 UNKNOWN 处理」
  it('表外的字符串按 UNKNOWN 处理，绝不当成 RUNNING', () => {
    expect(platformStatusFromWire({ state: 'DRAINING' })).toEqual({ state: 'UNKNOWN' })
    expect(platformStatusFromWire({ state: 'running' })).toEqual({ state: 'UNKNOWN' })
    expect(platformStatusFromWire({ state: '' })).toEqual({ state: 'UNKNOWN' })
  })

  it('state 缺失或类型不对即抛（必填键，不兜底）', () => {
    expect(() => platformStatusFromWire({})).toThrow('platformStatus.state 缺失')
    expect(() => platformStatusFromWire({ state: null })).toThrow('platformStatus.state 应为字符串')
    expect(() => platformStatusFromWire({ state: 1 })).toThrow('platformStatus.state 应为字符串')
    expect(() => platformStatusFromWire(null)).toThrow('platformStatus 应为对象')
    expect(() => platformStatusFromWire(['RUNNING'])).toThrow('platformStatus 应为对象')
  })
})

describe('platformFrameFromWire', () => {
  // docs/web-api/websocket-private.md:1801（WsPlatform 示例；该频道没有 seq）
  it('snapshot 帧', () => {
    expect(platformFrameFromWire({ channel: 'platform', type: 'snapshot', data: { state: 'RUNNING' } }))
      .toEqual({ kind: 'snapshot', state: 'RUNNING' })
  })

  it('update 帧；表外取值按 UNKNOWN', () => {
    expect(platformFrameFromWire({ channel: 'platform', type: 'update', data: { state: 'PAUSED' } }))
      .toEqual({ kind: 'update', state: 'PAUSED' })
    expect(platformFrameFromWire({ channel: 'platform', type: 'update', data: { state: 'DRAINING' } }))
      .toEqual({ kind: 'update', state: 'UNKNOWN' })
  })

  it('data 或 data.state 缺失、类型不对即抛', () => {
    expect(() => platformFrameFromWire({ channel: 'platform', type: 'snapshot' })).toThrow('frame.data 缺失')
    expect(() => platformFrameFromWire({ channel: 'platform', type: 'snapshot', data: null })).toThrow('frame.data 应为对象')
    expect(() => platformFrameFromWire({ channel: 'platform', type: 'snapshot', data: {} })).toThrow('frame.data.state 缺失')
    expect(() => platformFrameFromWire({ channel: 'platform', type: 'update', data: { state: 0 } })).toThrow('frame.data.state 应为字符串')
    expect(() => platformFrameFromWire(7)).toThrow('frame 应为对象')
  })

  it('不是本频道的数据帧返回 null：别的频道、回执、错误帧、未知帧类型', () => {
    expect(platformFrameFromWire({ channel: 'account', type: 'snapshot', seq: '1', data: {} })).toBeNull()
    expect(platformFrameFromWire({ type: 'subscribed', channel: 'platform' })).toBeNull()
    expect(platformFrameFromWire({ type: 'error', channel: 'platform', err_code: 2006 })).toBeNull()
    expect(platformFrameFromWire({ channel: 'platform', type: 'resync', data: { state: 'RUNNING' } })).toBeNull()
  })
})

describe('getPlatformStatus', () => {
  it('GET /api/v1/platform-status，带 Bearer 令牌', async () => {
    const f = stubFetch({ state: 'PAUSED' })
    expect(await getPlatformStatus('tok-1')).toEqual({ state: 'PAUSED' })
    const [url, init] = f.mock.calls[0] ?? []
    expect(url).toBe('/api/v1/platform-status')
    expect(init?.method).toBe('GET')
    expect(init?.headers).toHaveProperty('Authorization', 'Bearer tok-1')
  })
})
