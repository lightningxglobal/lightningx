import { BRAND } from '../brand'

/** 图形标志（与 favicon 同一份数据）。纯装饰：站名文字在旁边。 */
export function BrandMark({ className }: { className?: string }) {
  return (
    <svg className={className ?? 'ui-brand-mark'} viewBox="0 0 16 16" aria-hidden="true" focusable="false">
      <rect width="16" height="16" rx="3" fill={BRAND.mark.background} />
      {BRAND.mark.bars.map((b) => <rect key={b.x} x={b.x} y={b.y} width="2.4" height={b.height} fill={b.color} />)}
    </svg>
  )
}
