import { ESLint } from 'eslint'
import { readFileSync } from 'node:fs'
import stylelint from 'stylelint'
import { describe, expect, it } from 'vitest'

// 功能包的机器守卫「真的会拦」（规划第 8 节）：每条规矩各喂一段违规代码，必须报，而且报的是那条规矩的话；
// 合规的写法、守卫范围之外的文件不能误伤。先例见 src/lintGuard.test.ts。
// 配置文件是纯 JS（stylelint 自己读它），没有类型声明：按路径动态引入
const configPath = '../../stylelint.config.js'
const { default: stylelintConfig } = (await import(/* @vite-ignore */ configPath)) as { default: stylelint.Config }

const eslint = new ESLint({ cwd: process.cwd() })
async function lint(code: string, filePath: string): Promise<string[]> {
  const [r] = await eslint.lintText(code, { filePath })
  return r?.messages.map((m) => m.message) ?? []
}
async function lintCss(code: string, codeFilename = 'src/features/trade/probe.css'): Promise<string[]> {
  const r = await stylelint.lint({ code, codeFilename, config: stylelintConfig })
  return r.results.flatMap((x) => x.warnings.map((w) => w.text))
}
const tsx = (body: string) => `export const Probe = () => ${body}\n`
const FEATURE = 'src/features/trade/zzProbe.tsx'

describe('feature packages: no colour literals', () => {
  it.each([
    ["const c = '#26a69a'", 'hex'],
    ["const c = '#fff'", 'short hex'],
    ["const c = 'rgba(38,166,154,0.35)'", 'rgba()'],
    ["const c = 'hsl(10 20% 30%)'", 'hsl()'],
    ['const c = `1px solid #222a36`', 'hex inside a template string'],
  ])('blocks %s (%s) in TS', async (code) => {
    const msgs = await lint(`export ${code}\n`, 'src/features/market/zzProbe.ts')
    expect(msgs.join('\n')).toContain('不写色值')
  })

  it.each([
    ['.a { color: #ef5350; }', '不写色值'],
    ['.a { background: red; }', '不写颜色名'],
    ['.a { border: 1px solid rgb(0 0 0 / 50%); }', '不写色值函数'],
    ['.a { color: hsl(0 0% 50%); }', '不写色值函数'],
  ])('blocks %s in CSS', async (code, message) => {
    expect((await lintCss(code)).join('\n')).toContain(message)
  })

  it('semantic variables and derived tints pass', async () => {
    expect(await lintCss('.a { color: var(--up); background: var(--buy-soft); border: var(--bw) solid var(--line); box-shadow: inset 0 calc(-1 * var(--focus-ring)) 0 var(--accent); }')).toEqual([])
    expect(await lint("export const cls = 'row ask'\n", 'src/features/market/zzProbe.ts')).toEqual([])
  })
})

describe('feature packages: no hard-coded font sizes or spacing', () => {
  it.each([
    '.a { font-size: 13px; }',
    '.a { font-size: 0.8rem; }',
    '.a { line-height: 1.45; }',
    '.a { font-weight: 600; }',
    '.a { font: 13px/1.45 sans-serif; }',
    '.a { padding: 7px 14px; }',
    '.a { padding: var(--sp-2) 14px; }',
    '.a { margin-top: 10px; }',
    '.a { margin-inline-start: 2em; }',
    '.a { gap: 6px 16px; }',
    '.a { row-gap: 4px; }',
    '.a { border-radius: 6px; }',
  ])('blocks %s', async (code) => {
    expect((await lintCss(code)).length).toBeGreaterThan(0)
  })

  it('the scales pass, with 0, auto and calc() over variables', async () => {
    expect(await lintCss(`.a {
      font-size: var(--fs-data); line-height: var(--lh-data); font-weight: var(--fw-bold);
      padding: var(--sp-0) var(--sp-3); margin: 0 auto; margin-bottom: var(--sp-3);
      gap: var(--sp-1) var(--sp-2); padding-bottom: calc(var(--h-touch) * 2 + var(--sp-5));
      border-radius: var(--r-2); width: 100%; height: var(--h-row-dense); grid-template-columns: 1fr 1fr;
    }`)).toEqual([])
  })

  it.each([
    "<p style={{ fontSize: 12 }} />",
    "<p style={{ padding: '4px 8px' }} />",
    "<p style={{ color: 'var(--up)' }} />",
    '<p style={{ width: `${1}px` }} />',
  ])('blocks the inline-style literal in %s', async (jsx) => {
    expect((await lint(tsx(jsx), FEATURE)).join('\n')).toContain('不写内联样式的字面量')
  })

  it('a computed inline value (depth bar width) passes', async () => {
    expect(await lint('export const Probe = ({ width }: { width: string }) => <span className="depth" style={{ width }} />\n', FEATURE)).toEqual([])
  })
})

