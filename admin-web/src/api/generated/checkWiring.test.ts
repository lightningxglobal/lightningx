import { describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

// 生成物守卫必须真的接进 `npm run check`：删掉任何一个，这里就红。
const pkg = JSON.parse(readFileSync(resolve(__dirname, '../../../package.json'), 'utf8')) as { scripts: Record<string, string> }

describe('package.json 的 check 接线', () => {
  for (const g of ['check:perms', 'check:features', 'check:api']) {
    it(`check 含 npm run ${g}，且该脚本存在`, () => {
      expect(pkg.scripts['check']).toContain(`npm run ${g}`)
      expect(pkg.scripts[g]).toContain('--check')
    })
  }
})
