// 图标：内联 SVG，颜色跟随文字（currentColor）。纯装饰，一律 aria-hidden；含义由旁边的文字或按钮的 aria-label 给出
// （6.4：颜色与图形都不是唯一信号）。
const PATHS = {
  check: 'M3.5 8.5l3 3 6-7',
  x: 'M4 4l8 8M12 4l-8 8',
  warn: 'M8 2.5l6 10.5H2L8 2.5zM8 6.5v3.2M8 11.6v.4',
  info: 'M8 2a6 6 0 100 12A6 6 0 008 2zM8 7.2v4M8 4.8v.4',
  chevronDown: 'M4 6l4 4 4-4',
  chevronLeft: 'M10 4L6 8l4 4',
  chevronRight: 'M6 4l4 4-4 4',
  plus: 'M8 3.5v9M3.5 8h9',
  minus: 'M3.5 8h9',
  sliders: 'M2.5 5h6.5M12 5h1.5M2.5 11h1.5M7 11h6.5M10.5 3.4v3.2M5.5 9.4v3.2',
  user: 'M8 8a2.6 2.6 0 100-5.2A2.6 2.6 0 008 8zM3 13.5c.6-2.3 2.6-3.5 5-3.5s4.4 1.2 5 3.5',
  menu: 'M2.5 4.5h11M2.5 8h11M2.5 11.5h11',
  dot: 'M8 5a3 3 0 100 6 3 3 0 000-6z',
  inbox: 'M2.5 9.5l2-5.5h7l2 5.5v3h-11v-3zM2.5 9.5h3.3l.7 1.5h3l.7-1.5h3.3',
  clock: 'M8 2a6 6 0 100 12A6 6 0 008 2zM8 4.8V8l2.2 1.4',
  ban: 'M8 2a6 6 0 100 12A6 6 0 008 2zM3.8 3.8l8.4 8.4',
} as const

export type IconName = keyof typeof PATHS

export function Icon({ name, className }: { name: IconName; className?: string }) {
  return (
    <svg className={className === undefined ? 'ui-icon' : `ui-icon ${className}`} viewBox="0 0 16 16" aria-hidden="true" focusable="false">
      <path d={PATHS[name]} fill={name === 'dot' ? 'currentColor' : 'none'} stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}
