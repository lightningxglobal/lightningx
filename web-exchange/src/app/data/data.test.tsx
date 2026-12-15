// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import { capabilityState, resetCapabilitiesForTest } from '../../shared/errors/capability'
import { useForm } from '../../shared/hooks/useForm'
import { LocalTime, StateView } from '../../shared/ui'
import { useCursorPages, type Page } from './useCursorPages'
import { useRemote } from './useRemote'

const authLost = vi.fn()
vi.mock('../session/SessionProvider', () => ({ useSession: () => ({ authLost }) }))

const apiError = (status: number, code: number, retry: 'RETRY_NEVER' | 'RETRY_BACKOFF' = 'RETRY_NEVER') =>
  new ApiError(status, { errCode: code, errMsg: '原文', retry, retryAfterMs: 0n, requestId: 'r1' }, String(code))

beforeEach(() => {
  resetCapabilitiesForTest()
  authLost.mockReset()
})
afterEach(cleanup)

describe('useRemote: one HTTP read as the five data states', () => {
  it('loading → ready, and a reload keeps the old data on screen instead of flashing a skeleton', async () => {
    let n = 0
    const { result } = renderHook(() => useRemote(async () => ++n, []))
    expect(result.current.state.kind).toBe('loading')
    await waitFor(() => expect(result.current.state.kind).toBe('ready'))
    expect(result.current.data).toBe(1)
    act(() => result.current.reload())
    expect(result.current.state.kind).toBe('ready')
    await waitFor(() => expect(result.current.data).toBe(2))
  })

  it('merge decides how a fetched result joins the data already there (a push that arrived meanwhile can win)', async () => {
    let n = 0
    const { result } = renderHook(() => useRemote(async () => ++n * 10, [], { merge: (prev: number | null, next: number) => (prev !== null && prev > next ? prev : next) }))
    await waitFor(() => expect(result.current.data).toBe(10))
    act(() => result.current.setData(500)) // 推送来的更新
    act(() => result.current.reload())
    await waitFor(() => expect(result.current.state.kind).toBe('ready'))
    await waitFor(() => expect(n).toBe(2))
    expect(result.current.data).toBe(500)
  })

  it('a missing route is "not enabled", recorded for the capability, and not an error', async () => {
    const { result } = renderHook(() => useRemote<number>(async () => { throw apiError(404, 1017) }, [], { capability: 'ledger' }))
    await waitFor(() => expect(result.current.state.kind).toBe('unavailable'))
    expect(capabilityState('ledger')).toBe('unavailable')
    expect(authLost).not.toHaveBeenCalled()
  })

  it('without a declared capability the same 404/1017 is "not found": an error, and no capability verdict', async () => {
    const { result } = renderHook(() => useRemote<number>(async () => { throw apiError(404, 1017) }, []))
    await waitFor(() => expect(result.current.state.kind).toBe('error'))
    expect(capabilityState('ledger')).toBe('unknown')
    expect(capabilityState('accounts')).toBe('unknown')
  })

  it('success records the capability as available', async () => {
    const { result } = renderHook(() => useRemote(async () => 'ok', [], { capability: 'accounts' }))
    await waitFor(() => expect(result.current.state.kind).toBe('ready'))
    expect(capabilityState('accounts')).toBe('available')
  })

  it('other failures become an error state with the site copy, details and a retry that reloads', async () => {
    let fail = true
    function View() {
      const r = useRemote(async () => { if (fail) throw apiError(503, 9003, 'RETRY_BACKOFF'); return 'rows' }, [])
      return <StateView state={r.state}><p>{r.data}</p></StateView>
    }
    render(<View />)
    const alert = await screen.findByRole('alert')
    expect(alert.textContent).not.toContain('原文')
    expect(screen.getByRole('button', { name: 'Details' })).toBeTruthy()
    fail = false
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByText('rows')).toBeTruthy()
  })

  it('2009 (the refresh was refused too) goes to the session, not to an error box', async () => {
    const { result } = renderHook(() => useRemote<number>(async () => { throw apiError(401, 2009) }, []))
    await waitFor(() => expect(authLost).toHaveBeenCalledTimes(1))
    expect(result.current.state.kind).toBe('loading')
  })

  it('does not fetch without a loader (not logged in), and starts when one appears', async () => {
    const load = vi.fn(async () => 5)
    const { result, rerender } = renderHook(({ on }) => useRemote(on ? load : null, [on]), { initialProps: { on: false } })
    expect(result.current.state.kind).toBe('empty')
    expect(load).not.toHaveBeenCalled()
    rerender({ on: true })
    await waitFor(() => expect(result.current.data).toBe(5))
    rerender({ on: false })
    await waitFor(() => expect(result.current.data).toBeNull())
  })

  it('a late reply for old dependencies is dropped', async () => {
    const resolvers: Record<string, (v: string) => void> = {}
    const { result, rerender } = renderHook(({ symbol }) => useRemote(() => new Promise<string>((r) => { resolvers[symbol] = r }), [symbol]), { initialProps: { symbol: 'BTC' } })
    rerender({ symbol: 'ETH' })
    expect([result.current.data, result.current.state.kind]).toEqual([null, 'loading']) // 旧合约的数据不留在新合约名下
    await act(async () => resolvers['ETH']?.('eth-data'))
    await act(async () => resolvers['BTC']?.('btc-data'))
    expect(result.current.data).toBe('eth-data')
  })

  it('setData replaces the snapshot with what a push delivered', async () => {
    const { result } = renderHook(() => useRemote(async () => [1], []))
    await waitFor(() => expect(result.current.data).toEqual([1]))
    act(() => result.current.setData((prev) => [...(prev ?? []), 2]))
    expect(result.current.data).toEqual([1, 2])
  })
})

