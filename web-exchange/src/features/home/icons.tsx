// 首页能力卡的图标：24×24 线条，颜色跟随文字（currentColor），纯装饰。
const PATHS = {
  perp: 'M4 16l4.5-5 3.5 3L19 6M15 6h4v4M4 20h16',
  data: 'M4 20V10M10 20V4M16 20v-7M22 20H2',
  api: 'M8 7l-5 5 5 5M16 7l5 5-5 5M13.5 5l-3 14',
  security: 'M12 3l7 3v5c0 4.5-3 8-7 10-4-2-7-5.5-7-10V6l7-3zM9 12l2.2 2.2L15.5 10',
} as const

export type FeatureIconName = keyof typeof PATHS

export function FeatureIcon({ name }: { name: FeatureIconName }) {
  return (
    <svg className="hm-icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
      <path d={PATHS[name]} fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}

export function Arrow() {
  return (
    <svg className="hm-arrow" width="18" height="18" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="M4 12h16m-7-7 7 7-7 7" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}

export function AssetMark({ symbol }: { symbol: string }) {
  const asset = symbol.split('_')[0]
  return <span className="hm-asset" data-asset={asset} aria-hidden="true" />
}
