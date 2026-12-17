import { Refused } from '../../api/rust/private'
import {rust} from '../../api/rust/http'
// 底部「仓位与委托」面板（规划 5.2、6.3）：仓位、当前委托、历史委托、成交，可按当前合约筛选。
// 数据原则（7.2）：推送只用来触发，列表以查询为准；仓位帧自带完整视图直接替换。手机宽度表格改卡片。
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import type { Position } from '../../api/accountRead'
import { PAGE_LIMIT, lookupOrderById, queryClosedOrdersPage, queryFills, queryOrders } from '../../api/orders'
import { cancelAllOrders, cancelOrder } from '../../api/trading'
import type { Fill, OrderStatus, OrderView, Side, SymbolInfo } from '../../api/types'
import { useConnectionStatus } from '../../app/streams/Streams'
import { useTradePage } from '../../app/trade/TradePageContext'
import { usePlatformStatus } from '../../app/streams/Platform'
import { useCursorPages } from '../../app/data/useCursorPages'
import { useRemote } from '../../app/data/useRemote'
import { useCapability } from '../../shared/errors/capability'
import { CODE, codeOf, copyForCode, describeError, hasUnknownWriteOutcome } from '../../shared/errors/errors'
import { formatFixed } from '../../shared/format/fixed'
import { zoneLabel } from '../../shared/format/time'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { useBreakpoint } from '../../shared/hooks/useBreakpoint'
import { Button, Checkbox, ConfirmDialog, DataTable, LocalTime, Num, Pagination, StateView, READY, Tabs, Tag, useToast, type Column, type DataState, type Tone } from '../../shared/ui'
import { IsolatedMarginDialog } from './IsolatedMarginDialog'
import { moneyOf, useSymbolAccount } from './symbolContext'
import { PositionHistoryPanel } from './PositionHistoryPanel'
import { runPositionAction } from './positionActions'
import { useTradeData } from './tradeData'

type TabId = 'positions' | 'orders' | 'history' | 'fills' | 'position-history'

const HISTORY_PAGE = 50
const CURSOR_INVALID = 6010
const REJECTION_REFRESH_MS = 500
const REJECTION_REFRESH_WINDOW_MS = 4000
const FILLS_LIMIT = 100

const isOpen = (s: OrderStatus): boolean => s === 'ORDER_STATUS_NEW' || s === 'ORDER_STATUS_PARTIALLY_FILLED' || s === 'ORDER_STATUS_ACCEPTED'

const STATUS_TONE: Record<OrderStatus, Tone> = {
  ORDER_STATUS_NEW: 'accent',
  ORDER_STATUS_ACCEPTED: 'accent',
  ORDER_STATUS_PARTIALLY_FILLED: 'warn',
  ORDER_STATUS_FILLED: 'neutral',
  ORDER_STATUS_CANCELED: 'neutral',
  ORDER_STATUS_REJECTED: 'danger',
}

/** 订单状态徽章：文字说明状态，颜色只是加强。 */
export function StatusTag({ status }: { status: OrderStatus }) {
  const { t } = useTranslation('trade')
  return <Tag tone={STATUS_TONE[status]}>{t(`status.${status}`)}</Tag>
}

function SideTag({ side }: { side: Side | null }) {
  const { t } = useTranslation('trade')
  const { t: tc } = useTranslation()
  if (side === null) return <span className="faint">{tc('state.dash')}</span>
  return <Tag tone={side === 'SIDE_BUY' ? 'buy' : 'sell'}>{t(`side.${side}`)}</Tag>
}

