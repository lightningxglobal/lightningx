import type { ReactNode } from 'react'
import { Tabs as RTabs } from 'radix-ui'
import { cx } from './cx'

export interface TabItem<V extends string> {
  value: V
  label: ReactNode
  /** 页签上的计数徽标。 */
  badge?: ReactNode
  /** 该页签的内容；不给时只渲染页签条，内容由调用方自己按 value 渲染。 */
  content?: ReactNode
  disabled?: boolean
}

export interface TabsProps<V extends string> {
  /** 页签条的读屏名称。 */
  label: string
  value: V
  onChange: (value: V) => void
  items: readonly TabItem<V>[]
  /** underline：面板里的页签；segment：分段开关（买入/卖出、手机底部分区）。 */
  variant?: 'underline' | 'segment'
  /** 页签条右侧的附加内容（说明、筛选）。 */
  extra?: ReactNode
  className?: string
}

/** 页签：左右键切换、Home/End、焦点管理由行为库给出。 */
export function Tabs<V extends string>({ label, value, onChange, items, variant = 'underline', extra, className }: TabsProps<V>) {
  const hasContent = items.some((i) => i.content !== undefined)
  return (
    <RTabs.Root className={cx('ui-tabs', `ui-tabs-${variant}`, className)} value={value} onValueChange={(v) => onChange(v as V)}>
      <div className="ui-tabs-bar">
        <RTabs.List className="ui-tabs-list" aria-label={label}>
          {items.map((i) => (
            <RTabs.Trigger key={i.value} value={i.value} className="ui-tab" disabled={i.disabled === true}>
              {i.label}
              {i.badge !== undefined && <span className="ui-tab-badge num">{i.badge}</span>}
            </RTabs.Trigger>
          ))}
        </RTabs.List>
        {extra !== undefined && <div className="ui-tabs-extra">{extra}</div>}
      </div>
      {hasContent && items.map((i) => (
        <RTabs.Content key={i.value} value={i.value} className="ui-tab-panel">
          {i.content}
        </RTabs.Content>
      ))}
    </RTabs.Root>
  )
}
