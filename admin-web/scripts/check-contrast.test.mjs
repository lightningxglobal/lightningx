// 变异验证：把某个令牌改成不达标值，检查必须红，且红在对的那一对上。
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { checkCss } from './check-contrast.mjs'

const tokensPath = fileURLToPath(new URL('../src/shared/theme/tokens.css', import.meta.url))
const scriptPath = fileURLToPath(new URL('./check-contrast.mjs', import.meta.url))
const css = readFileSync(tokensPath, 'utf8')

// 只改 [data-theme="dark"] 或 :root 块里第一处出现的声明
function mutate(src, header, name, from, to) {
  const h = src.indexOf(header)
  assert.ok(h >= 0, `找不到 ${header}`)
  const decl = `--${name}: ${from};`
  const i = src.indexOf(decl, h)
  assert.ok(i >= 0, `找不到 ${decl}`)
  return src.slice(0, i) + `--${name}: ${to};` + src.slice(i + decl.length)
}

test('现有令牌全部达标', () => {
  const { failures, rows } = checkCss(css)
  assert.deepEqual(failures, [])
  assert.equal(rows.length, 2 * (12 + 4 + 2 + 3 + 3 + 1 + 1 + 4 + 6 + 3 + 1 + 2))
})

test('变异：浅色 --muted 调浅 -> 红在 muted', () => {
  const { failures } = checkCss(mutate(css, ':root {', 'muted', '#5b6577', '#9aa3b2'))
  assert.ok(failures.some((f) => f.startsWith('浅色 --muted')), failures.join('\n'))
})

test('变异：深色 --danger 调亮 -> 红在 on-danger/danger', () => {
  const m = mutate(mutate(css, ':root[data-theme="dark"]', 'danger', '#dc2626', '#f87171'), '@media (prefers-color-scheme: dark)', 'danger', '#dc2626', '#f87171')
  const { failures } = checkCss(m)
  assert.ok(failures.some((f) => f.startsWith('深色 --on-danger')), failures.join('\n'))
})

test('变异：--border-strong 调成装饰色 -> 红（控件边界 3:1）', () => {
  const { failures } = checkCss(mutate(css, ':root {', 'border-strong', '#7f8a9e', '#d9dee7'))
  assert.ok(failures.some((f) => f.startsWith('浅色 --border-strong')), failures.join('\n'))
})

test('变异：状态色对自己的 -bg 不达标 -> 红', () => {
  const { failures } = checkCss(mutate(css, ':root {', 'warn-bg', '#fef3c7', '#92400e'))
  assert.ok(failures.some((f) => f.startsWith('浅色 --warn(')), failures.join('\n'))
})

test('变异：浅色 --soft-text 调浅 -> 红在 soft-text/soft', () => {
  const { failures } = checkCss(mutate(css, ':root {', 'soft-text', '#3730a3', '#9ca3d8'))
  assert.ok(failures.some((f) => f.startsWith('浅色 --soft-text') && f.includes('--soft(')), failures.join('\n'))
})

test('变异：深色主卡渐变末端调亮 -> 红在 muted/hero-to（两处深色块同改）', () => {
  const m = mutate(mutate(css, ':root[data-theme="dark"]', 'hero-to', '#19213a', '#5a6a99'), '@media (prefers-color-scheme: dark)', 'hero-to', '#19213a', '#5a6a99')
  const { failures } = checkCss(m)
  assert.ok(failures.some((f) => f.startsWith('深色 --muted') && f.includes('--hero-to')), failures.join('\n'))
})

test('变异：浅色 --late-edge 调成浅粉 -> 红（1.4.11 红条 3:1）', () => {
  const { failures } = checkCss(mutate(css, ':root {', 'late-edge', '#dc2626', '#f5b5b5'))
  assert.ok(failures.some((f) => f.startsWith('浅色 --late-edge')), failures.join('\n'))
})

test('变异：浅色 --avatar-fg 与底同色 -> 红', () => {
  const { failures } = checkCss(mutate(css, ':root {', 'avatar-fg', '#ffffff', '#4040b0'))
  assert.ok(failures.some((f) => f.startsWith('浅色 --avatar-fg')), failures.join('\n'))
})

test('变异：深色 @media 块与 [data-theme="dark"] 块不一致 -> 红', () => {
  const { failures } = checkCss(mutate(css, '@media (prefers-color-scheme: dark)', 'text', '#e6eaf2', '#e6eaf3'))
  assert.ok(failures.some((f) => f.includes('深色两处不一致：--text')), failures.join('\n'))
})

test('令牌缺失 -> 红', () => {
  const { failures } = checkCss(css.replace('--on-primary: #ffffff;', ''))
  assert.ok(failures.some((f) => f.includes('--on-primary') && f.includes('缺失')))
})

test('命令行：变异文件退出码 1 并打印具体一对，原文件退出码 0', () => {
  const dir = mkdtempSync(join(tmpdir(), 'contrast-'))
  const bad = join(dir, 'tokens.css')
  writeFileSync(bad, mutate(css, ':root {', 'text-2', '#4b5563', '#a0a0a0'))
  const r = spawnSync(process.execPath, [scriptPath, bad], { encoding: 'utf8' })
  assert.equal(r.status, 1)
  assert.match(r.stderr, /浅色 --text-2\(#a0a0a0\) 对 --bg/)
  const ok = spawnSync(process.execPath, [scriptPath], { encoding: 'utf8' })
  assert.equal(ok.status, 0)
})