/** 手机：每行一张卡片。列照旧，key 为 actions 的列放在卡片底部。 */
function RowCards<R>({ label, columns, rows, rowKey, state, emptyMessage }: { label: string; columns: readonly Column<R>[]; rows: readonly R[]; rowKey: (r: R) => string; state: DataState; emptyMessage: ReactNode }) {
  const shown: DataState = state.kind === 'ready' && rows.length === 0 ? { kind: 'empty', message: emptyMessage } : state
  const fields = columns.filter((c) => c.key !== 'actions')
  const actions = columns.find((c) => c.key === 'actions')
  return (
    <StateView state={shown}>
      <ul className="trade-cards" aria-label={label}>
        {rows.map((r) => (
          <li key={rowKey(r)} className="trade-card">
            <dl>
              {fields.map((c) => (
                <div key={c.key}>
                  <dt>{c.header}</dt>
                  <dd className={c.numeric === true ? 'num' : undefined}>{c.render(r)}</dd>
                </div>
              ))}
            </dl>
            {actions !== undefined && <div className="trade-card-actions">{actions.render(r)}</div>}
          </li>
        ))}
      </ul>
    </StateView>
  )
}

function Table<R>(props: { label: string; columns: readonly Column<R>[]; rows: readonly R[]; rowKey: (r: R) => string; state: DataState; emptyMessage: ReactNode }) {
  const narrow = useBreakpoint() === 'narrow'
  return narrow ? <RowCards {...props} /> : <DataTable {...props} className="trade-table" />
}

