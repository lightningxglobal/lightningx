import { transferStatus } from '../../api/rust/account'
import { useEffect, useState } from 'react'
import { Link } from 'react-router'
import { useTranslation } from 'react-i18next'
import { useTradePage } from '../trade/TradePageContext'
import { useSession } from '../session/SessionProvider'
import { useRustAccount } from './Account'
import { read } from '../../api/rust/http'
import { Button, ConfirmDialog, NumberInput, Panel, Select, Tabs } from '../../shared/ui'
import { parseDecimalInput, formatFixed } from '../../shared/format/fixed'
import './panels.css'

export function Ticket() {
  const { sym, picked, sideIntent } = useTradePage()
  const { t } = useTranslation('trade')
  const { t: tc } = useTranslation()
  const { data, online, message, submit } = useRustAccount()
  const [buy, setBuy] = useState(true)
  const [price, setPrice] = useState(picked.price)
  const [qty, setQty] = useState('')
  const [tif, setTif] = useState('gtc')
  const [confirm, setConfirm] = useState(false)
  useEffect(() => {
    setPrice(picked.price)
  }, [picked])
  useEffect(() => {
    if (sideIntent) setBuy(sideIntent.side === 'SIDE_BUY')
  }, [sideIntent])
  const p = parseDecimalInput(price, sym.priceScale),
    q = parseDecimalInput(qty, sym.qtyScale)
  const valid =
    p.ok && q.ok && p.value > 0n && p.value % sym.tickSize === 0n && q.value >= sym.minQty && q.value % sym.stepSize === 0n
  const side = buy ? 'buy' : 'sell'
  const label = t(buy ? 'side.SIDE_BUY' : 'side.SIDE_SELL')
  return (
    <section className="trade-form-panel" data-testid="order-form">
      <header className="trade-form-head">
        <h2>{t('form.title')}</h2>
        <span>{t('form.limitOnly')}</span>
      </header>
      <form
        className="trade-form-body"
        onSubmit={(e) => {
          e.preventDefault()
          if (valid && online) setConfirm(true)
        }}
      >
        <div className="trade-side">
          <button type="button" className="trade-side-buy" aria-pressed={buy} onClick={() => setBuy(true)}>
            {t('side.SIDE_BUY')}
          </button>
          <button type="button" className="trade-side-sell" aria-pressed={!buy} onClick={() => setBuy(false)}>
            {t('side.SIDE_SELL')}
          </button>
        </div>
        <dl className="trade-kv trade-kv-avail">
          <dt>{t('form.available')}</dt>
          <dd>{data?.funds.available ?? '—'} USDT</dd>
        </dl>
        <NumberInput
          id="order-price"
          label={t('form.price', { quote: 'USDT' })}
          value={price}
          onChange={setPrice}
          scale={sym.priceScale}
          step={sym.tickSize}
        />
        <NumberInput
          id="order-qty"
          label={t('form.qty')}
          value={qty}
          onChange={setQty}
          scale={sym.qtyScale}
          step={sym.stepSize}
          suffix={sym.symbol.split('_')[0]}
        />
        <Select
          label={t('form.tif')}
          value={tif}
          onChange={setTif}
          options={['gtc', 'ioc', 'fok', 'post_only'].map((value) => ({ value, label: value.toUpperCase() }))}
        />
        <Button type="submit" wide size="lg" variant={buy ? 'buy' : 'sell'} disabled={!valid || !online}>
          {label} {sym.symbol.split('_')[0]}
        </Button>
        <p role="status" className="trade-hint">
          {message}
        </p>
        <Link className="trade-link" to="/assets">
          {tc('rust.transfer')}
        </Link>
      </form>
      <ConfirmDialog
        open={confirm && online && valid}
        onOpenChange={setConfirm}
        title={t('confirm.title')}
        confirmLabel={t('confirm.submit')}
        onConfirm={() => {
          if (!online || !valid) return
          setConfirm(false)
          submit(
            {
              symbol: sym.symbol,
              side,
              price: formatFixed(p.value, sym.priceScale),
              quantity: formatFixed(q.value, sym.qtyScale),
            },
            tif,
          )
        }}
      >
        <p>
          {label} {qty} {sym.symbol} @ {price} · {tif.toUpperCase()}
        </p>
      </ConfirmDialog>
    </section>
  )
}

export function Funds() {
  const { data } = useRustAccount()
  const { t } = useTranslation()
  return (
    <Panel title={t('rust.trading')}>
      <dl className="trade-risk-grid">
        {(['equity', 'available', 'used_margin', 'order_margin'] as const).map((k) => (
          <div key={k}>
            <dt>{t(`rust.${k}` as const)}</dt>
            <dd className="num">{data?.funds[k] ?? '—'}</dd>
          </div>
        ))}
      </dl>
    </Panel>
  )
}

