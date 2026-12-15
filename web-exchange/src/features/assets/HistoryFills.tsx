// /history/fills：历史成交（本账户一方，含手续费）。合约与时间范围在服务端筛，方向只筛已取到的这一页（服务端没有这个参数）。
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { listFillHistory, type HistoryFill, type TimeRange } from '../../api/history'
import type { Side } from '../../api/types'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { dateFromNs, zoneLabel } from '../../shared/format/time'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { Button, DataTablePage, LocalTime, Notice, Num, Select, Tag } from '../../shared/ui'
import type { CsvColumn } from './csv'
import { amount, amountAt, notional, plain } from './format'
import { EmptyText, ExportButton, HistoryFoot, RangeSelect, RecordList, useHistoryPages, SymbolSelect } from './HistoryParts'
import type { RecordColumn } from './HistoryParts'

type SideFilter = 'all' | Side

export function HistoryFillsPage() {
  const { t } = useTranslation('assets')
  usePageTitle(t('title.fills'))
  const token = useCurrentAccount()?.token ?? null
  const [symbol, setSymbol] = useState('all')
  const [side, setSide] = useState<SideFilter>('all')
  const [range, setRange] = useState<TimeRange>('30d')
  const pages = useHistoryPages<HistoryFill>(token === null ? null : (cursor) => listFillHistory(token, { symbol, side, range }, cursor), [token, symbol, side, range])
  const filtered = symbol !== 'all' || side !== 'all' || range !== 'all'
  const reset = () => { setSymbol('all'); setSide('all'); setRange('all') }

  const sideTag = (f: HistoryFill) => <Tag tone={f.side === 'SIDE_BUY' ? 'buy' : 'sell'}>{f.side === 'SIDE_BUY' ? t('common.side.buy') : t('common.side.sell')}</Tag>
  const feeText = (f: HistoryFill) => (f.fee === null ? null : `${amount(f.fee)} ${f.feeAsset ?? ''}`.trim())
  const symbolText = (f: HistoryFill) => f.symbol.replace('_', '/')
  // 成交额按结算资产的精度显示（7.5）：手续费就是结算资产计的，用它的位数；手续费还没入账时不截断
  const valueText = (f: HistoryFill) => (f.fee === null ? amount(notional(f.price, f.qty)) : amountAt(notional(f.price, f.qty), f.fee.scale))

  // 列优先级：先保时间、合约、方向、价格、数量，再依次是手续费、成交额、角色、委托编号、成交编号
  const columns: RecordColumn<HistoryFill>[] = [
    { key: 'time', header: `${t('fills.cols.time')} (${zoneLabel()})`, align: 'left', render: (f) => <LocalTime tsNs={f.tsNs} /> },
    { key: 'symbol', header: t('fills.cols.symbol'), render: symbolText },
    { key: 'side', header: t('fills.cols.side'), render: sideTag },
    { key: 'price', header: t('fills.cols.price'), numeric: true, render: (f) => plain(f.price) },
    { key: 'qty', header: t('fills.cols.qty'), numeric: true, render: (f) => plain(f.qty) },
    { key: 'value', minWidth: 750, header: t('fills.cols.value'), numeric: true, render: (f) => valueText(f) },
    { key: 'fee', minWidth: 640, header: t('fills.cols.fee'), numeric: true, render: (f) => <Num value={feeText(f)} /> },
    { key: 'role', minWidth: 830, header: t('fills.cols.role'), render: (f) => t(`fills.role.${f.role}`) },
    { key: 'order', minWidth: 920, header: t('fills.cols.order'), align: 'left', numeric: true, render: (f) => f.exchOrderId.toString() },
    { key: 'id', minWidth: 1000, header: t('fills.cols.id'), align: 'left', numeric: true, render: (f) => f.tradeId.toString() },
  ]

  const csv: CsvColumn<HistoryFill>[] = [
    { header: 'trade_id', value: (f) => f.tradeId.toString() },
    { header: 'order_id', value: (f) => f.exchOrderId.toString() },
    { header: 'time_utc', value: (f) => dateFromNs(f.tsNs).toISOString() },
    { header: 'symbol', value: (f) => f.symbol, text: true },
    { header: 'side', value: (f) => f.side },
    { header: 'price', value: (f) => plain(f.price) },
    { header: 'qty', value: (f) => plain(f.qty) },
    { header: 'role', value: (f) => f.role },
    { header: 'fee', value: (f) => (f.fee === null ? '' : plain(f.fee)) },
    { header: 'fee_asset', value: (f) => f.feeAsset ?? '', text: true },
  ]

  return (
    <DataTablePage
      title={t('fills.heading')}
      description={t('fills.description')}
      actions={<ExportButton filename="trade-history.csv" columns={csv} rows={pages.rows} />}
      notice={side !== 'all' ? <Notice kind="info">{t('fills.sideNote')}</Notice> : undefined}
      filters={(
        <>
          <SymbolSelect value={symbol} onChange={setSymbol} />
          <Select
            label={t('common.filterSide')}
            value={side}
            onChange={setSide}
            options={[{ value: 'all', label: t('common.all') }, { value: 'SIDE_BUY', label: t('common.side.buy') }, { value: 'SIDE_SELL', label: t('common.side.sell') }]}
          />
          <RangeSelect value={range} onChange={setRange} />
          {filtered && <Button variant="ghost" onClick={reset}>{t('common.reset')}</Button>}
        </>
      )}
      table={(
        <div className="as-table" data-testid="history-page">
        <RecordList
          label={t('fills.table')}
          columns={columns}
          rows={pages.rows}
          rowKey={(f) => f.tradeId.toString()}
          state={pages.state}
          emptyMessage={<EmptyText filtered={filtered} empty={t('fills.empty')} onReset={reset} />}
          card={(f) => ({
            title: symbolText(f),
            badges: sideTag(f),
            time: <LocalTime tsNs={f.tsNs} />,
            fields: [
              { label: t('fills.cols.price'), value: plain(f.price) },
              { label: t('fills.cols.qty'), value: plain(f.qty) },
              { label: t('fills.cols.value'), value: valueText(f) },
              { label: t('fills.cols.fee'), value: <Num value={feeText(f)} /> },
              { label: t('fills.cols.role'), value: t(`fills.role.${f.role}`) },
              { label: t('fills.cols.order'), value: f.exchOrderId.toString() },
            ],
          })}
        />
        </div>
      )}
      pagination={<HistoryFoot page={pages.page} hasPrev={pages.hasPrev} hasNext={pages.hasNext} onPrev={pages.prev} onNext={pages.next} disabled={pages.state.kind === 'loading'} />}
    />
  )
}