export function BottomPanel({ sym }: { sym: SymbolInfo }) {
  const { t } = useTranslation('trade')
  const { t: tc } = useTranslation()
  const { t: ta } = useTranslation('assets')
  const { t: tcErr } = useTranslation('errors')
  const data = useTradeData()
  const acct = useSymbolAccount(sym)
  const toast = useToast()
  const platform = usePlatformStatus()
  const conn = useConnectionStatus()
  const { symbols } = useTradePage()
  const [tab, setTab] = useState<TabId>('orders')
  const [currentOnly, setCurrentOnly] = useState(true)
  const filterSymbol = currentOnly ? sym.symbol : undefined
  const symbolOf = (code: string) => code === sym.symbol ? sym : symbols.find((s) => s.symbol === code)
  const [confirmAll, setConfirmAll] = useState(false)
  const [marginFor, setMarginFor] = useState<Position | null>(null)
  const commandOff = useCapability('user-command') === 'unavailable'
  const [pendingIds, setPendingIds] = useState<ReadonlySet<string>>(new Set())
  const [unconfirmedCancels, setUnconfirmedCancels] = useState<ReadonlyMap<bigint, string>>(new Map())
  const [terminalCancels, setTerminalCancels] = useState<ReadonlySet<bigint>>(new Set())
  const [checkedCancel, setCheckedCancel] = useState<{ id: bigint; status: OrderStatus | null } | null>(null)
  const alive = useRef(true)
  useEffect(() => {
    alive.current = true
    return () => { alive.current = false }
  }, [])
  const token = data.token ?? ''
  const paused = platform === 'PAUSED'
  const zone = zoneLabel()

  const allOpen = useRemote(token !== '' && !currentOnly ? (signal) => queryOrders(token, { status: 'open' }, signal) : null, [token, currentOnly])
  const lastActivity = useRef(data.activity)
  const reloadAll = allOpen.reload
  useEffect(() => {
    const changed = lastActivity.current !== data.activity
    lastActivity.current = data.activity
    if (changed && !currentOnly) reloadAll()
  }, [data.activity, currentOnly, reloadAll])
  const orderFeed = currentOnly ? data.openOrders : allOpen
  const reloadOrders = () => {
    data.openOrders.reload()
    if (!currentOnly) reloadAll()
  }
  const listedOpen = orderFeed.data ?? []
  const open = listedOpen.filter((order) => !terminalCancels.has(order.exchOrderId))
  const holding = (data.positions.data?.positions ?? []).filter((p) => (!currentOnly || p.symbol === sym.symbol) && p.net.value !== 0n)
  const positionsState: DataState = data.positions.state
  // 重拉失败时留着最后一份已知的委托，并说出来（带重试）。
  const refreshFailed = orderFeed.data !== null && orderFeed.state.kind === 'error'
  const ordersState: DataState = refreshFailed ? READY : orderFeed.state
  const ordersTruncated = listedOpen.length >= PAGE_LIMIT
  const listBehind = open.length < listedOpen.length
  const cancelAllBlocked = pendingIds.size > 0 || unconfirmedCancels.size > 0 || listBehind

  const [checkCancel, checkingCancel] = useAsyncAction(async (id: bigint) => {
    let status: OrderStatus | null = null
    try {
      const order = await lookupOrderById(token, id)
      if (order.exchOrderId === id && order.symbol === unconfirmedCancels.get(id) && !isOpen(order.status)) status = order.status
    } catch {
      // 读失败或暂不可见时，仍保留原委托的待确认记录。
    }
    if (!alive.current) return
    setCheckedCancel({ id, status })
    if (status === null) return
    setTerminalCancels((ids) => new Set(ids).add(id))
    setUnconfirmedCancels((ids) => { const remaining = new Map(ids); remaining.delete(id); return remaining })
    reloadOrders()
  })

  // ---- 撤单 ----
  const cancelOne = async (o: OrderView) => {
    const id = o.exchOrderId.toString()
    // 同步置位：点击后同一轮渲染按钮就进入等待态，且不会再发第二次
    setPendingIds((s) => new Set(s).add(id))
    try {
      await cancelOrder(token, o.exchOrderId)
      if (!alive.current) return
      setUnconfirmedCancels((ids) => new Map(ids).set(o.exchOrderId, o.symbol))
      toast({ kind: 'cancel', title: t('feedback.cancelAccepted'), description: t('feedback.cancelAcceptedDetail', { id }) })
    } catch (e) {
      if (!alive.current) return
      if (!(e instanceof Refused) && (codeOf(e) === CODE.degraded || hasUnknownWriteOutcome(e))) {
        setUnconfirmedCancels((ids) => new Map(ids).set(o.exchOrderId, o.symbol))
        toast({ kind: 'info', title: t('feedback.cancelPending', { id }), description: t('feedback.cancelCheck') })
      } else {
        toast({ kind: 'error', title: t('feedback.cancelFailed', { id }), description: describeError(e).message })
      }
    } finally {
      if (alive.current) {
        setPendingIds((s) => { const n = new Set(s); n.delete(id); return n })
        reloadOrders()
        data.orderQuota.reload()
      }
    }
  }
  const [runCancelAll, cancellingAll] = useAsyncAction(async () => {
    if (cancelAllBlocked) return
    try {
      const r = await cancelAllOrders(token, sym.symbol)
      if (!alive.current) return
      const unknown = BigInt(r.unconfirmed.length)
      const failed = r.failed - unknown
      if (r.accepted > 0n || r.failed === 0n) toast({ kind: 'cancel', title: t('feedback.cancelAllAccepted', { n: r.accepted.toString() }) })
      if (failed > 0n) {
        const detail = r.firstErrorCode === null || (unknown > 0n && r.firstErrorCode === CODE.degraded)
          ? tcErr('generic') : copyForCode(r.firstErrorCode) ?? tcErr('generic')
        toast({ kind: 'error', title: t('feedback.cancelAllPartial', { n: failed.toString() }), description: detail })
      }
      if (unknown > 0n) {
        setUnconfirmedCancels((ids) => new Map([...ids, ...r.unconfirmed.map((id) => [id, sym.symbol] as const)]))
        toast({ kind: 'info', title: t('feedback.cancelAllPending', { n: unknown.toString() }), description: t('feedback.cancelCheck') })
      } else if (r.more) {
        toast({ kind: 'info', title: t('feedback.cancelAllMore') })
      }
    } catch (e) {
      if (!alive.current) return
      if (!(e instanceof Refused) && (codeOf(e) === CODE.degraded || hasUnknownWriteOutcome(e))) {
        toast({ kind: 'info', title: t('feedback.cancelAllUnconfirmed'), description: t('feedback.cancelCheck') })
      } else {
        toast({ kind: 'error', title: t('feedback.cancelAllFailed'), description: describeError(e).message })
      }
    } finally {
      if (alive.current) {
        setConfirmAll(false)
        reloadOrders()
        data.orderQuota.reload()
      }
    }
  })

  const [positionAction, setPositionAction] = useState<{ position: Position; reverse: boolean } | null>(null)
  const marginTarget = marginFor === null ? undefined : symbolOf(marginFor.symbol)
  const actionTarget = positionAction === null ? undefined : symbolOf(positionAction.position.symbol)
  const actionRequest = useRef<AbortController | null>(null)
  useLayoutEffect(() => () => actionRequest.current?.abort(), [token, sym.symbol])
  const canPositionAction = (target: SymbolInfo, reverse: boolean) =>
    token !== '' && !paused && (rust ? !reverse : !commandOff) && conn !== 'reconnecting' &&
    (rust || target.symbol !== sym.symbol || (data.riskParams.state.kind === 'ready' && acct.risk?.marketOrder?.qtyStep.scale === target.qtyScale)) &&
    (target.tradingState === 'TRADING' || (!reverse && target.tradingState === 'CLOSE_ONLY'))
  const activeAction = useRef<(accountToken: string, chartSymbol: string, targetSymbol: string, reverse: boolean) => boolean>(() => false)
  activeAction.current = (accountToken, chartSymbol, targetSymbol, reverse) => {
    const target = symbolOf(targetSymbol)
    return token === accountToken && sym.symbol === chartSymbol && target !== undefined && canPositionAction(target, reverse)
  }
  const [submitPosition, positionBusy] = useAsyncAction(async () => {
    const view = data.positions.data
    if (!positionAction || !actionTarget || !view) return
    if (!canPositionAction(actionTarget, positionAction.reverse)) {
      toast({ kind: 'info', title: t('positions.unavailable') })
      setPositionAction(null)
      return
    }
    const { position, reverse } = positionAction
    const controller = new AbortController()
    actionRequest.current = controller
    try {
      const result = await runPositionAction({
        token, sym: actionTarget, position, view, reverse, signal: controller.signal,
        marketRules: actionTarget.symbol === sym.symbol ? acct.risk?.marketOrder : undefined,
        allowed: () => alive.current && activeAction.current(token, sym.symbol, actionTarget.symbol, reverse),
      })
      if (!alive.current || controller.signal.aborted) return
      switch (result.kind) {
        case 'accepted':
        case 'reversed':
          toast({ kind: 'success', title: t(`positions.${result.kind}`), description: t('feedback.acceptedDetail', { id: result.id }) })
          break
        case 'closeRejected':
        case 'openRejected':
          data.reportRejection(result.clientId)
          toast({ kind: 'error', title: t(`positions.${result.kind}`), description: describeError(result.error).message })
          break
        case 'closeIncomplete':
        case 'openIncomplete':
          toast({ kind: 'error', title: t(`positions.${result.kind}`), description: t('positions.fillResult', {
            id: result.order.exchOrderId.toString(), qty: formatFixed(result.order.filledQty, actionTarget.qtyScale),
            reason: copyForCode(result.order.errCode) ?? t(`status.${result.order.status}`),
          }) })
          break
        case 'closeUnknown':
        case 'openUnknown':
          toast({ kind: 'info', title: t(`positions.${result.kind}`), description: t('positions.checkOrder', { id: result.id }) })
          break
        default:
          toast({ kind: 'info', title: t(`positions.${result.kind}`) })
      }
    } finally {
      actionRequest.current = null
      if (alive.current && !controller.signal.aborted) {
        setPositionAction(null)
        data.positions.reload()
        data.balance.reload()
        data.orderQuota.reload()
        reloadOrders()
      }
    }
  })

  // ---- 列 ----
  const timeHeader = `${t('col.time')} (${zone})`
  const cancelCol: Column<OrderView> = {
    key: 'actions',
    header: <span className="sr-only">{t('col.actions')}</span>,
    align: 'right',
    render: (o) => isOpen(o.status) && (
      <Button size="sm" variant="ghost" disabled={paused || cancellingAll || unconfirmedCancels.has(o.exchOrderId)} loading={pendingIds.has(o.exchOrderId.toString())} onClick={() => void cancelOne(o)}>
        {t('orders.cancel')}
      </Button>
    ),
  }
  const px = (v: bigint, code: string) => { const scale = symbolOf(code)?.priceScale; return scale === undefined ? tc('state.dash') : formatFixed(v, scale) }
  const qx = (v: bigint, code: string) => { const scale = symbolOf(code)?.qtyScale; return scale === undefined ? tc('state.dash') : formatFixed(v, scale) }
  const contractCols = currentOnly ? [] : [{ key: 'symbol', header: t('col.symbol'), render: (row: { symbol: string }) => row.symbol }]
  const orderCols: Column<OrderView>[] = [
    ...contractCols,
    { key: 'time', header: timeHeader, align: 'left', render: (o) => o.tsNs===0n ? "—" : <LocalTime ms tsNs={o.tsNs} /> },
    { key: 'side', header: t('col.side'), render: (o) => <SideTag side={o.side} /> },
    { key: 'price', header: t('col.price'), numeric: true, render: (o) => o.type === 'ORDER_TYPE_MARKET' ? t('form.market') : px(o.price, o.symbol) },
    { key: 'qty', header: t('col.qty'), numeric: true, render: (o) => qx(o.qty, o.symbol) },
    { key: 'filled', header: t('col.filled'), numeric: true, render: (o) => qx(o.filledQty, o.symbol) },
    { key: 'tif', header: t('col.tif'), render: (o) => (o.tif === null ? tc('state.dash') : t(`tifShort.${o.tif}`)) },
    { key: 'status', header: t('col.status'), render: (o) => <StatusTag status={o.status} /> },
  ]
  const openCols = [...orderCols, cancelCol]
  const historyCols: Column<OrderView>[] = [
    // 历史里要有委托号：对账、报问题都靠它
    { key: 'id', header: t('col.orderId'), numeric: true, align: 'left', render: (o) => (o.exchOrderId === 0n ? tc('state.dash') : o.exchOrderId.toString()) },
    ...orderCols.slice(0, -1),
    { key: 'status', header: t('col.status'), render: (o) => <StatusTag status={o.status} /> },
    {
      key: 'reason',
      header: t('col.reason'),
      render: (o) => (o.errCode === 0 ? tc('state.dash') : copyForCode(o.errCode) ?? tcErr('generic')),
    },
  ]
  const fillCols: Column<Fill>[] = [
    ...contractCols,
    { key: 'time', header: timeHeader, align: 'left', render: (f) => <LocalTime ms tsNs={f.tsNs} /> },
    { key: 'side', header: t('col.side'), render: (f) => <SideTag side={f.side} /> },
    { key: 'price', header: t('col.price'), numeric: true, render: (f) => px(f.price, f.symbol) },
    { key: 'qty', header: t('col.qty'), numeric: true, render: (f) => qx(f.qty, f.symbol) },
    { key: 'role', header: t('col.role'), render: (f) => t(`role.${f.role}`) },
    { key: 'order', header: t('col.orderId'), numeric: true, align: 'left', render: (f) => f.exchOrderId.toString() },
  ]
  const positionMoney = (p: Position, amount: NonNullable<Position['markUpl']>) =>
    p.symbol === sym.symbol ? acct.money(amount) : moneyOf(data.riskParams.data?.items.find((item) => item.asset === p.settleAsset)?.assetScale ?? amount.scale)(amount)
  const positionCols: Column<Position>[] = [
    ...contractCols,
    {
      key: 'size',
      header: t('col.size'),
      numeric: true,
      render: (p) => (
        <span className="trade-size">
          <Tag tone={p.net.value > 0n ? 'buy' : 'sell'}>{p.net.value > 0n ? t('positions.long') : t('positions.short')}</Tag>
          {formatFixed(p.net.value < 0n ? -p.net.value : p.net.value, p.net.scale)}
        </span>
      ),
    },
    { key: 'entry', header: t('col.entry'), numeric: true, render: (p) => <Num value={p.entryPrice === null ? null : formatFixed(p.entryPrice.value, p.entryPrice.scale)} /> },
    { key: 'mark', header: t('col.mark'), numeric: true, render: (p) => <Num value={p.mark === null ? null : formatFixed(p.mark.value, p.mark.scale)} /> },
    {
      key: 'upl',
      header: t('col.upl'),
      numeric: true,
      render: (p) => <Num signed value={p.markUpl === null ? null : positionMoney(p, p.markUpl)} />,
    },
    { key: 'liq', header: t('col.liq'), numeric: true, render: (p) => <Num value={p.liquidationPrice === null ? null : formatFixed(p.liquidationPrice.value, p.liquidationPrice.scale)} /> },
    {
      key: 'margin',
      header: t('col.margin'),
      numeric: true,
      render: (p) => {
        const m = p.mode === 'isolated' ? p.isolatedMargin : p.initial
        return <Num value={m === null ? null : positionMoney(p, m)} />
      },
    },
    { key: 'mode', header: t('col.mode'), align: 'left', render: (p) => `${p.mode === 'unknown' ? '—' : p.mode === 'isolated' ? t('mode.isolated') : t('mode.cross')} ${p.leverage}x` },
    {
      key: 'actions',
      header: <span className="sr-only">{t('col.actions')}</span>,
      align: 'right',
      render: (p) => {
        const target = symbolOf(p.symbol)
        if (!target) return null
        const inactive = (rust && p.mode !== 'cross' && p.mode !== 'isolated') || positionBusy || positionsState.kind !== 'ready' || data.positions.data?.stale === true
        return (
          <span className="trade-actions">
            {p.mode === 'isolated' && <Button size="sm" variant="ghost" disabled={rust || paused || commandOff || positionBusy} onClick={() => setMarginFor(p)}>{t('positions.margin')}</Button>}
            <Button size="sm" variant="ghost" disabled={inactive || !canPositionAction(target, false)} onClick={() => setPositionAction({ position: p, reverse: false })}>{t('positions.close')}</Button>
            <Button size="sm" variant="ghost" disabled={inactive || !canPositionAction(target, true)} onClick={() => setPositionAction({ position: p, reverse: true })}>{t('positions.reverse')}</Button>
          </span>
        )
      },
    },
  ]

  return (
    <section className="trade-sheet" aria-label={t('sheet.title')} data-testid="bottom-panel">
      {rust&&tab==='positions'&&<p className="trade-hint">{t('closeUnavailable')}</p>}
      <Tabs<TabId>
        label={t('sheet.title')}
        value={tab}
        onChange={setTab}
        items={[
          { value: 'positions', label: t('tab.positions'), badge: positionsState.kind === 'ready' ? String(holding.length) : undefined },
          { value: 'orders', label: t('tab.orders'), badge: ordersState.kind === 'ready' ? (ordersTruncated ? `${open.length}+` : String(open.length)) : undefined },
          { value: 'history', label: t('tab.history') },
          { value: 'fills', label: t('tab.fills') },
          { value: 'position-history', label: ta('analytics.positions') },
        ]}
        extra={(
          <div className="trade-extra">
            <Checkbox label={t('sheet.currentOnly')} checked={currentOnly} onChange={setCurrentOnly} />
            {tab === 'orders' && (
              <>
                {/* 列表是分页的：一页满了就说出来，否则徽标上的数字看起来像总数 */}
                {ordersTruncated && <span className="trade-note">{t('orders.pageNote', { n: String(PAGE_LIMIT) })}</span>}
                {refreshFailed && (
                  <span className="trade-note trade-note-warn" role="status">
                    {t('orders.refreshFailed')}
                    <Button size="sm" variant="ghost" onClick={reloadOrders}>{tc('action.retry')}</Button>
                  </span>
                )}
                {listBehind && !refreshFailed && (
                  <span className="trade-note trade-note-warn" role="status">
                    {t('feedback.cancelListBehind')}
                    <Button size="sm" variant="ghost" onClick={reloadOrders}>{tc('action.retry')}</Button>
                  </span>
                )}
                {currentOnly && <Button size="sm" variant="danger" disabled={open.length === 0 || paused || cancelAllBlocked} onClick={() => setConfirmAll(true)}>{t('orders.cancelAll')}</Button>}
              </>
            )}
            {tab === 'positions' && <span className="trade-note">{t('positions.markNote')}</span>}
          </div>
        )}
      />
      <div className="trade-sheet-body">
        {tab === 'positions' && (
          <Table label={t('tab.positions')} columns={positionCols} rows={holding} rowKey={(p) => `${p.symbol}-${p.mode}`} state={positionsState} emptyMessage={currentOnly ? t('positions.empty', { symbol: sym.symbol }) : t('positions.emptyAll')} />
        )}
        {tab === 'orders' && (
          <>
            {unconfirmedCancels.size > 0 && (
              <ul className="trade-cards" aria-label={t('feedback.cancelPendingList')}>
                {[...unconfirmedCancels.keys()].map((id) => (
                  <li className="trade-note trade-note-foot" key={id.toString()}>
                    <span>{t('feedback.cancelPending', { id: id.toString() })}</span>{' '}
                    <Button size="sm" variant="ghost" disabled={checkingCancel} onClick={() => void checkCancel(id)}>{t('feedback.cancelLookup', { id: id.toString() })}</Button>
                  </li>
                ))}
              </ul>
            )}
            {checkedCancel !== null && (
              <p role="status" className="trade-note trade-note-foot">{checkedCancel.status === null
                ? t('feedback.cancelLookupPending', { id: checkedCancel.id.toString() })
                : t('feedback.cancelLookupTerminal', { id: checkedCancel.id.toString(), status: t(`status.${checkedCancel.status}`) })}</p>
            )}
            <Table label={t('tab.orders')} columns={openCols} rows={open} rowKey={(o) => o.exchOrderId.toString()} state={ordersState} emptyMessage={currentOnly ? t('orders.empty', { symbol: sym.symbol }) : t('orders.emptyAll')} />
          </>
        )}
        {tab === 'history' && <HistoryTab key={JSON.stringify([token, filterSymbol])} symbol={filterSymbol} token={token} columns={historyCols} />}
        {tab === 'fills' && <FillsTab key={JSON.stringify([token, filterSymbol])} symbol={filterSymbol} token={token} columns={fillCols} />}
        {tab === 'position-history' && <PositionHistoryPanel token={token} symbol={filterSymbol} currentSymbol={sym.symbol} />}
      </div>
      <ConfirmDialog
        open={confirmAll}
        onOpenChange={(o) => { if (!cancellingAll) setConfirmAll(o) }}
        title={t('orders.cancelAllTitle', { symbol: sym.symbol })}
        confirmLabel={t('orders.cancelAllConfirm')}
        danger
        pending={cancellingAll}
        onConfirm={() => void runCancelAll()}
      >
        <p>{t(ordersTruncated ? 'orders.cancelAllBodyAtLeast' : 'orders.cancelAllBody', { n: String(open.length), symbol: sym.symbol })}</p>
      </ConfirmDialog>
      {positionAction !== null && actionTarget !== undefined && (
        <ConfirmDialog
          open
          onOpenChange={(open) => { if (!open && !positionBusy) setPositionAction(null) }}
          title={t(positionAction.reverse ? 'positions.reverse' : 'positions.close')}
          confirmLabel={t(positionAction.reverse ? 'positions.reverse' : 'positions.close')}
          pending={positionBusy}
          danger
          onConfirm={() => void submitPosition()}
        >
          {rust && <p>{t(positionAction.position.mode === 'isolated' ? 'mode.isolated' : 'mode.cross')}</p>}
          <p>{t('positions.actionSize', {
            symbol: positionAction.position.symbol,
            side: t(positionAction.position.net.value > 0n ? 'positions.long' : 'positions.short'),
            qty: formatFixed(positionAction.position.net.value < 0n ? -positionAction.position.net.value : positionAction.position.net.value, positionAction.position.net.scale),
          })}</p>
          <p>{t(positionAction.reverse ? 'positions.reverseHelp' : 'positions.closeHelp')}</p>
        </ConfirmDialog>
      )}
      {marginFor !== null && marginTarget !== undefined && (
        <IsolatedMarginDialog
          sym={marginTarget}
          position={marginFor}
          acct={{ ...acct, asset: marginFor.settleAsset, riskRow: data.balance.data?.risk.find((r) => r.asset === marginFor.settleAsset) ?? null }}
          liquidating={data.balance.data?.liquidating === true}
          token={data.token}
          onClose={() => setMarginFor(null)}
          onChanged={() => { data.positions.reload(); data.balance.reload() }}
        />
      )}
    </section>
  )
}