describe('useCursorPages', () => {
  const pages: Record<string, Page<string, string>> = {
    first: { rows: ['a', 'b'], next: 'c2' },
    c2: { rows: ['c', 'd'], next: 'c3' },
    c3: { rows: ['e'], next: null },
  }
  const fetchPage = vi.fn(async (cursor: string | null) => pages[cursor ?? 'first'] as Page<string, string>)
  beforeEach(() => fetchPage.mockClear())

  it('walks forward to the last page and back, with page numbers and both ends detected', async () => {
    const { result } = renderHook(() => useCursorPages(fetchPage, []))
    await waitFor(() => expect(result.current.rows).toEqual(['a', 'b']))
    expect([result.current.page, result.current.hasPrev, result.current.hasNext]).toEqual([1, false, true])
    act(() => result.current.next())
    await waitFor(() => expect(result.current.rows).toEqual(['c', 'd']))
    act(() => result.current.next())
    await waitFor(() => expect(result.current.rows).toEqual(['e']))
    expect([result.current.page, result.current.hasPrev, result.current.hasNext]).toEqual([3, true, false])
    act(() => result.current.next()) // 到底了：不动
    expect(result.current.page).toBe(3)
    act(() => result.current.prev())
    await waitFor(() => expect(result.current.rows).toEqual(['c', 'd']))
    act(() => result.current.prev())
    act(() => result.current.prev()) // 已经在第一页：不动
    await waitFor(() => expect(result.current.rows).toEqual(['a', 'b']))
    expect(result.current.page).toBe(1)
  })

  it('an empty result is one page with no rows; changing the filter returns to page one', async () => {
    const byFilter = vi.fn(async (filter: string, cursor: string | null): Promise<Page<string, string>> => (filter === 'none' ? { rows: [], next: null } : pages[cursor ?? 'first'] as Page<string, string>))
    const { result, rerender } = renderHook(({ filter }) => useCursorPages((c: string | null) => byFilter(filter, c), [filter]), { initialProps: { filter: 'all' } })
    await waitFor(() => expect(result.current.rows).toEqual(['a', 'b']))
    act(() => result.current.next())
    await waitFor(() => expect(result.current.page).toBe(2))
    rerender({ filter: 'none' })
    expect(result.current.page).toBe(1)
    expect(result.current.rows).toEqual([]) // 上一个筛选条件的行不留着
    await waitFor(() => expect(result.current.state.kind).toBe('ready'))
    expect([result.current.rows, result.current.hasNext, result.current.hasPrev]).toEqual([[], false, false])
  })

  it('no fetcher, no request', () => {
    const { result } = renderHook(() => useCursorPages<string, string>(null, []))
    expect(result.current.rows).toEqual([])
    expect(fetchPage).not.toHaveBeenCalled()
  })
})

