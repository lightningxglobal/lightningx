// /history/orders：历史委托。筛选（合约、状态、时间范围）在服务端做，游标翻页；导出当前已载入的一页。
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { listOrderHistory, type HistoryOrder, type TimeRange } from '../../api/history'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { Button, DataTablePage, LocalTime, Notice, Num, Select, Tag, type Tone } from '../../shared/ui'
import { dateFromNs, zoneLabel } from '../../shared/format/time'
import type { CsvColumn } from './csv'
import { amount, plain } from './format'
import { EmptyText, ExportButton, HistoryFoot, RangeSelect, RecordList, SymbolSelect, useHistoryPages, useRequestMeta } from './HistoryParts'
import type { RecordColumn } from './HistoryParts'

const STATUS_FILTERS = ['all', 'open', 'closed', 'ORDER_STATUS_FILLED', 'ORDER_STATUS_CANCELED', 'ORDER_STATUS_REJECTED'] as const
const STATUS_TONE: Record<string, Tone> = {
  ORDER_STATUS_NEW: 'accent',
  ORDER_STATUS_ACCEPTED: 'accent',
  ORDER_STATUS_PARTIALLY_FILLED: 'warn',
  ORDER_STATUS_FILLED: 'neutral',
  ORDER_STATUS_CANCELED: 'neutral',
  ORDER_STATUS_REJECTED: 'danger',
}

