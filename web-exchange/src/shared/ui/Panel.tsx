import type { ReactNode } from 'react'
import { cx } from './cx'
import { READY, StateView, type DataState } from './states'

export interface PanelProps {
  /** 标题栏的标题；不给就没有标题栏（内容自带页签条时）。 */
  title?: ReactNode
  /** 标题栏右侧（说明、切换）。 */
  actions?: ReactNode
  /** 数据区状态：ready 以外由面板统一画（骨架屏、空、出错、不可信、未开启）。 */
  state?: DataState
  skeletonRows?: number
  /** 内容区不留内边距（表格、盘口自己贴边）。 */
  flush?: boolean
  className?: string
  children?: ReactNode
  'data-testid'?: string
}

/**
 * 交易页面板外壳（版式模板之一）：标题栏固定，内容在面板内部滚动——整页不滚（6.5），
 * 新数据到来时面板尺寸不变。
 */
export function Panel({ title, actions, state = READY, skeletonRows, flush = false, className, children, ...rest }: PanelProps) {
  return (
    <section className={cx('ui-panel', className)} data-testid={rest['data-testid']}>
      {(title !== undefined || actions !== undefined) && (
        <header className="ui-panel-head">
          {title !== undefined && <h2>{title}</h2>}
          {actions !== undefined && <div className="ui-panel-actions">{actions}</div>}
        </header>
      )}
      <div className={cx('ui-panel-body', flush && 'ui-panel-flush')}>
        <StateView state={state} {...(skeletonRows === undefined ? {} : { skeletonRows })}>{children}</StateView>
      </div>
    </section>
  )
}
