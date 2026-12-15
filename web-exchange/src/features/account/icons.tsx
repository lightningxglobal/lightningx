// 设置行用的几个图标：基础图标集里没有锁、信封、盾牌这些，先在本包里放一份（16×16，跟随文字颜色，纯装饰）。
// 基座补齐图标集后换成 shared/ui 的 Icon。
const PATHS = {
  lock: 'M4.5 7.2V5.5a3.5 3.5 0 017 0v1.7M3.5 7.2h9v6.3h-9V7.2zM8 9.4v1.8',
  mail: 'M2.5 4h11v8h-11V4zM2.8 4.4L8 8.6l5.2-4.2',
  shield: 'M8 2l4.8 1.7v3.6c0 3-2 5.2-4.8 6.7-2.8-1.5-4.8-3.7-4.8-6.7V3.7L8 2zM5.9 8l1.5 1.5L10.2 6.6',
  recovery: 'M3 8a5 5 0 018.6-3.4L13 6M13 3v3h-3M13 8a5 5 0 01-8.6 3.4L3 10M3 13v-3h3',
  at: 'M10.5 8a2.5 2.5 0 11-5 0 2.5 2.5 0 015 0zM10.5 8v.8a1.5 1.5 0 003 0V8a5.5 5.5 0 10-2.2 4.4',
  key: 'M9.5 6.5a3 3 0 11-1 2.2L2.5 13.5v-2l1-.5v-1l1-.5.9-.9',
  laptop: 'M3.5 4h9v6.5h-9V4zM1.5 12.5h13',
  devices: 'M2.5 4h8v6h-8V4zM1.5 12h10M12 6.5h2.5v6H12v-6z',
  wallet: 'M2.5 4.5h10a1 1 0 011 1v7a1 1 0 01-1 1h-10v-9zM2.5 4.5l8-2v2M10.5 9h3',
  freeze: 'M8 2v12M3.2 5l9.6 6M12.8 5l-9.6 6M6.5 3L8 4.5 9.5 3M6.5 13L8 11.5 9.5 13',
} as const

export type RowIconName = keyof typeof PATHS

export function RowIcon({ name }: { name: RowIconName }) {
  return (
    <svg className="acct-row-icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false">
      <path d={PATHS[name]} fill="none" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}
