import { ESLint } from 'eslint'
import { describe, expect, it } from 'vitest'

// 规矩 ①「价量不用 number」由 eslint 守。这里验证守卫真的会拦，而不是只存在于配置里。
async function lint(code: string, filePath: string) {
  const eslint = new ESLint({ cwd: process.cwd() })
  const [r] = await eslint.lintText(code, { filePath })
  return r?.messages.map((m) => m.message) ?? []
}

describe('eslint 守卫：禁止对价量用 number 解析', () => {
  it.each([
    'const p = Number(s)',
    'const p = parseInt(s, 10)',
    'const p = parseFloat(s)',
    'const p = Number.parseFloat(s)',
    'const p = Number.parseInt(s)',
    'const p = new Number(s)',
    'const p = +s',
  ])('拦截 %s', async (code) => {
    const msgs = await lint(`export ${code}\n`, 'src/zzGuardProbe.ts')
    expect(msgs.length).toBeGreaterThan(0)
  })
  it('chartValue.ts 豁免（另一处豁免是 shared/format/time.ts，见 src/test/featureGuards.test.ts）', async () => {
    expect(await lint('export const x = Number("1")\n', 'src/features/market/chartValue.ts')).toEqual([])
  })
  it('正常代码不误伤', async () => {
    expect(await lint('export const x = BigInt("1") + 2n\n', 'src/zzGuardProbe.ts')).toEqual([])
  })
})
