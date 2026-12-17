import { describe, expect, it } from 'vitest'
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join, relative } from 'node:path'

// 静态守卫：令牌与敏感信息不入存储／日志；价量字段不经 Number／parseFloat／parseInt。
function walk(d: string): string[] {
  return readdirSync(d).flatMap((f) => {
    const p = join(d, f)
    return statSync(p).isDirectory() ? walk(p) : [p]
  })
}
const root = __dirname
const sources = walk(root).filter((p) => /\.(ts|vue)$/.test(p) && !p.endsWith('.test.ts') && !p.endsWith('test-utils.ts'))
const rel = (p: string) => relative(root, p)
const read = (p: string) => readFileSync(p, 'utf8')

const NUMERIC = /\b(Number\(|parseFloat\(|parseInt\()/
// 一元 +：前面是运算符、括号、逗号、冒号、问号、return 或行首，后面紧跟标识符或括号。
const UNARY_PLUS = /(^|[=(,:?[{&|!<>*/%-]|\breturn\b)\s*\+\s*[\w(]/m
// 去掉 <style> 块（calc(100% + x)）、注释与字符串字面量，避免文字里的加号误报。
function stripNonCode(src: string): string {
  return src
    .replace(/<style[\s\S]*?<\/style>/g, '')
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/(^|[^:])\/\/.*$/gm, '$1')
    .replace(/'(?:\\.|[^'\\\n])*'|"(?:\\.|[^"\\\n])*"|`(?:\\.|[^`\\])*`/g, "''")
}

describe('src 静态守卫', () => {
  it('扫到了源码', () => expect(sources.length).toBeGreaterThan(40))

  it('只有白名单文件碰浏览器存储，HTTP 仅读取 CSRF Cookie，其余存的是偏好枚举（主题、语言、导航折叠、已验证的访问目的地、刷新间隔与暂停）或不含令牌的未决请求（features/danger/unresolved.ts）', () => {
    const http = read(sources.find((p) => rel(p) === 'api/http.ts')!)
    expect(http).not.toMatch(/localStorage|sessionStorage|indexedDB|document\.cookie\s*=/)
    expect(http.match(/document\.cookie.*/g)).toEqual([
      "document.cookie.split('; ').find((s) => s.startsWith('__Host-admin-csrf='))?.split('=')[1] : undefined",
    ])
    const touching = sources.filter((p) => /localStorage|sessionStorage|indexedDB|document\.cookie/.test(read(p))).map(rel).sort()
    expect(touching).toEqual(['api/http.ts', 'app/commandTargets.ts', 'app/navPrefs.ts', 'features/danger/unresolved.ts', 'shared/i18n/index.ts', 'shared/refresh/dataSource.ts', 'shared/theme/theme.ts', 'stores/session.ts'])
  })

  it('不写日志（令牌不进日志）', () => {
    expect(sources.filter((p) => /console\.\w+\(/.test(read(p))).map(rel)).toEqual([])
  })

  it('不经 Number、parseFloat、parseInt，也不用一元 +（仅 parseDuration.ts 豁免）', () => {
    const hits = sources.filter((p) => !p.endsWith('parseDuration.ts') && (NUMERIC.test(read(p)) || UNARY_PLUS.test(stripNonCode(read(p))))).map(rel)
    expect(hits).toEqual([])
  })

  it('守卫本身有效：这些写法都会被抓到，二元加法与字符串里的加号不会', () => {
    for (const bad of ['const n = Number(x)', 'parseFloat(x)', 'parseInt(x, 10)']) expect(NUMERIC.test(bad), bad).toBe(true)
    for (const bad of ['const n = +raw', 'f(+raw)', 'return +x', 'a ? +b : 0', 'x = [+y]', 'const n = Math.trunc(+raw)'])
      expect(UNARY_PLUS.test(stripNonCode(bad)), bad).toBe(true)
    for (const ok of ['a + b', "'a' + b", 'i++', 'x += 1', 'n + 1', "const s = '(+86)'", '// +x', 'a +\n b'])
      expect(UNARY_PLUS.test(stripNonCode(ok)), ok).toBe(false)
  })

  it('令牌不出现在 URL 构造里（router.push／replace 与 fetch 路径不含 token）', () => {
    const hits = sources.filter((p) => /(push|replace)\([^)]*token/i.test(read(p)) || /fetch\([^)]*token/i.test(read(p))).map(rel)
    expect(hits).toEqual([])
  })
})
