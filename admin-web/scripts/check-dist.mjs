// 构建产物守卫：dist 不含 mock 代码（标记串见 MARKERS），index.html 无内联脚本（CSP default-src 'self'）。
// 用法：node scripts/check-dist.mjs [目录，默认 dist] [--expect-mock]
// --expect-mock：反过来要求含 mock（e2e 产物，证明开关真的生效）。
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'

const expectMock = process.argv.includes('--expect-mock')
const dir = process.argv.slice(2).find((a) => !a.startsWith('--')) ?? 'dist'
const files = []
;(function walk(d) {
  for (const f of readdirSync(d)) {
    const p = join(d, f)
    if (statSync(p).isDirectory()) walk(p)
    else files.push(p)
  }
})(dir)

// mock 代码里才有的标记串：令牌约定、哨兵常量、fixture 数据。生产产物里出现任何一个都是 mock 泄漏。
const MARKERS = ['mock:down', 'admin-web-mock-build-sentinel-7f3a', 'mock-emergency-stopper', 'late_applied', 'INC-4', 'market-mock-sentinel-4c2e', 'write-unreachable-all']
const bad = []
const seen = new Set()
for (const f of files.filter((f) => /\.(js|html|css)$/.test(f))) {
  const s = readFileSync(f, 'utf8')
  for (const m of MARKERS) {
    if (!s.includes(m)) continue
    seen.add(m)
    if (!expectMock) bad.push(`${f}: 含 mock 标记串 ${m}`)
  }
  if (f.endsWith('.html') && /<script(?![^>]*\bsrc=)[^>]*>/i.test(s)) bad.push(`${f}: 含内联脚本`)
}
if (expectMock) {
  for (const m of MARKERS) if (!seen.has(m)) bad.push(`e2e 产物里缺 mock 标记串 ${m}：ADMIN_TEST_FIXTURES 开关未生效或标记串已过期`)
}
if (bad.length > 0) {
  console.error(bad.join('\n'))
  process.exit(1)
}
console.log(`dist 守卫通过（${files.length} 个文件）`)