type Tab = 'orders' | 'positions' | 'history' | 'fills'
export function Activity({ initial = 'orders' }: { initial?: Tab }) {
  const { data, online, cancel, refresh, message } = useRustAccount()
  const { t } = useTranslation()
  const [tab, setTab] = useState<Tab>(initial)
  const rows = data?.[tab] ?? []
  return (
    <Panel flush>
      <Tabs
        label={t('rust.activity')}
        value={tab}
        onChange={setTab}
        items={(['orders', 'positions', 'history', 'fills'] as const).map((value) => ({
          value,
          label: t(`rust.${value}` as const),
          badge: data?.[value].length,
        }))}
      />
      <div className="lx-list">
        <div className="lx-line">
          <span role="status">{message}</span>
          <Button size="sm" onClick={refresh}>
            {t('rust.refresh')}
          </Button>
        </div>
        {data && rows.length === 0 && <p>{t('rust.empty')}</p>}
        {rows.map((row) => (
          <div
            className="lx-line num"
            key={'trade_id' in row ? row.trade_id + '-' + row.order_id : 'order_id' in row ? row.order_id : row.symbol}
          >
            <strong>{row.symbol}</strong>
            <span>{row.side}</span>
            <span>
              {'filled_quantity' in row ? row.filled_quantity + ' / ' : ''}
              {row.quantity} @ {'entry_price' in row ? row.entry_price : (row.price ?? '—')}
            </span>
            {'order_id' in row && <span>#{row.order_id}</span>}
            {'status' in row && <span>{row.status}</span>}
            {'fee' in row && (
              <span>
                {t('rust.fee')} {row.fee} USDT
              </span>
            )}
            {'used_margin' in row && (
              <span>
                {t('rust.used_margin')} {row.used_margin} USDT
              </span>
            )}
            {tab === 'orders' && 'order_id' in row && (
              <Button size="sm" disabled={!online} onClick={() => cancel(row.order_id)}>
                {t('action.cancel')}
              </Button>
            )}
          </div>
        ))}
      </div>
    </Panel>
  )
}

export function Assets() {
  const { session } = useSession()
  const { data, refresh, online } = useRustAccount()
  const { t } = useTranslation()
  const [value, setValue] = useState('')
  const [direction, setDirection] = useState('to_trading')
  const [status, setStatus] = useState('')
  const storageKey = 'lx-pending-transfer-' + session?.username
  const [transferId, setTransferId] = useState(() => sessionStorage.getItem(storageKey))
  const [pending, setPending] = useState(false)
  const [revision, recheck] = useState(0)
  const token = session?.token
  useEffect(() => {
    if (!transferId || !token || pending) return
    let active = true
    let timer: ReturnType<typeof setTimeout>
    let tries = 0
    const check = async () => {
      let value: string
      try {
        value = await transferStatus(token, transferId)
      } catch {
        value = 'unknown'
      }
      if (!active) return
      setStatus(value)
      if (value === 'done' || value === 'rejected') {
        sessionStorage.removeItem(storageKey)
        setTransferId(null)
        refresh()
      } else if (++tries < 6) timer = setTimeout(() => void check(), 500 * tries)
    }
    void check()
    return () => {
      active = false
      clearTimeout(timer)
    }
  }, [transferId, token, pending, revision, storageKey, refresh])
  const amount = parseDecimalInput(value, 8)
  async function transfer() {
    if (!session || transferId || !amount.ok || amount.value <= 0n || pending) return
    setPending(true)
    const id = crypto.randomUUID()
    try {
      sessionStorage.setItem(storageKey, id)
      setTransferId(id)
      const result = await read<{ status: string }>('transfers', session.token, {
        amount: formatFixed(amount.value, 8),
        client_transfer_id: id,
        direction,
      })
      setStatus(result.status)
      setValue('')
      refresh()
    } catch {
      setStatus(t('rust.unknown'))
    } finally {
      setPending(false)
    }
  }
  return (
    <div className="lx-assets">
      <Funds />
      <Panel title={t('rust.transfer')}>
        <div className="trade-form-body">
          <p>
            {t('rust.funding')} <strong>{data?.wallet ?? '—'} USDT</strong>
          </p>
          <Select
            label={t('rust.direction')}
            value={direction}
            onChange={setDirection}
            options={(['to_trading', 'to_funding'] as const).map((value) => ({ value, label: t(`rust.${value}` as const) }))}
          />
          <NumberInput id="amount" label="USDT" scale={8} step={100000000n} value={value} onChange={setValue} />
          <Button
            variant="primary"
            disabled={!online || !amount.ok || amount.value <= 0n || pending || !!transferId}
            onClick={() => void transfer()}
          >
            {t('rust.transfer')}
          </Button>
          <span role="status">{status}</span>
          {transferId && <Button onClick={() => recheck((n) => n + 1)}>{t('rust.refresh')}</Button>}
          <Link to="/trade" className="trade-link">
            {t('nav.trade')}
          </Link>
        </div>
      </Panel>
    </div>
  )
}