export function HistoryOrdersPage() {
  const { t } = useTranslation('assets')
  usePageTitle(t('title.orders'))
  const token = useCurrentAccount()?.token ?? null
  const [symbol, setSymbol] = useState('all')
  const [status, setStatus] = useState('all')
  const [range, setRange] = useState<TimeRange>('30d')
  const { meta, begin, settle } = useRequestMeta<{ blocked: boolean }>()
  const pages = useHistoryPages<HistoryOrder>(
    token === null ? null : async (cursor) => {
      const id = begin()
      const p = await listOrderHistory(token, { symbol, status, range }, cursor)
      settle(id, { blocked: p.blocked })
      return p
    },
    [token, symbol, status, range],
  )
  const filtered = symbol !== 'all' || status !== 'all' || range !== 'all'
  const reset = () => { setSymbol('all'); setStatus('all'); setRange('all') }

  const statusText = (o: HistoryOrder) => t(`orders.status.${o.status}`)
  const statusTag = (o: HistoryOrder) => (
    <Tag tone={STATUS_TONE[o.status] ?? 'neutral'}>
      {statusText(o)}
      {o.errCode !== 0 && ` · ${t('orders.rejected', { code: String(o.errCode) })}`}
    </Tag>
  )
  const sideTag = (o: HistoryOrder) => <Tag tone={o.side === 'SIDE_BUY' ? 'buy' : 'sell'}>{o.side === 'SIDE_BUY' ? t('common.side.buy') : t('common.side.sell')}</Tag>
  const feeText = (o: HistoryOrder) => (o.fee === null ? null : `${amount(o.fee)} ${o.feeAsset ?? ''}`.trim())
  const symbolText = (o: HistoryOrder) => o.symbol.replace('_', '/')
  const orderPrice = (o: HistoryOrder) => o.type === 'ORDER_TYPE_MARKET' ? t('orders.type.ORDER_TYPE_MARKET') : plain(o.price)

  // 列优先级（minWidth：容器至少多宽才显示）：先保时间、合约、方向、价格、数量、状态，再依次是手续费、已成交、均价、编号
  const columns: RecordColumn<HistoryOrder>[] = [
    { key: 'time', header: `${t('orders.cols.time')} (${zoneLabel()})`, align: 'left', render: (o) => <LocalTime tsNs={o.tsNs} /> },
    { key: 'symbol', header: t('orders.cols.symbol'), render: (o) => symbolText(o) },
    { key: 'side', header: t('orders.cols.side'), render: (o) => <span title={`${t(`orders.type.${o.type}`)} · ${t(`orders.tif.${o.tif}`)}`}>{sideTag(o)}</span> },
    { key: 'price', header: t('orders.cols.price'), numeric: true, render: orderPrice },
    { key: 'qty', header: t('orders.cols.qty'), numeric: true, render: (o) => plain(o.qty) },
    { key: 'filled', minWidth: 880, header: t('orders.cols.filled'), numeric: true, render: (o) => plain(o.filledQty) },
    { key: 'avg', minWidth: 990, header: t('orders.cols.avg'), numeric: true, render: (o) => <Num value={o.avgPrice === null ? null : plain(o.avgPrice)} /> },
    { key: 'fee', minWidth: 760, header: t('orders.cols.fee'), numeric: true, render: (o) => <span title={o.fee === null && o.filledQty.value > 0n ? t('orders.feePending') : undefined}><Num value={feeText(o)} /></span> },
    { key: 'status', header: t('orders.cols.status'), render: statusTag },
    { key: 'id', minWidth: 1070, header: t('orders.cols.id'), align: 'left', numeric: true, render: (o) => o.exchOrderId.toString() },
  ]

  const csv: CsvColumn<HistoryOrder>[] = [
    { header: 'order_id', value: (o) => o.exchOrderId.toString() },
    { header: 'client_order_id', value: (o) => o.clientOrderId, text: true },
    { header: 'time_utc', value: (o) => dateFromNs(o.tsNs).toISOString() },
    { header: 'symbol', value: (o) => o.symbol, text: true },
    { header: 'side', value: (o) => o.side },
    { header: 'type', value: (o) => o.type },
    { header: 'tif', value: (o) => o.tif },
    { header: 'price', value: (o) => plain(o.price) },
    { header: 'qty', value: (o) => plain(o.qty) },
    { header: 'filled_qty', value: (o) => plain(o.filledQty) },
    { header: 'avg_price', value: (o) => (o.avgPrice === null ? '' : plain(o.avgPrice)) },
    { header: 'fee', value: (o) => (o.fee === null ? '' : plain(o.fee)) },
    { header: 'fee_asset', value: (o) => o.feeAsset ?? '', text: true },
    { header: 'status', value: (o) => o.status },
    { header: 'err_code', value: (o) => o.errCode.toString() },
  ]

  return (
    <DataTablePage
      title={t('orders.heading')}
      description={t('orders.description')}
      actions={<ExportButton filename="order-history.csv" columns={csv} rows={pages.rows} />}
      notice={pages.state.kind === 'ready' && meta?.blocked === true ? <Notice kind="warn">{t('orders.blocked')}</Notice> : undefined}
      filters={(
        <>
          <SymbolSelect value={symbol} onChange={setSymbol} />
          <Select label={t('common.filterStatus')} value={status} onChange={setStatus} options={STATUS_FILTERS.map((s) => ({ value: s, label: t(`orders.status.${s}`) }))} />
          <RangeSelect value={range} onChange={setRange} />
          {filtered && <Button variant="ghost" onClick={reset}>{t('common.reset')}</Button>}
        </>
      )}
      table={(
        <div className="as-table" data-testid="history-page">
        <RecordList
          label={t('orders.table')}
          columns={columns}
          cardBelow={640}
          rows={pages.rows}
          rowKey={(o) => o.exchOrderId.toString() === '0' ? `${o.clientOrderId}-${o.tsNs.toString()}` : o.exchOrderId.toString()}
          state={pages.state}
          emptyMessage={<EmptyText filtered={filtered} empty={t('orders.empty')} onReset={reset} />}
          card={(o) => ({
            title: symbolText(o),
            badges: <>{sideTag(o)}{statusTag(o)}</>,
            time: <LocalTime tsNs={o.tsNs} />,
            fields: [
              { label: t('orders.cols.price'), value: orderPrice(o) },
              { label: t('orders.cols.qty'), value: plain(o.qty) },
              { label: t('orders.cols.filled'), value: plain(o.filledQty) },
              { label: t('orders.cols.avg'), value: <Num value={o.avgPrice === null ? null : plain(o.avgPrice)} /> },
              { label: t('orders.cols.fee'), value: <Num value={feeText(o)} /> },
              { label: t('orders.cols.type'), value: `${t(`orders.type.${o.type}`)} · ${t(`orders.tif.${o.tif}`)}` },
            ],
          })}
        />
        </div>
      )}
      pagination={<HistoryFoot page={pages.page} hasPrev={pages.hasPrev} hasNext={pages.hasNext} onPrev={pages.prev} onNext={pages.next} disabled={pages.state.kind === 'loading'} />}
    />
  )
}
