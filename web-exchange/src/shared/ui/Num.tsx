import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { cx } from './cx'

export type Direction = 'up' | 'down' | 'flat'

/** 十进制字符串的涨跌方向：负号开头为跌，全零为平，其余为涨。纯字符串判断。 */
export function directionOf(decimal: string): Direction {
  if (decimal.startsWith('-')) return /[1-9]/.test(decimal) ? 'down' : 'flat'
  return /[1-9]/.test(decimal) ? 'up' : 'flat'
}

export interface NumProps {
  /** 已格式化的十进制字符串；null 表示数据不可信或还没有，显示「—」而不是 0。 */
  value: string | null
  /** 按方向上色；颜色不是唯一信号，所以同时带正负号（6.4）。 */
  direction?: Direction
  /** 涨时补「+」。 */
  signed?: boolean
  suffix?: ReactNode
  className?: string
}

/** 数字：等宽数字。涨跌同时用颜色与正负号表示。 */
export function Num({ value, direction, signed = false, suffix, className }: NumProps) {
  const { t } = useTranslation()
  if (value === null) return <span className={cx('num', 'faint', className)}>{t('state.dash')}</span>
  const dir = direction ?? (signed ? directionOf(value) : undefined)
  const text = signed && dir === 'up' && !value.startsWith('+') ? `+${value}` : value
  return (
    <span className={cx('num', dir === 'up' && 'up', dir === 'down' && 'down', className)}>
      {text}
      {suffix}
    </span>
  )
}

export type Tone = 'neutral' | 'accent' | 'ok' | 'up' | 'down' | 'buy' | 'sell' | 'warn' | 'danger'

/** 状态标签：文字本身说明状态，颜色只是加强。 */
export function Tag({ tone = 'neutral', children }: { tone?: Tone; children: ReactNode }) {
  return <span className={cx('ui-tag', `ui-tag-${tone}`)}>{children}</span>
}
