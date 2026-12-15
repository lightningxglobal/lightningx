// 品牌配置（规划 6.8）：站名、标志、标签页图标只在这一处。本期是中性的占位名与简单图形标志，
// 正式名称定下后只改这个文件——index.html 的标题与图标由 vite.config.ts 从这里填，顶栏与登录页用 BrandMark。
// 这个文件被 vite.config.ts（Node）引用，所以只放数据，不放组件。

export const BRAND = {
  /** 站名：顶栏、浏览器标题、登录页。 */
  name: 'LightningX',
  /** 图形标志：16×16 视图里的三根柱子（色值写在这里是因为图标文件不能引用页面的样式变量）。 */
  mark: {
    background: '#0d0f13',
    bars: [
      { x: 3, y: 7, height: 6, color: '#97a3ff' },
      { x: 6.8, y: 4, height: 9, color: '#97a3ff' },
      { x: 10.6, y: 8.5, height: 4.5, color: '#5560e0' },
    ],
  },
} as const

/** 标志的 SVG 源码：favicon 与 BrandMark 用同一份。 */
export function brandMarkSvg(): string {
  const bars = BRAND.mark.bars.map((b) => `<rect x='${b.x}' y='${b.y}' width='2.4' height='${b.height}' fill='${b.color}'/>`).join('')
  return `<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'><rect width='16' height='16' rx='3' fill='${BRAND.mark.background}'/>${bars}</svg>`
}

/** 内联 favicon：没有它浏览器会去要 /favicon.ico 并拿到 404，e2e 的「console 零错误」就得放宽。 */
export function faviconDataUri(): string {
  return `data:image/svg+xml,${encodeURIComponent(brandMarkSvg())}`
}

/** 浏览器标签标题：`细节 · 站名`；没有细节时只有站名。 */
export function pageTitle(detail?: string): string {
  return detail === undefined || detail === '' ? BRAND.name : `${detail} · ${BRAND.name}`
}