describe('useForm', () => {
  interface V { amount: string }
  const validate = (v: V) => (v.amount === '' ? { amount: 'Enter an amount' } : {})

  it('does not submit invalid input, shows errors only after the first attempt, and keeps what was typed', () => {
    const submit = vi.fn(async () => undefined)
    const { result } = renderHook(() => useForm<V, { amount?: string }>({ initial: { amount: '' }, validate, submit }))
    expect(result.current.showErrors).toBe(false)
    act(() => result.current.onSubmit())
    expect(result.current.showErrors).toBe(true)
    expect(result.current.errors).toEqual({ amount: 'Enter an amount' })
    expect(submit).not.toHaveBeenCalled()
    expect(result.current.values).toEqual({ amount: '' })
  })

  it('is pending in the same tick as the click, ignores a second click, and reuses the idempotency key for a retry of the same content', async () => {
    let attempt = 0
    const keys: string[] = []
    let release: () => void = () => undefined
    const submit = vi.fn((_: V, key: string) => { keys.push(key); return ++attempt === 1 ? new Promise<void>((_, reject) => { release = () => reject(new Error('timeout')) }) : Promise.resolve() })
    const { result } = renderHook(() => useForm<V, { amount?: string }>({ initial: { amount: '5' }, validate, submit }))
    act(() => result.current.onSubmit())
    expect(result.current.pending).toBe(true)
    act(() => result.current.onSubmit())
    expect(submit).toHaveBeenCalledTimes(1)
    await act(async () => release())
    expect(result.current.pending).toBe(false)
    expect(result.current.failure).toBeInstanceOf(Error)
    await act(async () => result.current.onSubmit())
    expect(result.current.succeeded).toBe(true)
    expect(result.current.failure).toBeNull()
    expect(keys[1]).toBe(keys[0]) // 同一份内容的重试：同一个键
  })

  it('editing after a failure takes a new key and clears the old result; reset returns to the start', async () => {
    const keys: string[] = []
    const submit = vi.fn(async (_: V, key: string) => { keys.push(key); throw new Error('rejected') })
    const { result } = renderHook(() => useForm<V, { amount?: string }>({ initial: { amount: '5' }, validate, submit }))
    await act(async () => result.current.onSubmit())
    expect(result.current.failure).toBeInstanceOf(Error)
    act(() => result.current.set({ amount: '6' }))
    expect(result.current.failure).toBeNull()
    await act(async () => result.current.onSubmit({ preventDefault: () => undefined } as never))
    expect(keys[1]).not.toBe(keys[0])
    act(() => result.current.reset())
    expect([result.current.values, result.current.failure, result.current.showErrors]).toEqual([{ amount: '5' }, null, false])
  })
})

describe('LocalTime', () => {
  it('shows local time, offers UTC on hover, and is machine-readable', () => {
    render(<><LocalTime tsNs={0n} /><LocalTime tsNs={0n} showZone /></>)
    const [plain, zoned] = screen.getAllByRole('time')
    expect(plain?.getAttribute('title')).toBe('UTC 1970-01-01 00:00:00')
    expect(plain?.getAttribute('datetime')).toBe('1970-01-01T00:00:00.000Z')
    expect(plain?.textContent).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
    expect(zoned?.textContent).toMatch(/ UTC([+-]\d{1,2}(:\d{2})?)?$/)
  })

  it('ms shows milliseconds; the hover UTC time stays at seconds', () => {
    render(<LocalTime ms tsNs={1_000_000_000_123_999_999n} />)
    const el = screen.getByRole('time')
    expect(el.textContent).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}\.123$/)
    expect(el.getAttribute('title')).toBe('UTC 2001-09-09 01:46:40')
  })
})
