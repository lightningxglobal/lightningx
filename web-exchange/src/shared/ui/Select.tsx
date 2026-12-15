import { useId, type ReactNode } from 'react'
import { Select as RSelect } from 'radix-ui'
import { cx } from './cx'
import { Icon } from './Icon'

export interface SelectOption<V extends string> {
  value: V
  label: ReactNode
  disabled?: boolean
}

export interface SelectProps<V extends string> {
  label: string
  /** 标签只给读屏（表格筛选栏、行情条里空间紧的地方）。 */
  hideLabel?: boolean
  value: V
  onChange: (value: V) => void
  options: readonly SelectOption<V>[]
  disabled?: boolean
  size?: 'sm' | 'md'
  className?: string
}

/** 下拉选择：键盘上下键、首字母定位、Esc 关闭、焦点回到触发处，都由行为库给出。 */
export function Select<V extends string>({ label, hideLabel = false, value, onChange, options, disabled = false, size = 'md', className }: SelectProps<V>) {
  const id = useId()
  return (
    <div className={cx('ui-field', className)}>
      <span id={`${id}-label`} className={cx('ui-field-label', hideLabel && 'sr-only')}>{label}</span>
      <RSelect.Root value={value} onValueChange={(v) => onChange(v as V)} disabled={disabled}>
        <RSelect.Trigger className={cx('ui-select', `ui-select-${size}`)} aria-labelledby={`${id}-label`}>
          <RSelect.Value />
          <RSelect.Icon><Icon name="chevronDown" /></RSelect.Icon>
        </RSelect.Trigger>
        <RSelect.Portal>
          <RSelect.Content className="ui-popover ui-select-content" position="popper" sideOffset={4}>
            <RSelect.Viewport>
              {options.map((o) => (
                <RSelect.Item key={o.value} value={o.value} disabled={o.disabled === true} className="ui-menu-item">
                  <RSelect.ItemText>{o.label}</RSelect.ItemText>
                  <RSelect.ItemIndicator className="ui-menu-check"><Icon name="check" /></RSelect.ItemIndicator>
                </RSelect.Item>
              ))}
            </RSelect.Viewport>
          </RSelect.Content>
        </RSelect.Portal>
      </RSelect.Root>
    </div>
  )
}