function HistoryTab({ symbol, token, columns }: { symbol: string | undefined; token: string; columns: readonly Column<OrderView>[] }) {
  const { t } = useTranslation('trade')
  const { activity, latestRejection } = useTradeData()
  const pages = useCursorPages<OrderView, string>(
    (cursor, signal) => queryClosedOrdersPage(token, symbol, HISTORY_PAGE, cursor, signal),
    [token, symbol],
    { resetOnError: (error) => codeOf(error) === CURSOR_INVALID },
  )
  const { page, reload, rows, state } = pages
  const seen = useRef({ activity, latestRejection })
  useEffect(() => {
    const changed = seen.current.activity !== activity || seen.current.latestRejection !== latestRejection
    seen.current = { activity, latestRejection }
    // 实时通知只刷新同一个首页，不清数据，也不把正在浏览的旧页拉回首页。
    if (changed && page === 1) reload()
  }, [activity, latestRejection, page, reload])

  useEffect(() => {
    if (page !== 1 || state.kind === 'loading' || latestRejection === null) return
    if (rows.some((order) => order.clientOrderId === latestRejection.clientOrderId && order.status === 'ORDER_STATUS_REJECTED')) return
    // 下单应答可能早于订单投影。只在历史首页短暂重查，等权威历史返回这一笔。
    if (Date.now() + REJECTION_REFRESH_MS > latestRejection.observedAt + REJECTION_REFRESH_WINDOW_MS) return
    const timer = setTimeout(reload, REJECTION_REFRESH_MS)
    return () => clearTimeout(timer)
  }, [latestRejection, page, reload, rows, state])
  return (
    <>
      <Table label={t('tab.history')} columns={columns} rows={pages.rows} rowKey={(o) => `${o.exchOrderId}-${o.tsNs}-${o.clientOrderId}`} state={pages.state} emptyMessage={symbol === undefined ? t('history.emptyAll') : t('history.empty', { symbol })} />
      {(pages.hasPrev || pages.hasNext) && (
        <div className="trade-pager"><Pagination page={pages.page} hasPrev={pages.hasPrev} hasNext={pages.hasNext} onPrev={pages.prev} onNext={pages.next} /></div>
      )}
    </>
  )
}

function FillsTab({ symbol, token, columns }: { symbol: string | undefined; token: string; columns: readonly Column<Fill>[] }) {
  const { t } = useTranslation('trade')
  const { activity } = useTradeData()
  const fills = useRemote((signal) => queryFills(token, { symbol, limit: FILLS_LIMIT }, signal), [token, symbol, activity])
  // 接口页内升序：最新的在前
  const rows = [...(fills.data ?? [])].reverse()
  return (
    <>
      <Table label={t('tab.fills')} columns={columns} rows={rows} rowKey={(f) => `${f.tradeId}-${f.exchOrderId}`} state={fills.state} emptyMessage={symbol === undefined ? t('fills.emptyAll') : t('fills.empty', { symbol })} />
      {rows.length >= FILLS_LIMIT && <p className="trade-note trade-note-foot">{t('fills.pageNote', { n: String(FILLS_LIMIT) })}</p>}
    </>
  )
}