describe('feature packages: no direct use of the behaviour library', () => {
  it.each(["import { Dialog } from 'radix-ui'", "import * as Tabs from '@radix-ui/react-tabs'", "import { Slot } from 'radix-ui/internal'"])('blocks %s', async (code) => {
    expect((await lint(`${code}\nexport const x = 1\n`, FEATURE)).join('\n')).toContain('不直接引用底层行为组件库')
  })

  it('the base components are the way in; shared/ui itself may use the library', async () => {
    expect(await lint("import { Button } from '../../shared/ui'\nexport const B = Button\n", FEATURE)).toEqual([])
    expect(await lint("import { Dialog } from 'radix-ui'\nexport const D = Dialog\n", 'src/shared/ui/zzProbe.tsx')).toEqual([])
  })
})

describe('feature packages: no browser storage, no imports from another package', () => {
  it.each([
    "localStorage.setItem('k', 'v')",
    "const v = sessionStorage.getItem('k')",
    "window.localStorage.removeItem('k')",
    'const s = globalThis.sessionStorage',
  ])('blocks %s', async (code) => {
    expect((await lint(`export const run = () => { ${code} }\n`, 'src/features/assets/zzProbe.ts')).join('\n')).toContain('不直接碰 localStorage')
  })

  it.each([
    ['src/features/market/zzProbe.ts', "import { validateOrder } from '../trade/validate'"],
    ['src/features/trade/zzProbe.tsx', "import { OrderBook } from '../market/OrderBook'"],
    ['src/features/assets/sub/zzProbe.ts', "import { validateContact } from '../../account/contact'"],
    ['src/features/account/zzProbe.ts', "import type { X } from '../../features/assets/pages'"],
    ['src/features/assets/a/b/zzProbe.ts', "import { validateContact } from '../../../account/contact'"],
    ['src/features/trade/a/b/c/zzProbe.ts', "import { toData } from '../../../../market/Chart'"],
  ])('%s: blocks %s', async (file, code) => {
    expect((await lint(`${code}\nexport const x = 1\n`, file)).join('\n')).toContain('功能包之间不互相引用')
  })

  it('a package may import itself, api/, shared/ and app/ — including app/trade and api/market, whose names resemble packages', async () => {
    const ok = `import { toLadder } from '../../api/book'
import { getKlines } from '../../api/market'
import { useTradePage } from '../../app/trade/TradePageContext'
import { getPref } from '../../shared/prefs/prefs'
import { OrderBook } from './OrderBook'
export const all = [toLadder, getKlines, useTradePage, getPref, OrderBook]
`
    expect(await lint(ok, 'src/features/market/zzProbe.ts')).toEqual([])
    expect(await lint("import { OrderForm } from '../OrderForm'\nexport const F = OrderForm\n", 'src/features/trade/sub/zzProbe.tsx')).toEqual([])
  })

  it('the preferences module itself, outside feature packages, may use storage', async () => {
    expect(await lint("export const v = localStorage.getItem('k')\n", 'src/shared/prefs/zzProbe.ts')).toEqual([])
  })
})

