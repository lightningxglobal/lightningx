import { createContext, useContext, useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { useSession } from '../session/SessionProvider'
import { currentToken } from '../../api/session'
import { catalog } from '../../api/rust/market'
import { AccountUpdates, snapshot, fundsEvent, positionEvent, type Snapshot, type Order } from '../../api/rust/account'
import { batchResult, cancelFrame, orderEvent } from '../../api/rust/protocol'
import { RustError } from '../../api/rust/http'
import { useTranslation } from 'react-i18next'

interface Account {
  data: Snapshot | null
  online: boolean
  message: string
  submit: (o: Pick<Order, 'symbol' | 'price' | 'quantity' | 'side'>, tif: string) => void
  cancel: (id: string) => void
  refresh: () => void
}
const Context = createContext<Account | null>(null)
export const useRustAccount = () => useContext(Context)!

export function RustAccount({ children }: { children: ReactNode }) {
  const { session } = useSession()
  return session ? (
    <Connected key={session.token} token={session.token}>
      {children}
    </Connected>
  ) : (
    children
  )
}

function Connected({ token, children }: { token: string; children: ReactNode }) {
  const { authLost } = useSession()
  const lost = useRef(authLost)
  lost.current = authLost
  const { t } = useTranslation()
  const [data, setData] = useState<Snapshot | null>(null)
  const [online, setOnline] = useState(false)
  const [message, setMessage] = useState('')
  const socket = useRef<WebSocket | null>(null)
  const reload = useRef(() => {})
  const requests = useRef(new Map<string, Order>())

  useEffect(() => {
    let stopped = false
    let ws: WebSocket | undefined
    let retry: ReturnType<typeof setTimeout> | undefined
    let timer: ReturnType<typeof setTimeout> | undefined
    let request: AbortController | undefined
    let pending = false
    const terminal = new Set<string>()
    const changes = new AccountUpdates()
    const live = new Map<string, Order>()

    let symbols: Awaited<ReturnType<typeof catalog>> = []
    const merge = (s: Snapshot): Snapshot => {
      const orders = new Map(s.orders.filter((o) => !terminal.has(o.order_id)).map((o) => [o.order_id, o]))
      for (const [id, o] of live) orders.set(id, o)
      return changes.merge({ ...s, orders: [...orders.values()] })
    }
    const update = () => setData((s) => s && merge(s))
    const refresh = async () => {
      if (stopped || !socket.current) return
      if (request) {
        pending = true
        return
      }
      const ctrl = new AbortController()
      request = ctrl
      changes.begin()
      try {
        const s = await snapshot(token, ctrl.signal)
        if (ctrl.signal.aborted) return
        setData(merge(s))
        setOnline(true)
      } catch (e) {
        if (ctrl.signal.aborted) return
        if (e instanceof RustError && e.status === 401) {
          lost.current()
          return
        }
        setMessage(t('rust.readFailed'))
        setOnline(false)
        pending = true
      } finally {
        if (request === ctrl) {
          request = undefined
          if (pending) {
            pending = false
            schedule(750)
          }
        }
      }
    }
    function schedule(delay = 250) {
      if (!timer)
        timer = setTimeout(() => {
          timer = undefined
          void refresh()
        }, delay)
    }
    reload.current = () => {
      void refresh()
      schedule(600)
    }
    const connect = () => {
      const url = new URL('/ws/private', location.href)
      url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:'
      const s = new WebSocket(url)
      ws = s
      s.binaryType = 'arraybuffer'
      s.onopen = () => s.send(JSON.stringify({ type: 'auth', token: currentToken(token) }))
      s.onmessage = ({ data: b }: { data: ArrayBuffer }) => {
        if (stopped || ws !== s) return
        try {
          const v = new DataView(b)
          switch (v.getUint8(0)) {
            case 1:
              socket.current = s
              void refresh()
              return
            case 2:
              lost.current()
              return
            case 14: {
              const result = batchResult(b)
              if (result.rejected) {
                requests.current.delete(result.batch)
                setMessage(t('rust.rejected') + ' · ' + result.reason)
              }
              return
            }
            case 6: {
              const event = orderEvent(b)
              const draft = requests.current.get(event.client)
              requests.current.delete(event.client)
              if (terminal.has(event.id)) return
              if (['filled', 'canceled', 'rejected'].includes(event.status)) {
                terminal.add(event.id)
                live.delete(event.id)
              } else {
                const row = live.get(event.id) ?? draft
                if (row)
                  live.set(event.id, { ...row, order_id: event.id, status: event.status, filled_quantity: String(event.filled) })
              }
              setMessage('#' + event.id + ' · ' + event.status + (event.reason ? ' · ' + event.reason : ''))
              update()
              schedule()
              return
            }
            case 16:
              changes.funds = fundsEvent(v)
              update()
              schedule()
              return
            case 17: {
              const event = positionEvent(b, symbols)
              if (event && event.version >= (changes.positions.get(event.position.symbol)?.version ?? 0n)) {
                changes.positions.set(event.position.symbol, event)
                update()
              }
              schedule()
              return
            }
            case 11:
              if (v.byteLength > 5) setMessage(t('rust.rejected'))
              schedule()
              return
            case 4:
            case 13:
              setMessage(t('rust.rejected'))
              schedule()
              return
            case 8:
            case 9:
              schedule()
          }
        } catch {
          setMessage(t('rust.unknown'))
          s.close()
        }
      }
      s.onclose = () => {
        if (stopped) return
        socket.current = null
        setOnline(false)
        setData(null)
        request?.abort()
        request = undefined
        changes.begin()
        live.clear()
        requests.current.clear()
        setMessage(t('rust.unknown'))
        retry = setTimeout(connect, 1000)
      }
    }
    void catalog().then(
      (rows) => {
        symbols = rows
      },
      () => {},
    )
    connect()
    return () => {
      stopped = true
      request?.abort()
      clearTimeout(timer)
      clearTimeout(retry)
      socket.current = null
      ws?.close()
    }
  }, [token, t])

  const refresh = useCallback(() => reload.current(), [])
  function send(payload: string) {
    if (!online || socket.current?.readyState !== WebSocket.OPEN) {
      setMessage(t('rust.unknown'))
      return false
    }
    socket.current.send(payload)
    setMessage(t('rust.pending'))
    return true
  }
  const submit: Account['submit'] = (o, tif) => {
    const id = crypto.randomUUID().replaceAll('-', '').slice(0, 16)
    if (
      send(
        JSON.stringify({
          type: 'place_orders',
          batch_id: id,
          orders: [
            {
              client_order_id: id,
              symbol: o.symbol,
              side: o.side,
              price: o.price,
              qty: o.quantity,
              order_type: 'limit',
              time_in_force: tif,
            },
          ],
        }),
      )
    ) {
      requests.current.set(id, { ...o, client_order_id: id, order_id: '', status: 'pending', filled_quantity: '0' })
    }
  }
  return (
    <Context.Provider value={{ data, online, message, submit, cancel: (id) => send(cancelFrame(id)), refresh }}>
      {children}
    </Context.Provider>
  )
}
