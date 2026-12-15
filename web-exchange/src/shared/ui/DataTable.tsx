import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { IconButton } from './Button'
import { cx } from './cx'
import { READY, StateView, type DataState } from './states'

export interface Column<R> {
  key: string
  header: ReactNode
  /** 数字列：等宽数字、右对齐（6.5）。 */
  numeric?: boolean
  /** 不给时数字列右对齐、其余左对齐；编号这类不比较大小的数字可以显式左对齐。 */
  align?: 'left' | 'right'
  render: (row: R) => ReactNode
}

export interface DataTableProps<R> {
  /** 表格的读屏名称。 */
  label: string
  columns: readonly Column<R>[]
  rows: readonly R[]
  rowKey: (row: R) => string
  /** ready 以外的状态画在表头下面；rows 为空且 state 是 ready 时画空态。 */
  state?: DataState
  emptyMessage?: ReactNode
  className?: string
}

/** 数据表格：表头固定、行高固定、数字列右对齐，在自己的容器里滚动。 */
export function DataTable<R>({ label, columns, rows, rowKey, state = READY, emptyMessage, className }: DataTableProps<R>) {
  const shown: DataState = state.kind === 'ready' && rows.length === 0 ? { kind: 'empty', message: emptyMessage } : state
  const right = (c: Column<R>) => (c.align === undefined ? c.numeric === true : c.align === 'right')
  return (
    <div className={cx('ui-table-wrap', className)}>
      <table className="ui-table" aria-label={label}>
        <thead>
          <tr>
            {columns.map((c) => <th key={c.key} scope="col" className={cx(right(c) && 'r')}>{c.header}</th>)}
          </tr>
        </thead>
        {shown.kind === 'ready' && (
          <tbody>
            {rows.map((r) => (
              <tr key={rowKey(r)}>
                {columns.map((c) => <td key={c.key} className={cx(right(c) && 'r', c.numeric === true && 'num')}>{c.render(r)}</td>)}
              </tr>
            ))}
          </tbody>
        )}
      </table>
      {shown.kind !== 'ready' && <StateView state={shown}>{null}</StateView>}
    </div>
  )
}

export interface PaginationProps {
  /** 当前页，从 1 起。接口是游标翻页（before_id），所以不知道总页数。 */
  page: number
  hasPrev: boolean
  hasNext: boolean
  onPrev: () => void
  onNext: () => void
  disabled?: boolean
}

/** 分页：上一页、下一页与页码。 */
export function Pagination({ page, hasPrev, hasNext, onPrev, onNext, disabled = false }: PaginationProps) {
  const { t } = useTranslation()
  return (
    <nav className="ui-pagination" aria-label={t('pagination.label')}>
      <IconButton icon="chevronLeft" label={t('action.prevPage')} size="sm" disabled={disabled || !hasPrev} onClick={onPrev} />
      <span className="num" aria-current="page">{t('pagination.page', { page: String(page) })}</span>
      <IconButton icon="chevronRight" label={t('action.nextPage')} size="sm" disabled={disabled || !hasNext} onClick={onNext} />
    </nav>
  )
}
