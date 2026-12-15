// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetCurrenciesForTest, useAssetScale, useCurrencies } from './useCurrencies'

const envelope = (code: number, ms = '0') => ({ err_code: code, err_msg: '服务端原文', retry: 'RETRY_BACKOFF', retry_after_ms: ms, request_id: 'r', data: null })
const rows = [{ id: 1, code: 'USDT', scale: 6, min_unit: '0.000001', tick_size: '0.000001' }, { id: 2, code: 'BTC', scale: 8, min_unit: '0.00000001', tick_size: '0.00000001' }]
let calls: string[]
let reply: () => Response

beforeEach(() => {
  calls = []
  resetCapabilitiesForTest()
  resetCurrenciesForTest()
  vi.stubGlobal('fetch', vi.fn(async (u: string) => { calls.push(u); return reply() }))
})
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

function Probe({ code = 'USDT' }: { code?: string }) {
  const c = useCurrencies()
  const scale = useAssetScale(code)
  return <p data-testid="o">{`${c.status}|${c.status === 'ready' ? c.list.map((x) => x.code).join(',') : ''}|${scale}`}</p>
}
const out = () => screen.getByTestId('o').textContent

describe('useCurrencies', () => {
  it('loads the catalog once from the real endpoint and shares it between consumers (no second request, no polling)', async () => {
    reply = () => new Response(JSON.stringify(rows))
    render(<><Probe /><Probe code="BTC" /></>)
    await waitFor(() => expect(screen.getAllByTestId('o')[0]!.textContent).toBe('ready|USDT,BTC|6'))
    expect(screen.getAllByTestId('o')[1]!.textContent).toBe('ready|USDT,BTC|8')
    await new Promise((r) => setTimeout(r, 300))
    expect(calls).toEqual(['/api/v1/market/currency'])
    cleanup()
    render(<Probe />)
    expect(out()).toBe('ready|USDT,BTC|6') // 目录在内存里，换页面不再取
    expect(calls).toHaveLength(1)
  })

  it('an asset that is not in the catalog has no scale (the caller keeps its own default)', async () => {
    reply = () => new Response(JSON.stringify(rows))
    render(<Probe code="DOGE" />)
    await waitFor(() => expect(out()).toMatch(/^ready/))
    expect(out()).toBe('ready|USDT,BTC|null')
  })

  it('on a gateway without the endpoint (404/1017) the page is not blocked: status "off", no scale, no retry', async () => {
    reply = () => new Response(JSON.stringify(envelope(1017)), { status: 404 })
    render(<Probe />)
    await waitFor(() => expect(out()).toBe('off||null'))
    await new Promise((r) => setTimeout(r, 400))
    expect(calls).toHaveLength(1)
  })

  it('a 9001 (catalog without the asset extension) backs off by retry_after_ms and retries by itself; meanwhile "error"', async () => {
    let n = 0
    reply = () => { n++; return n === 1 ? new Response(JSON.stringify(envelope(9001, '200')), { status: 503 }) : new Response(JSON.stringify(rows)) }
    render(<Probe />)
    await waitFor(() => expect(out()).toMatch(/^error/))
    await waitFor(() => expect(out()).toBe('ready|USDT,BTC|6'), { timeout: 3000 })
    expect(calls).toHaveLength(2)
  })

  it('a malformed catalog is an error, not a crash, and the server text is not exposed', async () => {
    reply = () => new Response(JSON.stringify([{ id: 0, code: 'X', scale: 6, min_unit: '0.000001' }]))
    render(<Probe />)
    await waitFor(() => expect(out()).toMatch(/^error/))
    expect(document.body.textContent).not.toContain('服务端原文')
    await act(async () => { await Promise.resolve() })
  })

  it('a 9001 that never goes away stops after the retry limit (first try + 5 retries) and stays "error"', async () => {
    reply = () => new Response(JSON.stringify(envelope(9001, '0')), { status: 503 })
    vi.useFakeTimers({ shouldAdvanceTime: true })
    render(<Probe />)
    for (let i = 0; i < 30; i++) await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
    expect(out()).toMatch(/^error/)
    expect(calls).toHaveLength(6)
    vi.useRealTimers()
  })
})
