// /history/ledger：资金流水（账本）。资产与时间范围在服务端筛；类型接口没有筛选参数，只筛已取到的这一页（页面明说）。
// 资金费收付、划转就是这里的两种类型，不另开页面。
// complete: false 时必须提示「本时段账本有缺失」，并且不让人拿缺口前后的行去对余额（规划 5.3、接口说明）。
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { getBalance } from '../../api/accountRead'
import { LEDGER_TYPES, listLedger, type LedgerEntry, type TimeRange } from '../../api/history'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { useRemote } from '../../app/data/useRemote'
import { dateFromNs, zoneLabel } from '../../shared/format/time'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { Button, DataTablePage, LocalTime, Notice, Num, Select, Tag } from '../../shared/ui'
import type { CsvColumn } from './csv'
import { amount, plain } from './format'
import { EmptyText, ExportButton, HistoryFoot, RangeSelect, RecordList, useHistoryPages, useRequestMeta } from './HistoryParts'
import type { RecordColumn } from './HistoryParts'

const knownType = (type: string): (typeof LEDGER_TYPES)[number] => LEDGER_TYPES.find((x) => x === type) ?? 'other'

export function HistoryLedgerPage() {
  const { t } = useTranslation('assets')
  usePageTitle(t('title.ledger'))
  const token = useCurrentAccount()?.token ?? null
  const [asset, setAsset] = useState('all')
  const [type, setType] = useState('all')
  const [range, setRange] = useState<TimeRange>('30d')
  const { meta, begin, settle } = useRequestMeta<{ complete: boolean }>()
  // 资产下拉的来源：余额里有哪些资产。取不到（没开 accounts）就只剩「全部」，不挡页面
  const balance = useRemote(token === null ? null : () => getBalance(token), [token])
  const pages = useHistoryPages<LedgerEntry>(
    token === null ? null : async (cursor) => {
      const id = begin()
      const p = await listLedger(token, { asset, range }, cursor)
      settle(id, { complete: p.complete })
      return p
    },
    [token, asset, range],
    { capability: 'ledger' },
  )
  const rows = type === 'all' ? pages.rows : pages.rows.filter((r) => knownType(r.type) === type)
  const filtered = asset !== 'all' || type !== 'all' || range !== 'all'
  const reset = () => { setAsset('all'); setType('all'); setRange('all') }
  const incomplete = pages.state.kind === 'ready' && meta !== null && !meta.complete

  const typeTag = (r: LedgerEntry) => {
    const k = knownType(r.type)
    return <Tag tone={k === 'liquidation' || k === 'adl' ? 'danger' : k === 'funding' ? 'accent' : 'neutral'}>{t(`ledger.type.${k}`)}</Tag>
  }
  const change = (r: LedgerEntry) => <Num value={amount(r.amount)} direction={r.amount.value > 0n ? 'up' : r.amount.value < 0n ? 'down' : 'flat'} signed />
  const after = (r: LedgerEntry) => <Num value={r.balanceAfter === null ? null : amount(r.balanceAfter)} />
  const time = (r: LedgerEntry) => (r.tsNs === null ? <Num value={null} /> : <LocalTime tsNs={r.tsNs} />)

  const columns: RecordColumn<LedgerEntry>[] = [
    { key: 'time', header: `${t('ledger.cols.time')} (${zoneLabel()})`, align: 'left', render: time },
    { key: 'asset', header: t('ledger.cols.asset'), render: (r) => r.asset },
    { key: 'account', minWidth: 700, header: t('ledger.cols.account'), render: (r) => (r.account === 'trading' || r.account === 'funding' ? t(`ledger.account.${r.account}`) : r.account) },
    { key: 'type', header: t('ledger.cols.type'), render: typeTag },
    { key: 'amount', header: t('ledger.cols.amount'), numeric: true, render: change },
    { key: 'balance', header: t('ledger.cols.balance'), numeric: true, render: after },
  ]

  const csv: CsvColumn<LedgerEntry>[] = [
    { header: 'time_utc', value: (r) => (r.tsNs === null ? '' : dateFromNs(r.tsNs).toISOString()) },
    { header: 'incarnation', value: (r) => r.incarnation.toString() },
    { header: 'seq', value: (r) => r.seq.toString() },
    { header: 'idx', value: (r) => r.idx.toString() },
    { header: 'asset', value: (r) => r.asset, text: true },
    { header: 'account', value: (r) => r.account, text: true },
    { header: 'bucket', value: (r) => r.bucket, text: true },
    { header: 'type', value: (r) => r.type, text: true },
    { header: 'amount', value: (r) => plain(r.amount) },
    { header: 'balance_after', value: (r) => (r.balanceAfter === null ? '' : plain(r.balanceAfter)) },
  ]

  const assets = balance.data?.assets.map((a) => a.asset) ?? []
  const notes = [
    incomplete ? <Notice key="gap" kind="warn">{t('ledger.incomplete')}</Notice> : null,
    type !== 'all' ? <Notice key="type" kind="info">{type === 'funding' ? t('ledger.fundingNote') : t('ledger.typeNote')}</Notice> : null,
  ].filter((n) => n !== null)

  return (
    <DataTablePage
      title={t('ledger.heading')}
      description={t('ledger.description')}
      actions={<ExportButton filename="ledger.csv" columns={csv} rows={rows} />}
      notice={notes.length === 0 ? undefined : <div className="as-notes">{notes}</div>}
      filters={(
        <>
          <Select label={t('common.filterAsset')} value={asset} onChange={setAsset} options={[{ value: 'all', label: t('common.all') }, ...assets.map((a) => ({ value: a, label: a }))]} />
          <Select label={t('common.filterType')} value={type} onChange={setType} options={[{ value: 'all', label: t('ledger.type.all') }, ...LEDGER_TYPES.map((k) => ({ value: k, label: t(`ledger.type.${k}`) }))]} />
          <RangeSelect value={range} onChange={setRange} />
          {filtered && <Button variant="ghost" onClick={reset}>{t('common.reset')}</Button>}
        </>
      )}
      table={(
        <div className="as-table" data-testid="history-page">
        <RecordList
          label={t('ledger.table')}
          columns={columns}
          cardBelow={600}
          rows={rows}
          rowKey={(r) => `${r.incarnation.toString()}-${r.seq.toString()}-${r.idx.toString()}-${r.asset}-${r.bucket}`}
          state={pages.state}
          emptyMessage={<EmptyText filtered={filtered} empty={t('ledger.empty')} onReset={reset} />}
          card={(r) => ({
            title: r.asset,
            badges: typeTag(r),
            time: time(r),
            fields: [
              { label: t('ledger.cols.amount'), value: change(r) },
              { label: t('ledger.cols.balance'), value: after(r) },
              { label: t('ledger.cols.account'), value: r.account === 'trading' || r.account === 'funding' ? t(`ledger.account.${r.account}`) : r.account },
            ],
          })}
        />
        </div>
      )}
      pagination={<HistoryFoot page={pages.page} hasPrev={pages.hasPrev} hasNext={pages.hasNext} onPrev={pages.prev} onNext={pages.next} disabled={pages.state.kind === 'loading'} />}
    />
  )
}
