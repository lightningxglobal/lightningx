// 三个记录页共用的零件：筛选下拉、导出按钮、表格／卡片二选一的列表、页脚。
import { useLayoutEffect, useMemo, useRef, useState, type ReactNode, type RefObject } from 'react'
import { useTranslation } from 'react-i18next'
import { listSymbols } from '../../api/instruments'
import { HISTORY_PAGE, TIME_RANGES, type TimeRange } from '../../api/history'
import { useCursorPages, type CursorPages, type Page } from '../../app/data/useCursorPages'
import { useRemote } from '../../app/data/useRemote'
import type { Capability } from '../../shared/errors/capability'
import { codeOf } from '../../shared/errors/errors'
import { useBreakpoint } from '../../shared/hooks/useBreakpoint'
import { Button, DataTable, Pagination, Select, StateView, type Column, type DataState } from '../../shared/ui'
import { downloadCsv, toCsv, type CsvColumn } from './csv'
import './assets.css'

/** 游标已失效（6010：别处改了数据、游标过期）：回到第一页重来，三个记录页一致。 */
const CURSOR_INVALID = 6010

/** useCursorPages 加一条：非首页的请求得 6010 时，换一个 epoch 让它回到第一页（deps 变了它会重置）。 */
export function useHistoryPages<R>(fetchPage: ((cursor: string | null) => Promise<Page<R, string>>) | null, deps: readonly unknown[], options: { capability?: Capability } = {}): CursorPages<R> {
  const [epoch, setEpoch] = useState(0)
  return useCursorPages<R, string>(
    fetchPage === null ? null : async (cursor) => {
      try {
        return await fetchPage(cursor)
      } catch (e) {
        if (cursor !== null && codeOf(e) === CURSOR_INVALID) setEpoch((n) => n + 1)
        throw e
      }
    },
    [...deps, epoch],
    options,
  )
}

/**
 * 随每一页应答一起到的附加信息（账本的 complete、委托的 blocked）。按请求序号收：迟到的旧请求不能盖掉后发的新请求，
 * 否则「本时段账本有缺失」这类提示会被一个旧应答悄悄抹掉。
 */
export function useRequestMeta<M>(): { meta: M | null; begin: () => number; settle: (id: number, m: M) => void } {
  const [meta, setMeta] = useState<M | null>(null)
  const issued = useRef(0)
  const applied = useRef(0)
  return {
    meta,
    begin: () => {
      issued.current += 1
      return issued.current
    },
    settle: (id, m) => {
      if (id <= applied.current) return
      applied.current = id
      setMeta(m)
    },
  }
}

/** 时间范围下拉。 */
export function RangeSelect({ value, onChange }: { value: TimeRange; onChange: (v: TimeRange) => void }) {
  const { t } = useTranslation('assets')
  const options = TIME_RANGES.map((r) => ({ value: r, label: t(`common.range.${r}`) }))
  return <Select label={t('common.filterRange')} value={value} onChange={onChange} options={options} />
}

