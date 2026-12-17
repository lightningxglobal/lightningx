// 解析 tokens.css，对约定的每一对前景/背景在浅、深两套下按 WCAG 2.x 公式验算。
// 用法：node scripts/check-contrast.mjs [tokens.css 路径]；任一不达标退出码 1。
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const BASES = ['bg', 'surface', 'surface-2']
const TEXT_MIN = 4.5
const UI_MIN = 3

// [前景, 背景, 最小比值, 说明]
export function buildPairs() {
  const pairs = []
  for (const fg of ['text', 'text-2', 'muted', 'primary'])
    for (const bg of BASES) pairs.push([fg, bg, TEXT_MIN, '文字'])
  for (const s of ['ok', 'bad', 'warn', 'idle']) pairs.push([s, `${s}-bg`, TEXT_MIN, '状态色文字'])
  pairs.push(['on-primary', 'primary', TEXT_MIN, '主按钮反色字'])
  pairs.push(['on-danger', 'danger', TEXT_MIN, '危险按钮反色字'])
  for (const bg of BASES) pairs.push(['border-strong', bg, UI_MIN, '控件边界（1.4.11）'])
  for (const bg of BASES) pairs.push(['primary', bg, UI_MIN, '焦点环（1.4.11）'])
  // 步骤 4b 新增：侧栏选中态、顶栏状态条（落在 surface 上）、主卡渐变两端、头像、迟到行红条
  pairs.push(['soft-text', 'soft', TEXT_MIN, '侧栏选中态文字'])
  pairs.push(['primary', 'soft', UI_MIN, '选中态左侧竖条（1.4.11）'])
  for (const s of ['ok', 'bad', 'warn', 'idle']) pairs.push([s, 'surface', TEXT_MIN, '顶栏状态条文字（底为 surface）'])
  for (const fg of ['text', 'text-2', 'muted']) for (const bg of ['hero-from', 'hero-to']) pairs.push([fg, bg, TEXT_MIN, '主卡渐变上的文字'])
  for (const fg of ['text', 'text-2', 'muted']) pairs.push([fg, 'bad-bg', TEXT_MIN, '迟到行／迟到卡片上的普通文字'])
  pairs.push(['avatar-fg', 'avatar-bg', TEXT_MIN, '头像字母'])
  for (const bg of ['bad-bg', 'surface']) pairs.push(['late-edge', bg, UI_MIN, '迟到行红条（1.4.11）'])
  return pairs
}

// 取某个选择器块里的 --x: #hex 声明。块内没有嵌套大括号（@media 里的 :root 块除外，见下）。
function declsOf(body) {
  const out = {}
  for (const m of body.matchAll(/--([a-z0-9-]+)\s*:\s*([^;]+);/g)) out[m[1]] = m[2].trim()
  return out
}

function blockAfter(css, header) {
  const i = css.indexOf(header)
  if (i < 0) return null
  const start = css.indexOf('{', i)
  let depth = 0
  for (let j = start; j < css.length; j++) {
    if (css[j] === '{') depth++
    else if (css[j] === '}' && --depth === 0) return css.slice(start + 1, j)
  }
  return null
}

export function parseThemes(css) {
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '')
  const light = blockAfter(stripped, ':root {')
  const dark = blockAfter(stripped, ':root[data-theme="dark"]')
  const media = blockAfter(stripped, '@media (prefers-color-scheme: dark)')
  if (!light || !dark || !media) throw new Error('tokens.css 缺少 :root／[data-theme="dark"]／prefers-color-scheme 块')
  const mediaInner = blockAfter(media, ':root:not([data-theme="light"])')
  if (!mediaInner) throw new Error('prefers-color-scheme 块里缺少 :root:not([data-theme="light"])')
  return { light: declsOf(light), dark: declsOf(dark), mediaDark: declsOf(mediaInner) }
}

function lin(c) {
  const s = c / 255
  return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
}

export function luminance(hex) {
  const m = /^#([0-9a-f]{6})$/i.exec(hex)
  if (!m) throw new Error(`不是 6 位十六进制色值：${hex}`)
  const n = parseInt(m[1], 16)
  return 0.2126 * lin((n >> 16) & 255) + 0.7152 * lin((n >> 8) & 255) + 0.0722 * lin(n & 255)
}

export function ratio(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x)
  return (hi + 0.05) / (lo + 0.05)
}

// 返回 { failures: string[], rows: {theme,fg,bg,ratio,min}[] }
export function checkCss(css) {
  const { light, dark, mediaDark } = parseThemes(css)
  const failures = []
  const rows = []
  for (const k of new Set([...Object.keys(dark), ...Object.keys(mediaDark)])) {
    if (dark[k] !== mediaDark[k]) failures.push(`深色两处不一致：--${k}（[data-theme="dark"]=${dark[k]}，@media=${mediaDark[k]}）`)
  }
  for (const [theme, vars] of [['浅色', light], ['深色', dark]]) {
    for (const [fg, bg, min, why] of buildPairs()) {
      const f = vars[fg]
      const b = vars[bg]
      if (!f || !b) {
        failures.push(`${theme} --${fg} 对 --${bg}：令牌缺失`)
        continue
      }
      const r = ratio(f, b)
      rows.push({ theme, fg, bg, ratio: r, min })
      if (r < min) failures.push(`${theme} --${fg}(${f}) 对 --${bg}(${b})：${r.toFixed(2)} < ${min}（${why}）`)
    }
  }
  return { failures, rows }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const path = process.argv[2] ?? fileURLToPath(new URL('../src/shared/theme/tokens.css', import.meta.url))
  const { failures, rows } = checkCss(readFileSync(path, 'utf8'))
  for (const r of rows) console.log(`${r.ratio >= r.min ? 'ok  ' : 'FAIL'} ${r.theme} --${r.fg} / --${r.bg}  ${r.ratio.toFixed(2)} (>= ${r.min})`)
  if (failures.length) {
    console.error(`\n对比度检查失败 ${failures.length} 项：`)
    for (const f of failures) console.error(`  - ${f}`)
    process.exit(1)
  }
  console.log(`\n对比度检查通过：${rows.length} 对`)
}
