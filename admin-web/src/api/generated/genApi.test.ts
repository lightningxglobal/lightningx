import { describe, expect, it } from 'vitest'
import { execFileSync } from 'node:child_process'
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { ENUM_VALUES, ERROR_CODES, OPERATIONS } from './adminApi.ts'

// 生成脚本的 --check 守卫：改 OpenAPI 或改生成物都必须红。
const root = resolve(__dirname, '../../..')
const script = join(root, 'scripts/gen-api-types.mjs')
const spec = resolve(root, '../services/admin/contracts/admin-openapi.json')
const out = join(root, 'src/api/generated/adminApi.ts')

function run(args: string[]): { code: number; stderr: string } {
  try {
    execFileSync('node', [script, ...args], { stdio: 'pipe' })
    return { code: 0, stderr: '' }
  } catch (e) {
    const x = e as { status: number; stderr: Buffer }
    return { code: x.status, stderr: x.stderr.toString() }
  }
}

describe('gen-api-types --check', () => {
  const dir = mkdtempSync(join(tmpdir(), 'genapi-'))
  const cleanup = () => rmSync(dir, { recursive: true, force: true })

  it('当前生成物与 OpenAPI 一致', () => {
    expect(run(['--check']).code).toBe(0)
  })

  it('改了 OpenAPI（加一个 reason 枚举值）→ 红', () => {
    const j = JSON.parse(readFileSync(spec, 'utf8'))
    j.components.schemas.Error.properties.reason.enum.push('brand_new_reason')
    const p = join(dir, 'spec.json')
    writeFileSync(p, JSON.stringify(j))
    const r = run(['--check', '--spec', p, '--out', out])
    expect(r.code).toBe(1)
    expect(r.stderr).toContain('不一致')
  })

  it('OpenAPI 改动后重新生成，新 reason 出现在枚举里，不改手写代码', () => {
    const j = JSON.parse(readFileSync(spec, 'utf8'))
    j.components.schemas.Error.properties.reason.enum.push('brand_new_reason')
    const p = join(dir, 'spec2.json')
    const o = join(dir, 'out2.ts')
    writeFileSync(p, JSON.stringify(j))
    expect(run(['--spec', p, '--out', o]).code).toBe(0)
    expect(readFileSync(o, 'utf8')).toContain("'brand_new_reason'")
    expect(run(['--check', '--spec', p, '--out', o]).code).toBe(0)
  })

  it('手改了生成物 → 红', () => {
    const o = join(dir, 'edited.ts')
    copyFileSync(out, o)
    writeFileSync(o, readFileSync(o, 'utf8').replace("'all_unreachable'", "'all_unreachable_x'"))
    expect(run(['--check', '--out', o]).code).toBe(1)
  })

  it('生成物不存在 → 红', () => {
    expect(run(['--check', '--out', join(dir, 'missing.ts')]).code).toBe(1)
    cleanup()
  })
})

describe('生成物内容', () => {
  const j = JSON.parse(readFileSync(spec, 'utf8'))
  const text = readFileSync(out, 'utf8')

  it('reason 枚举取自 OpenAPI，不是手写', () => {
    expect([...ENUM_VALUES['Error.reason']]).toEqual(j.components.schemas.Error.properties.reason.enum)
  })
  it('字符串字段保持字符串', () => {
    for (const f of ['retry_after_ms', 'attempts', 'elapsed_ms', 'amount', 'price', 'applied_seq', 'next_cursor']) {
      expect(text, f).toMatch(new RegExp(`\\b${f}\\??: string\\b`))
      expect(text, f).not.toMatch(new RegExp(`\\b${f}\\??: number\\b`))
    }
  })
  it('操作表覆盖 OpenAPI 的每个操作', () => {
    const ids = Object.values(j.paths).flatMap((p) => Object.values(p as object).map((o) => (o as { operationId: string }).operationId))
    expect(Object.keys(OPERATIONS).sort()).toEqual([...ids].sort())
    expect(OPERATIONS.tradingHalt).toMatchObject({ method: 'POST', write: true, idempotencyKey: true, permission: 'trading.halt', request: 'TradingHaltRequest', response: 'WriteResponse' })
    expect(OPERATIONS.getState).toMatchObject({ write: false, idempotencyKey: false })
    expect(OPERATIONS.healthz.permission).toBeNull()
    expect(OPERATIONS.cancelPending.pathParams).toEqual(['intent_id'])
    expect(OPERATIONS.listIntents.queryParams).toContain('derived_request_id')
  })
  it('confirm 取值来自枚举', () => {
    expect(ENUM_VALUES['TradingResumeRequest.confirm']).toEqual(['LOOSEN-HALT'])
    expect(ENUM_VALUES['TradingHaltRequest.confirm']).toEqual(['HALT-ALL'])
    expect(ENUM_VALUES['ServiceCloseRequest.confirm']).toEqual(['CLOSE-SERVICE'])
  })
  it('错误码表', () => {
    expect(ERROR_CODES.map((c) => c.code)).toContain(6003)
  })
})
