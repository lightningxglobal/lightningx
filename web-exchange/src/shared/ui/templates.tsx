// 常规密度页的版式模板（6.5）：内容区有最大宽度、表单单列、一屏一个主要任务。
// 功能包照模板拼页面，不自己发明版式。交易页面板外壳见 Panel，确认弹窗见 ConfirmDialog。
import type { FormEvent, ReactNode } from 'react'
import { cx } from './cx'

/** 页面骨架：标题、说明、右上角动作，内容区限宽居中。 */
export function PageLayout({ title, description, actions, narrow = false, children }: { title: ReactNode; description?: ReactNode; actions?: ReactNode; narrow?: boolean; children: ReactNode }) {
  return (
    <main className={cx('ui-page', narrow && 'ui-page-narrow')}>
      <header className="ui-page-head">
        <div>
          <h1>{title}</h1>
          {description !== undefined && <p className="muted">{description}</p>}
        </div>
        {actions !== undefined && <div className="ui-page-actions">{actions}</div>}
      </header>
      {children}
    </main>
  )
}

/** 数据表格页：筛选栏、表格、分页，三段固定顺序。 */
export function DataTablePage({ title, description, actions, filters, table, pagination, notice }: {
  title: ReactNode
  description?: ReactNode
  actions?: ReactNode
  /** 筛选栏（下拉、时间范围）。 */
  filters?: ReactNode
  /** 表格上方的提示条（如账本数据不完整）。 */
  notice?: ReactNode
  table: ReactNode
  pagination?: ReactNode
}) {
  return (
    <PageLayout title={title} description={description} actions={actions}>
      {notice}
      <div className="ui-card">
        {filters !== undefined && <div className="ui-filters">{filters}</div>}
        {table}
        {pagination !== undefined && <div className="ui-card-foot">{pagination}</div>}
      </div>
    </PageLayout>
  )
}

/** 表单页：单列表单，提交按钮在最下面；报错与成功提示在按钮上方。 */
export function FormPage({ title, description, onSubmit, children, footer, feedback }: {
  title: ReactNode
  description?: ReactNode
  onSubmit: (e: FormEvent<HTMLFormElement>) => void
  children: ReactNode
  /** 提交按钮区。 */
  footer: ReactNode
  /** 提交结果（Notice）。 */
  feedback?: ReactNode
}) {
  return (
    <PageLayout title={title} description={description} narrow>
      <form className="ui-card ui-form" onSubmit={onSubmit} noValidate>
        {children}
        {feedback}
        <div className="ui-form-foot">{footer}</div>
      </form>
    </PageLayout>
  )
}

/** 表单里的一组（带小标题）。 */
export function FormSection({ title, children }: { title?: ReactNode; children: ReactNode }) {
  return (
    <fieldset className="ui-form-section">
      {title !== undefined && <legend>{title}</legend>}
      {children}
    </fieldset>
  )
}
