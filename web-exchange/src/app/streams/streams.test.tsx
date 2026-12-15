// @vitest-environment jsdom
// 两个数据流上下文：一条连接多个订阅者、按需连接、换页不断、换登录重建；以及平台状态。
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { StrictMode, useState, type ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { WsFrame } from '../../api/types'
import { LINGER_MS } from './hub'
import { PlatformProvider, useKnownPlatformState, usePlatformStatus } from './Platform'
import { StreamsProvider, useChannels, useConnectionStatus, usePrivateStream, usePublicStream } from './Streams'

vi.mock('../account/CurrentAccount', () => ({ useCurrentAccount: () => account }))
const refreshNow = vi.fn()
vi.mock('../../api', async (original) => ({ ...await original<typeof import('../../api')>(), refreshNow: (...args: unknown[]) => refreshNow(...args) as unknown }))
let account: { token: string } | null = null

class Socket {
  static all: Socket[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  sent: { op: string; channels?: string[]; token?: string }[] = []
  closed = false
  constructor(readonly url: string) { Socket.all.push(this) }
  send(s: string) { this.sent.push(JSON.parse(s) as { op: string; channels?: string[] }) }
  close() { this.closed = true }
  open() {
    this.onopen?.({})
    if (this.sent.at(-1)?.op === 'login') this.push({ type: 'ack', op: 'login', req_id: 'login', data: { account: '5', expires_at: '2030-01-01T00:00:00Z' } })
  }
  push(data: unknown) { this.onmessage?.({ data: JSON.stringify(data) }) }
}
const market = () => Socket.all.filter((s) => s.url.endsWith('/api/v1/market/ws'))
const priv = () => Socket.all.filter((s) => s.url.endsWith('/api/v1/ws'))
const tob = (symbol: string) => ({ channel: `tob.${symbol}`, type: 'tob', data: { symbol, bid_price: '1', bid_qty: '1', ask_price: '0', ask_qty: '0', depth_seq: '1', ts_ns: '1' } })

let fetched: string[]
beforeEach(() => {
  Socket.all = []
  account = null
  fetched = []
  refreshNow.mockReset()
  vi.stubGlobal('WebSocket', Socket)
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    fetched.push(url)
    return new Response(JSON.stringify({ state: 'RUNNING' }), { status: 200 })
  }))
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

function Sub({ which, channels, seen, name }: { which: 'public' | 'private'; channels: string[]; seen: string[]; name: string }) {
  const pub = usePublicStream()
  const pri = usePrivateStream()
  useChannels(which === 'public' ? pub : pri, channels, {
    onFrame: (f: WsFrame) => seen.push(`${name}:${f.kind}`),
    onRaw: (v) => seen.push(`${name}:raw:${(v as { channel?: string }).channel ?? ''}`),
    onOpen: (i) => seen.push(`${name}:open:${i.reconnect}`),
    onBadFrame: () => seen.push(`${name}:bad`),
  })
  return null
}
const Status = () => <span data-testid="status">{String(useConnectionStatus())}</span>
const wrap = (children: ReactNode, token: string | null = null, onAuthLost = () => undefined) => (
  <StreamsProvider token={token} onAuthLost={onAuthLost}>{children}<Status /></StreamsProvider>
)

describe('public stream: one connection for the whole site', () => {
  it('connects only when somebody subscribes; two subscribers share the connection and the union of their channels', async () => {
    const seen: string[] = []
    function Page() {
      const [second, setSecond] = useState(false)
      return <><Sub which="public" channels={['tob.BTC_USDT']} seen={seen} name="a" />{second && <Sub which="public" channels={['tob.BTC_USDT', 'trades.BTC_USDT']} seen={seen} name="b" />}<button onClick={() => setSecond(true)}>more</button></>
    }
    render(wrap(<Page />))
    expect(market()).toHaveLength(1)
    expect(screen.getByTestId('status').textContent).toBe('connecting')
    await act(async () => market()[0]?.open())
    expect(screen.getByTestId('status').textContent).toBe('connected')
    expect(market()[0]?.sent).toEqual([{ op: 'subscribe', channels: ['tob.BTC_USDT'] }])
    await act(async () => screen.getByText('more').click())
    expect(market()).toHaveLength(1)
    expect(market()[0]?.sent.at(-1)).toEqual({ op: 'subscribe', channels: ['trades.BTC_USDT'] }) // 只发差量
    await act(async () => market()[0]?.push(tob('BTC_USDT')))
    // b 接上的是已经连着的连接：补一次 onOpen
    expect(seen).toEqual(['a:open:false', 'b:open:false', 'a:raw:tob.BTC_USDT', 'b:raw:tob.BTC_USDT', 'a:tob', 'b:tob'])
  })

  it('a page with no subscriber opens no connection and shows no connection status', () => {
    render(wrap(<p>static page</p>))
    expect(Socket.all).toEqual([])
    expect(screen.getByTestId('status').textContent).toBe('null')
  })

  it('changing channels sends only the difference; leaving unsubscribes; the connection lingers so the next page reuses it', async () => {
    vi.useFakeTimers()
    const seen: string[] = []
    function Pages() {
      const [page, setPage] = useState<'btc' | 'eth' | 'none' | 'back'>('btc')
      return (
        <>
          {(page === 'btc' || page === 'eth') && <Sub which="public" channels={[`tob.${page === 'btc' ? 'BTC_USDT' : 'ETH_USDT'}`]} seen={seen} name="p" />}
          {page === 'back' && <Sub which="public" channels={['tob.BTC_USDT']} seen={seen} name="q" />}
          {(['eth', 'none', 'back'] as const).map((p) => <button key={p} onClick={() => setPage(p)}>{p}</button>)}
        </>
      )
    }
    render(wrap(<Pages />))
    await act(async () => market()[0]?.open())
    await act(async () => screen.getByText('eth').click())
    expect(market()[0]?.sent.slice(1)).toEqual([{ op: 'unsubscribe', channels: ['tob.BTC_USDT'] }, { op: 'subscribe', channels: ['tob.ETH_USDT'] }])
    await act(async () => screen.getByText('none').click())
    expect(market()[0]?.sent.at(-1)).toEqual({ op: 'unsubscribe', channels: ['tob.ETH_USDT'] })
    expect(screen.getByTestId('status').textContent).toBe('null')
    expect(market()[0]?.closed).toBe(false)
    await act(async () => { vi.advanceTimersByTime(LINGER_MS - 1) })
    await act(async () => screen.getByText('back').click())
    expect(market()).toHaveLength(1) // 同一条连接
    expect(market()[0]?.sent.at(-1)).toEqual({ op: 'subscribe', channels: ['tob.BTC_USDT'] })
    await act(async () => { vi.advanceTimersByTime(LINGER_MS * 2) })
    expect(market()[0]?.closed).toBe(false) // 又有人用了：不再断
  })

  it('re-subscribing within the linger window reuses the open connection: status is connected at once, and the newcomer gets its onOpen', async () => {
    vi.useFakeTimers()
    const seen: string[] = []
    function Pages() {
      const [page, setPage] = useState<'a' | 'none' | 'b'>('a')
      return (
        <>
          {page === 'a' && <Sub which="public" channels={['tob.BTC_USDT']} seen={seen} name="a" />}
          {page === 'b' && <Sub which="public" channels={['tob.BTC_USDT']} seen={seen} name="b" />}
          {(['none', 'b'] as const).map((p) => <button key={p} onClick={() => setPage(p)}>{p}</button>)}
        </>
      )
    }
    render(wrap(<Pages />))
    await act(async () => market()[0]?.open())
    expect(screen.getByTestId('status').textContent).toBe('connected')
    await act(async () => screen.getByText('none').click())
    expect(screen.getByTestId('status').textContent).toBe('null')
    await act(async () => { vi.advanceTimersByTime(LINGER_MS - 1) })
    await act(async () => screen.getByText('b').click())
    expect(market()).toHaveLength(1)
    expect(screen.getByTestId('status').textContent).toBe('connected') // 不是 null，也不用等下一次断线才更新
    expect(seen.filter((s) => s.startsWith('b:'))).toEqual(['b:open:false']) // 连接早就开着：补一次 onOpen，它据此取首份数据
  })

  it('while the connection only lingers with no subscriber, its status changes are not reported; a later subscriber learns the current one', async () => {
    vi.useFakeTimers()
    function Pages() {
      const [on, setOn] = useState(true)
      return <>{on && <Sub which="public" channels={['tob.BTC_USDT']} seen={[]} name="p" />}<button onClick={() => setOn(!on)}>toggle</button></>
    }
    render(wrap(<Pages />))
    await act(async () => market()[0]?.open())
    await act(async () => screen.getByText('toggle').click())
    await act(async () => market()[0]?.onclose?.({})) // 留守期间掉线
    expect(screen.getByTestId('status').textContent).toBe('null') // 没人用实时数据：不亮「重连中」
    await act(async () => screen.getByText('toggle').click())
    expect(screen.getByTestId('status').textContent).toBe('reconnecting')
  })

  it('a second subscriber joining an open connection that others use also gets its onOpen once', async () => {
    const seen: string[] = []
    function Page() {
      const [second, setSecond] = useState(false)
      return <><Sub which="public" channels={['tob.BTC_USDT']} seen={seen} name="a" />{second && <Sub which="public" channels={['tob.BTC_USDT']} seen={seen} name="b" />}<button onClick={() => setSecond(true)}>more</button></>
    }
    render(wrap(<Page />))
    await act(async () => market()[0]?.open())
    await act(async () => screen.getByText('more').click())
    expect(seen).toEqual(['a:open:false', 'b:open:false'])
    expect(market()[0]?.sent).toEqual([{ op: 'subscribe', channels: ['tob.BTC_USDT'] }]) // 频道已经订着：不再发，服务端也不会再推首帧
  })

  it('with nobody left for the linger period the connection is closed, and a later subscriber gets a new one', async () => {
    vi.useFakeTimers()
    function Pages() {
      const [on, setOn] = useState(true)
      return <>{on && <Sub which="public" channels={['tob.BTC_USDT']} seen={[]} name="p" />}<button onClick={() => setOn(!on)}>toggle</button></>
    }
    render(wrap(<Pages />))
    await act(async () => market()[0]?.open())
    await act(async () => screen.getByText('toggle').click())
    await act(async () => { vi.advanceTimersByTime(LINGER_MS) })
    expect(market()[0]?.closed).toBe(true)
    await act(async () => screen.getByText('toggle').click())
    expect(market()).toHaveLength(2)
  })

  it('a frame that cannot be decoded reaches onBadFrame and does not drop the connection', async () => {
    const seen: string[] = []
    render(wrap(<Sub which="public" channels={['tob.BTC_USDT']} seen={seen} name="a" />))
    await act(async () => market()[0]?.open())
    await act(async () => market()[0]?.push({ channel: 'tob.BTC_USDT', type: 'tob', data: { symbol: 'BTC_USDT' } }))
    expect(seen).toContain('a:bad')
    expect(market()[0]?.closed).toBe(false)
  })

  it('unmounting the provider closes the connection at once and detaches its handlers', async () => {
    const { unmount } = render(wrap(<Sub which="public" channels={['tob.BTC_USDT']} seen={[]} name="a" />))
    await act(async () => market()[0]?.open())
    unmount()
    expect(market()[0]?.closed).toBe(true)
    expect(market()[0]?.onmessage).toBeNull()
  })

  it('survives React StrictMode remounting effects (development): exactly one live connection, still subscribed', async () => {
    const seen: string[] = []
    render(<StrictMode>{wrap(<Sub which="public" channels={['tob.BTC_USDT']} seen={seen} name="a" />)}</StrictMode>)
    const live = market().filter((s) => !s.closed)
    expect(live).toHaveLength(1)
    await act(async () => live[0]?.open())
    expect(live[0]?.sent).toEqual([{ op: 'subscribe', channels: ['tob.BTC_USDT'] }])
    await act(async () => live[0]?.push(tob('BTC_USDT')))
    expect(seen.filter((s) => s === 'a:tob')).toHaveLength(1)
  })

  it('using a stream outside the provider is a programming error', () => {
    const quiet = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    expect(() => render(<Sub which="public" channels={['x']} seen={[]} name="a" />)).toThrow(/StreamsProvider/)
    quiet.mockRestore()
  })
})

describe('private stream: belongs to the current account', () => {
  it('without a login a subscription does nothing: no connection, no status', () => {
    render(wrap(<Sub which="private" channels={['orders']} seen={[]} name="a" />, null))
    expect(Socket.all).toEqual([])
    expect(screen.getByTestId('status').textContent).toBe('null')
  })

  it('logs in with the account token, subscribes, hands unknown-channel frames to onRaw, and the status is the worse of the two connections', async () => {
    const seen: string[] = []
    render(wrap(<><Sub which="public" channels={['tob.BTC_USDT']} seen={[]} name="m" /><Sub which="private" channels={['orders', 'account']} seen={seen} name="p" /></>, 'tok-1'))
    expect([market().length, priv().length]).toEqual([1, 1])
    await act(async () => market()[0]?.open())
    expect(screen.getByTestId('status').textContent).toBe('connecting') // 私有连接还没好
    await act(async () => priv()[0]?.open())
    expect(screen.getByTestId('status').textContent).toBe('connected')
    expect(priv()[0]?.sent).toEqual([{ op: 'login', req_id: 'login', token: 'tok-1' }, { op: 'subscribe', channels: ['orders', 'account'] }])
    await act(async () => priv()[0]?.push({ channel: 'account', type: 'snapshot', seq: '1', data: {} }))
    expect(seen).toEqual(['p:open:false', 'p:raw:account', 'p:unknown'])
    // 续期帧带着新令牌：订阅者什么都收不到——onRaw 没有，onFrame 也没有
    seen.length = 0
    await act(async () => priv()[0]?.push({ type: 'session', token: 'renewed-secret', expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z' }))
    expect(seen).toEqual([])
    await act(async () => priv()[0]?.onclose?.({}))
    expect(screen.getByTestId('status').textContent).toBe('reconnecting')
  })

  it('a different login gets a new connection; the old one is closed and its subscribers resubscribe', async () => {
    function Switch() {
      const [token, setToken] = useState<string | null>('tok-a')
      return (
        <StreamsProvider token={token} onAuthLost={() => undefined}>
          <Sub which="private" channels={['orders']} seen={[]} name="p" />
          <button onClick={() => setToken('tok-b')}>b</button>
          <button onClick={() => setToken(null)}>out</button>
          <Status />
        </StreamsProvider>
      )
    }
    render(<Switch />)
    await act(async () => priv()[0]?.open())
    await act(async () => screen.getByText('b').click())
    expect(priv()).toHaveLength(2)
    expect(priv()[0]?.closed).toBe(true)
    await act(async () => priv()[1]?.open())
    expect(priv()[1]?.sent[0]).toEqual({ op: 'login', req_id: 'login', token: 'tok-b' })
    await act(async () => screen.getByText('out').click())
    expect(priv()[1]?.closed).toBe(true)
    expect(priv()).toHaveLength(2)
    expect(screen.getByTestId('status').textContent).toBe('null')
  })
})

describe('private stream: connections nobody holds, and late subscribers', () => {
  it('a login refused while a refresh is in flight does not restart the connection after everyone has left and the linger expired', async () => {
    vi.useFakeTimers()
    let finishRefresh: (r: unknown) => void = () => undefined
    refreshNow.mockReturnValue(new Promise((resolve) => { finishRefresh = resolve }))
    function Pages() {
      const [on, setOn] = useState(true)
      return <>{on && <Sub which="private" channels={['orders']} seen={[]} name="p" />}<button onClick={() => setOn(false)}>leave</button></>
    }
    render(wrap(<Pages />, 'tok-1'))
    await act(async () => {
      priv()[0]?.onopen?.({})
      priv()[0]?.push({ type: 'error', op: 'login', req_id: 'login', err_code: 2009, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: '' })
    })
    expect(refreshNow).toHaveBeenCalledTimes(1) // 登录帧被拒：刷新一次，结果还没回来
    await act(async () => screen.getByText('leave').click())
    await act(async () => { vi.advanceTimersByTime(LINGER_MS) }) // 留守期满：Hub 丢掉这条连接
    await act(async () => finishRefresh({ ok: true, token: 't2', accessExpiresAt: '2030-01-01T00:00:00Z', expiresInS: 180 }))
    expect(priv()).toHaveLength(1) // 没有被重新拉起来
    expect(screen.getByTestId('status').textContent).toBe('null')
  })

  it('the same refresh result does restart the connection while it is still the one in use', async () => {
    let finishRefresh: (r: unknown) => void = () => undefined
    refreshNow.mockReturnValue(new Promise((resolve) => { finishRefresh = resolve }))
    render(wrap(<Sub which="private" channels={['orders']} seen={[]} name="p" />, 'tok-1'))
    await act(async () => {
      priv()[0]?.onopen?.({})
      priv()[0]?.push({ type: 'error', op: 'login', req_id: 'login', err_code: 2009, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: '' })
    })
    await act(async () => finishRefresh({ ok: true, token: 't2', accessExpiresAt: '2030-01-01T00:00:00Z', expiresInS: 180 }))
    expect(priv()).toHaveLength(2)
  })

  it('after a 2015 refusal a subscriber that arrives later is told too, instead of waiting on "connecting" forever', async () => {
    const denied: string[] = []
    function Late({ name }: { name: string }) {
      useChannels(usePrivateStream(), ['orders'], { onScopeDenied: () => denied.push(name) })
      return null
    }
    function Page() {
      const [second, setSecond] = useState(false)
      return <><Late name="a" />{second && <Late name="b" />}<button onClick={() => setSecond(true)}>more</button></>
    }
    render(wrap(<Page />, 'tok-1'))
    await act(async () => {
      priv()[0]?.onopen?.({})
      priv()[0]?.push({ type: 'error', op: 'login', req_id: 'login', err_code: 2015, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: '' })
    })
    expect(denied).toEqual(['a'])
    expect(refreshNow).not.toHaveBeenCalled()
    await act(async () => screen.getByText('more').click())
    expect(denied).toEqual(['a', 'b'])
    expect(priv()).toHaveLength(1)
  })
})

describe('platform status', () => {
  const Watcher = () => <span data-testid="platform">{usePlatformStatus()}</span>
  const Known = () => <span data-testid="known">{useKnownPlatformState()}</span>
  const tree = (token: string | null, watching: boolean) => (
    <StreamsProvider token={token} onAuthLost={() => undefined}>
      <PlatformProvider>{watching && <Watcher />}<Known /></PlatformProvider>
    </StreamsProvider>
  )

  it('nothing is fetched or subscribed until a page uses it, or without a login', () => {
    account = { token: 'tok-1' }
    const { rerender } = render(tree('tok-1', false))
    expect(fetched).toEqual([])
    expect(Socket.all).toEqual([])
    account = null
    rerender(tree(null, true))
    expect(fetched).toEqual([])
    expect(screen.getByTestId('platform').textContent).toBe('UNKNOWN')
  })

  it('takes one HTTP snapshot, then follows the platform channel; no polling', async () => {
    account = { token: 'tok-1' }
    render(tree('tok-1', true))
    await waitFor(() => expect(screen.getByTestId('platform').textContent).toBe('RUNNING'))
    expect(fetched).toEqual(['/api/v1/platform-status'])
    await act(async () => priv()[0]?.open())
    expect(priv()[0]?.sent.at(-1)).toEqual({ op: 'subscribe', channels: ['platform'] })
    await act(async () => priv()[0]?.push({ channel: 'platform', type: 'update', data: { state: 'PAUSED' } }))
    expect(screen.getByTestId('platform').textContent).toBe('PAUSED')
    expect(screen.getByTestId('known').textContent).toBe('PAUSED')
    await act(async () => priv()[0]?.push({ channel: 'platform', type: 'update', data: { state: 7 } })) // 解不开：不改已知状态
    expect(screen.getByTestId('platform').textContent).toBe('PAUSED')
    expect(fetched).toHaveLength(1)
  })

  it('a failed snapshot leaves the state UNKNOWN (not "paused") until the channel says otherwise', async () => {
    account = { token: 'tok-1' }
    vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 503 })))
    render(tree('tok-1', true))
    await act(async () => priv()[0]?.open())
    expect(screen.getByTestId('platform').textContent).toBe('UNKNOWN')
    await act(async () => priv()[0]?.push({ channel: 'platform', type: 'snapshot', data: { state: 'RUNNING' } }))
    expect(screen.getByTestId('platform').textContent).toBe('RUNNING')
  })
})