describe('feature packages: no hard-coded user-facing text', () => {
  it.each([
    '<button>Cancel</button>',
    '<button>撤單</button>',
    '<p>Latest {1} only</p>',
    "<p>{'Order book'}</p>",
    '<p>{`Order ${1}`}</p>',
    '<input aria-label="Price" />',
    '<input placeholder="Search" />',
    "<img alt={'Logo'} />",
    '<span title="Wire value" />',
    '<Field label="Quantity" />',
    "<button>{ok ? 'Buy' : 'Sell'}</button>",
    "<p>{open && 'Close'}</p>",
    "<p>{name || 'Unnamed'}</p>",
    "<span title={ok ? 'Buy' : 'Sell'} />",
    "<input aria-label={name || 'Price'} />",
    '<p>{ok ? `Buy ${1}` : null}</p>',
    '<span title={ok ? `Order ${1}` : undefined} />',
  ])('blocks %s', async (jsx) => {
    expect((await lint(tsx(jsx), FEATURE)).join('\n')).toContain('不写死面向用户的文字')
  })

  it.each([
    "export const validate = () => '请输入价格'",
    'export const message = (n: string) => `委托 ${n} 已受理`',
    "export const hint = { price: '價格必須大於 0' }",
  ])('blocks CJK text anywhere in package code, not only in JSX: %s', async (code) => {
    expect((await lint(`${code}\n`, 'src/features/trade/zzProbe.ts')).join('\n')).toContain('不写死面向用户的文字')
  })

  it('text through copy keys, symbols and numbers, and non-text attributes pass', async () => {
    const ok = `import { useTranslation } from 'react-i18next'
export function Probe({ price }: { price: string }) {
  const { t } = useTranslation()
  return <p className="row ask" data-testid="probe" aria-label={t('action.retry')}>{t('action.retry')} · {price} / 100 — <input type="text" inputMode="decimal" placeholder={price} /></p>
}
`
    expect(await lint(ok, FEATURE)).toEqual([])
  })

  it('language packs and specs are exempt; the same text outside feature packages is not this guard’s business', async () => {
    expect(await lint("export default { cancel: '撤單' }\n", 'src/features/trade/locales/zh-Hant.ts')).toEqual([])
    expect(await lint("export const t = '撤單'\n", 'src/features/trade/zzProbe.test.ts')).toEqual([])
    expect(await lint(tsx('<p>Component samples</p>'), 'src/app/dev/zzProbe.tsx')).toEqual([])
  })
})

describe('the guards are wired into the gate and the tree is clean', () => {
  it('npm run check runs tsc, eslint, stylelint over the feature styles, and vitest', () => {
    const pkg = JSON.parse(readFileSync('package.json', 'utf8')) as { scripts: Record<string, string> }
    expect(pkg.scripts['check']).toBe('tsc --noEmit && eslint . && stylelint "src/features/**/*.css" && vitest run')
  })

  it('the lossy-number guard still applies inside feature packages, and chartValue.ts keeps the feature guards', async () => {
    expect((await lint('export const p = Number("1")\n', 'src/features/trade/zzProbe.ts')).join('\n')).toContain('价量禁止')
    expect(await lint('export const p = Number("1")\n', 'src/features/market/chartValue.ts')).toEqual([])
    expect((await lint("export const c = '#fff'\n", 'src/features/market/chartValue.ts')).join('\n')).toContain('不写色值')
    expect(await lint('export const ms = Number(1n)\n', 'src/shared/format/time.ts')).toEqual([])
    expect((await lint('export const ms = Number(1n)\n', 'src/shared/format/number.ts')).join('\n')).toContain('价量禁止')
  })

  it('every style sheet that exists under features/ passes (the guard is not vacuous: there are files)', async () => {
    const r = await stylelint.lint({ files: 'src/features/**/*.css', config: stylelintConfig })
    expect(r.results.length).toBeGreaterThanOrEqual(3)
    expect(r.results.flatMap((x) => x.warnings.map((w) => `${x.source}: ${w.text}`))).toEqual([])
  })
})