/** 合约下拉：合约表取不到时只剩「全部」，不挡住页面。 */
export function SymbolSelect({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  const { t } = useTranslation('assets')
  const symbols = useRemote(() => listSymbols(), [])
  const options = useMemo(() => [{ value: 'all', label: t('common.all') }, ...(symbols.data ?? []).map((s) => ({ value: s.symbol, label: s.symbol.replace('_', '/') }))], [symbols.data, t])
  return <Select label={t('common.filterSymbol')} value={value} onChange={onChange} options={options} />
}

/** 导出当前已载入的这一页。生成失败（浏览器不让下载）在按钮旁说一句，不抛出。 */
export function ExportButton<R>({ filename, columns, rows }: { filename: string; columns: readonly CsvColumn<R>[]; rows: readonly R[] }) {
  const { t } = useTranslation('assets')
  const [failed, setFailed] = useState(false)
  const run = () => {
    try {
      downloadCsv(filename, toCsv(columns, rows))
      setFailed(false)
    } catch {
      setFailed(true)
    }
  }
  return (
    <>
      <Button onClick={run} disabled={rows.length === 0} title={t('common.exportHint')}>{t('common.export')}</Button>
      {failed && <span role="alert" className="as-inline-error">{t('common.exportFailed')}</span>}
    </>
  )
}

export interface CardSpec {
  /** 卡片标题（合约、资产）。 */
  title: ReactNode
  /** 标题右侧的标签。 */
  badges?: ReactNode
  time?: ReactNode
  fields: readonly { label: string; value: ReactNode }[]
}

/** 列优先级：minWidth 是「容器至少多宽才显示这一列」，不给就一直显示（核心列）。 */
export type RecordColumn<R> = Column<R> & { minWidth?: number }

/** 宽度的滞后：与已采用的宽度相差不到这么多的变化忽略。滚动条出现或消失会让容器宽度变十几像素，而卡片与表格的高度又决定有没有滚动条——不加滞后会来回切换。 */
export const WIDTH_HYSTERESIS = 16

/** 采用哪个宽度：第一次量到的直接用；之后相差不足 WIDTH_HYSTERESIS 的变化保持原值；量不到（0）是 null。 */
export function acceptWidth(prev: number | null, next: number): number | null {
  if (!(next > 0)) return null
  const w = Math.round(next)
  return prev !== null && Math.abs(prev - w) < WIDTH_HYSTERESIS ? prev : w
}

/** 量一个元素自己的宽度（不是视口）：分区导航占掉的宽度、页边距都已经算在里面。量不到（没有布局的测试环境）是 null。 */
function useElementWidth<E extends HTMLElement>(): [RefObject<E | null>, number | null] {
  const ref = useRef<E | null>(null)
  const [width, setWidth] = useState<number | null>(null)
  useLayoutEffect(() => {
    const el = ref.current
    if (el === null) return
    const read = (w: number) => setWidth((prev) => acceptWidth(prev, w))
    read(el.getBoundingClientRect().width)
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver((entries) => {
      const first = entries[0]
      if (first !== undefined) read(first.contentRect.width)
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [])
  return [ref, width]
}

/**
 * 桌面是数据表格，手机（<768）是卡片列表：同一份数据、同一套状态。
 * 中间宽度（分区导航占了一块、平板）按容器实际宽度取舍：宽度不够时先按列优先级藏次要列，再窄到 cardBelow 以下改成卡片——不出现被裁到看不见的列。
 */
export function RecordList<R>({ label, columns, rows, rowKey, state, emptyMessage, card, cardBelow = 560 }: {
  label: string
  columns: readonly RecordColumn<R>[]
  rows: readonly R[]
  rowKey: (row: R) => string
  state: DataState
  emptyMessage: ReactNode
  card: (row: R) => CardSpec
  /** 容器窄于它就用卡片。 */
  cardBelow?: number
}) {
  const [ref, width] = useElementWidth<HTMLDivElement>()
  const cards = useBreakpoint() === 'narrow' || (width !== null && width < cardBelow)
  return (
    <div ref={ref} className="as-measure">
      {cards ? <Cards label={label} rows={rows} rowKey={rowKey} state={state} emptyMessage={emptyMessage} card={card} /> : (
        <DataTable label={label} columns={columns.filter((c) => c.minWidth === undefined || width === null || width >= c.minWidth)} rows={rows} rowKey={rowKey} state={state} emptyMessage={emptyMessage} />
      )}
    </div>
  )
}

function Cards<R>({ label, rows, rowKey, state, emptyMessage, card }: { label: string; rows: readonly R[]; rowKey: (row: R) => string; state: DataState; emptyMessage: ReactNode; card: (row: R) => CardSpec }) {
  const shown: DataState = state.kind === 'ready' && rows.length === 0 ? { kind: 'empty', message: emptyMessage } : state
  return (
    <StateView state={shown}>
      <ul className="as-cards" aria-label={label}>
        {rows.map((r) => {
          const c = card(r)
          return (
            <li key={rowKey(r)} className="as-card">
              <div className="as-card-head">
                <strong>{c.title}</strong>
                {c.badges}
                {c.time !== undefined && <span className="as-card-time muted">{c.time}</span>}
              </div>
              <dl className="as-card-grid">
                {c.fields.map((f) => (
                  <div key={f.label}>
                    <dt className="muted">{f.label}</dt>
                    <dd className="num">{f.value}</dd>
                  </div>
                ))}
              </dl>
            </li>
          )
        })}
      </ul>
    </StateView>
  )
}

/** 表格下面一行：每页多少条的说明，加上游标翻页。 */
export function HistoryFoot({ page, hasPrev, hasNext, onPrev, onNext, disabled }: { page: number; hasPrev: boolean; hasNext: boolean; onPrev: () => void; onNext: () => void; disabled: boolean }) {
  const { t } = useTranslation('assets')
  return (
    <div className="as-foot">
      <span className="muted">{t('common.pageSize', { n: String(HISTORY_PAGE) })}</span>
      <Pagination page={page} hasPrev={hasPrev} hasNext={hasNext} onPrev={onPrev} onNext={onNext} disabled={disabled} />
    </div>
  )
}

/** 空结果的文字：有筛选条件时说「没有符合的」并给重设，否则是这页自己的空文案。 */
export function EmptyText({ filtered, empty, onReset }: { filtered: boolean; empty: string; onReset: () => void }) {
  const { t } = useTranslation('assets')
  if (!filtered) return <>{empty}</>
  return (
    <>
      {t('common.noMatch')}
      <Button size="sm" variant="ghost" onClick={onReset}>{t('common.reset')}</Button>
    </>
  )
}
