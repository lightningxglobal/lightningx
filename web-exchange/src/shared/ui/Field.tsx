import { forwardRef, useId, type InputHTMLAttributes, type KeyboardEvent, type ReactNode } from 'react'
import { Checkbox as RCheckbox } from 'radix-ui'
import { useTranslation } from 'react-i18next'
import { formatFixed, parseDecimalInput } from '../format/fixed'
import { cx } from './cx'
import { Icon } from './Icon'

interface FieldChrome {
  /** 每个表单项都有标签（6.7）。 */
  label: string
  /** 输入框下方的说明。 */
  hint?: ReactNode
  /** 校验错误：显示在输入框旁并与它关联（aria-describedby），读屏会读出；不清空用户已填的内容。 */
  error?: string | undefined
}

export interface TextInputProps extends FieldChrome, Omit<InputHTMLAttributes<HTMLInputElement>, 'size'> {
  /** 输入框右侧的单位或后缀（如 USDT）。 */
  suffix?: ReactNode
  numeric?: boolean
}

/** 文字输入框：标签、说明、错误三样齐全。 */
export const TextInput = forwardRef<HTMLInputElement, TextInputProps>(function TextInput(
  { label, hint, error, suffix, numeric = false, className, id, ...rest },
  ref,
) {
  const auto = useId()
  const inputId = id ?? auto
  const hintId = `${inputId}-hint`
  const errId = `${inputId}-err`
  const describedBy = cx(hint !== undefined && hintId, error !== undefined && errId)
  return (
    <div className={cx('ui-field', className)}>
      <label className="ui-field-label" htmlFor={inputId}>{label}</label>
      <div className={cx('ui-input', error !== undefined && 'ui-input-invalid', rest.disabled === true && 'ui-input-disabled')}>
        <input
          ref={ref}
          id={inputId}
          className={cx(numeric && 'num')}
          aria-invalid={error !== undefined}
          aria-describedby={describedBy === '' ? undefined : describedBy}
          {...rest}
        />
        {suffix !== undefined && <span className="ui-input-suffix">{suffix}</span>}
      </div>
      {hint !== undefined && <small id={hintId} className="ui-field-hint">{hint}</small>}
      {error !== undefined && <em id={errId} className="ui-field-error">{error}</em>}
    </div>
  )
})

/** 按步长加减一次。全在整数域里算，不经过 number；输入不合法或为空时从 0 起步，结果不低于 min。 */
export function stepDecimal(input: string, scale: number, step: bigint, direction: 1 | -1, min = 0n): string {
  const parsed = parseDecimalInput(input, scale)
  const base = parsed.ok ? parsed.value : 0n
  const floor = base - (((base % step) + step) % step)
  // 不在步长格点上时：加 → 上一个格点之上的格点；减 → 下方最近的格点
  let next = direction === 1 ? floor + step : base === floor ? floor - step : floor
  if (next < min) next = min
  return formatFixed(next, scale)
}

export interface NumberInputProps extends FieldChrome {
  /** 十进制字符串：价格、数量、金额从输入到提交都不经过 number（7.5）。 */
  value: string
  onChange: (next: string) => void
  /** 小数位数。 */
  scale: number
  /** 加减按钮与上下键的步长（按 scale 放大的整数）。 */
  step: bigint
  min?: bigint
  suffix?: ReactNode
  placeholder?: string
  disabled?: boolean
  id?: string
  className?: string
}

/** 数字输入框：加减按钮、键盘上下键按步长调整（6.7）。 */
export function NumberInput({ label, hint, error, value, onChange, scale, step, min = 0n, suffix, placeholder, disabled = false, id, className }: NumberInputProps) {
  const { t } = useTranslation()
  const auto = useId()
  const inputId = id ?? auto
  const hintId = `${inputId}-hint`
  const errId = `${inputId}-err`
  const describedBy = cx(hint !== undefined && hintId, error !== undefined && errId)
  const bump = (direction: 1 | -1) => onChange(stepDecimal(value, scale, step, direction, min))
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return
    e.preventDefault()
    bump(e.key === 'ArrowUp' ? 1 : -1)
  }
  return (
    <div className={cx('ui-field', className)}>
      <label className="ui-field-label" htmlFor={inputId}>{label}</label>
      <div className={cx('ui-input', 'ui-input-number', error !== undefined && 'ui-input-invalid', disabled && 'ui-input-disabled')}>
        <button type="button" className="ui-step" tabIndex={-1} disabled={disabled} aria-label={`${t('action.decrease')} ${label}`} onClick={() => bump(-1)}>
          <Icon name="minus" />
        </button>
        <input
          id={inputId}
          className="num"
          inputMode="decimal"
          autoComplete="off"
          value={value}
          placeholder={placeholder}
          disabled={disabled}
          onChange={(e) => onChange(e.target.value)}
          onKeyDown={onKeyDown}
          aria-invalid={error !== undefined}
          aria-describedby={describedBy === '' ? undefined : describedBy}
        />
        {suffix !== undefined && <span className="ui-input-suffix">{suffix}</span>}
        <button type="button" className="ui-step" tabIndex={-1} disabled={disabled} aria-label={`${t('action.increase')} ${label}`} onClick={() => bump(1)}>
          <Icon name="plus" />
        </button>
      </div>
      {hint !== undefined && <small id={hintId} className="ui-field-hint">{hint}</small>}
      {error !== undefined && <em id={errId} className="ui-field-error">{error}</em>}
    </div>
  )
}

export interface CheckboxProps {
  label: ReactNode
  checked: boolean
  onChange: (checked: boolean) => void
  disabled?: boolean
  id?: string
}

/** 勾选框（如「只减仓」）。 */
export function Checkbox({ label, checked, onChange, disabled = false, id }: CheckboxProps) {
  const auto = useId()
  const boxId = id ?? auto
  return (
    <div className="ui-check">
      <RCheckbox.Root id={boxId} className="ui-check-box" checked={checked} disabled={disabled} onCheckedChange={(v) => onChange(v === true)}>
        <RCheckbox.Indicator><Icon name="check" /></RCheckbox.Indicator>
      </RCheckbox.Root>
      <label htmlFor={boxId}>{label}</label>
    </div>
  )
}
