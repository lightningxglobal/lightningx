import { forwardRef, type ButtonHTMLAttributes, type ReactNode } from 'react'
import { cx } from './cx'
import { Icon, type IconName } from './Icon'

export type ButtonVariant = 'default' | 'primary' | 'buy' | 'sell' | 'danger' | 'ghost'
export type ButtonSize = 'sm' | 'md' | 'lg'

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant
  size?: ButtonSize
  /** 占满一行。 */
  wide?: boolean
  /** 等待态：禁止重复点击，读屏读作「忙」。调用方在事件处理里同步置位（见 hooks/useAsyncAction）。 */
  loading?: boolean
  children: ReactNode
}

/** 按钮。type 默认 button——表单里的提交按钮要显式写 type="submit"。 */
export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = 'default', size = 'md', wide = false, loading = false, disabled, className, children, type = 'button', ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      type={type}
      className={cx('ui-btn', `ui-btn-${variant}`, `ui-btn-${size}`, wide && 'ui-btn-wide', className)}
      disabled={disabled === true || loading}
      aria-busy={loading || undefined}
      {...rest}
    >
      {loading && <span className="ui-spinner" aria-hidden="true" />}
      {children}
    </button>
  )
})

export interface IconButtonProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'children' | 'aria-label'> {
  icon: IconName
  /** 图标按钮必须有文字说明（6.7）：读屏读它，鼠标悬停也显示它。 */
  label: string
  size?: ButtonSize
}

export const IconButton = forwardRef<HTMLButtonElement, IconButtonProps>(function IconButton({ icon, label, size = 'md', className, type = 'button', ...rest }, ref) {
  return (
    <button ref={ref} type={type} className={cx('ui-btn', 'ui-btn-ghost', 'ui-btn-icon', `ui-btn-${size}`, className)} aria-label={label} title={label} {...rest}>
      <Icon name={icon} />
    </button>
  )
})
