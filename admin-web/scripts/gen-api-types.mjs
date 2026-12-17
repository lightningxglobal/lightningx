// 从 services/admin/contracts/admin-openapi.json 生成 src/api/generated/adminApi.ts：
// 请求体／响应体／错误信封类型、枚举取值（含 Error.reason）、操作表、错误码表。
// 用法：node scripts/gen-api-types.mjs                         写文件
//       node scripts/gen-api-types.mjs --check                 与现有文件比对，不一致退出 1（纳入 npm run check）
//       可加 --spec <路径> --out <路径> 覆盖输入输出（测试用）
// 十进制数一律保持字符串：OpenAPI 里是 string 的字段生成 string，不转 number。
import { readFileSync, writeFileSync, existsSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const DEFAULT_SPEC = resolve(here, '../../services/admin/contracts/admin-openapi.json')
const DEFAULT_OUT = resolve(here, '../src/api/generated/adminApi.ts')

// 避免与全局 Error 同名。
const RENAME = { Error: 'ApiErrorBody' }
const tsName = (n) => RENAME[n] ?? n

const q = (s) => `'${String(s).replace(/\\/g, '\\\\').replace(/'/g, "\\'")}'`
const key = (k) => (/^[A-Za-z_$][\w$]*$/.test(k) ? k : q(k))
const pascal = (s) => s.charAt(0).toUpperCase() + s.slice(1)

// 把 JS 值渲染成 TS 字面量源码（单引号、无分号）。
function lit(v, indent = 0) {
  const pad = '  '.repeat(indent + 1)
  const end = '  '.repeat(indent)
  if (v === null) return 'null'
  if (typeof v === 'string') return q(v)
  if (typeof v === 'number' || typeof v === 'boolean') return String(v)
  if (Array.isArray(v)) return `[${v.map((x) => lit(x, indent)).join(', ')}]`
  const entries = Object.entries(v)
  if (entries.length === 0) return '{}'
  return `{\n${entries.map(([k, x]) => `${pad}${key(k)}: ${lit(x, indent + 1)},`).join('\n')}\n${end}}`
}

function typeOf(schema, ctx) {
  if (schema.$ref) {
    const m = /^#\/components\/schemas\/(\w+)$/.exec(schema.$ref)
    if (!m) throw new Error(`不支持的 $ref：${schema.$ref}`)
    return tsName(m[1])
  }
  if (Array.isArray(schema.type) && schema.type.length === 2 && schema.type.includes('null')) {
    // OpenAPI 3.1 可空：["object","null"] → T | null（pin 记录：未 pin 为 null）
    const other = schema.type.find((t) => t !== 'null')
    return `${typeOf({ ...schema, type: other }, ctx)} | null`
  }
  // 空 schema（`items: {}`＝原样透传的 JSON，如合约目录的 items／adopted_by）：unknown，由页面自己收窄
  if (Object.keys(schema).filter((k) => !k.startsWith('x-') && k !== 'description').length === 0) return 'unknown'
  if (schema.enum) {
    if (schema.type !== 'string') throw new Error(`${ctx}: 只支持字符串枚举`)
    return schema.enum.map(q).join(' | ')
  }
  switch (schema.type) {
    case 'string':
      return 'string'
    case 'integer':
      return 'number'
    case 'boolean':
      return 'boolean'
    case 'array': {
      const inner = typeOf(schema.items ?? {}, `${ctx}[]`)
      return inner.includes(' | ') && !inner.startsWith('{') ? `(${inner})[]` : `${inner}[]`
    }
    case 'object': {
      if (schema.properties) {
        // 数组元素（如 WhoamiResponse.features）与属性（如 SubsystemItem.last）允许内联对象；顶层仍须具名。
        if (!ctx.endsWith('[]') && !ctx.includes('.')) throw new Error(`${ctx}: 内联对象请改成具名 schema`)
        const req = new Set(schema.required ?? [])
        const fields = Object.entries(schema.properties).map(([k, v]) => `${key(k)}${req.has(k) ? '' : '?'}: ${typeOf(v, `${ctx}.${k}`)}`)
        return `{ ${fields.join('; ')} }`
      }
      if (schema.additionalProperties && typeof schema.additionalProperties === 'object') return `Record<string, ${typeOf(schema.additionalProperties, `${ctx}.*`)}>`
      return 'Record<string, unknown>'
    }
    default:
      throw new Error(`${ctx}: 不支持的类型 ${JSON.stringify(schema.type)}`)
  }
}

// 递归收集枚举：键为 `Schema.prop`（数组元素的枚举同键）。
function collectEnums(schemas) {
  const out = {}
  for (const [name, s] of Object.entries(schemas)) {
    for (const [p, ps] of Object.entries(s.properties ?? {})) {
      const e = ps.enum ?? ps.items?.enum
      if (e) out[`${name}.${p}`] = e
      // 数组内联对象元素的枚举：键为 `Schema.prop.sub`。
      for (const [sp, sps] of Object.entries(ps.items?.properties ?? {})) if (sps.enum) out[`${name}.${p}.${sp}`] = sps.enum
    }
  }
  return out
}

export function render(spec) {
  const schemas = spec.components?.schemas
  if (!schemas) throw new Error('OpenAPI 缺 components.schemas')
  const L = []
  L.push('// 由 scripts/gen-api-types.mjs 从 services/admin/contracts/admin-openapi.json 生成，不要手改（npm run check 会比对）。')
  L.push('// 十进制数（attempts、retry_after_ms、金额、价格、序号）一律是字符串，不转 number。')
  L.push('')
  L.push(`export const API_VERSION = ${q(spec.info?.version ?? '')}`)
  L.push('')

  // 枚举取值表
  const enums = collectEnums(schemas)
  L.push('// 枚举取值表，键为「Schema.字段」。前端不手写这些取值。')
  L.push('export const ENUM_VALUES = {')
  for (const [k, v] of Object.entries(enums)) L.push(`  ${q(k)}: [${v.map(q).join(', ')}],`)
  L.push('} as const')
  L.push('')
  for (const need of ['Error.reason', 'GroupResult.outcome', 'PendingIntent.state']) {
    if (!enums[need]) throw new Error(`OpenAPI 缺枚举 ${need}`)
  }
  L.push("export type ErrorReason = (typeof ENUM_VALUES)['Error.reason'][number]")
  L.push("export type GroupOutcome = (typeof ENUM_VALUES)['GroupResult.outcome'][number]")
  L.push("export type IntentState = (typeof ENUM_VALUES)['PendingIntent.state'][number]")
  L.push('')

  // schema → interface
  for (const [name, s] of Object.entries(schemas)) {
    if (s.type !== 'object') throw new Error(`${name}: 顶层只支持 object`)
    const req = new Set(s.required ?? [])
    L.push(`export interface ${tsName(name)} {`)
    for (const [p, ps] of Object.entries(s.properties ?? {})) {
      L.push(`  ${key(p)}${req.has(p) ? '' : '?'}: ${typeOf(ps, `${name}.${p}`)}`)
    }
    L.push('}')
    L.push('')
  }

  // 操作表与查询参数类型
  const ops = {}
  const queryTypes = []
  for (const [path, item] of Object.entries(spec.paths ?? {})) {
    for (const [method, op] of Object.entries(item)) {
      if (!op.operationId) throw new Error(`${method} ${path}: 缺 operationId`)
      if (ops[op.operationId]) throw new Error(`operationId 重复：${op.operationId}`)
      const params = op.parameters ?? []
      const reqRef = op.requestBody?.content?.['application/json']?.schema?.$ref
      const okRef = op.responses?.['200']?.content?.['application/json']?.schema?.$ref
      const nameOf = (r) => (r ? tsName(r.split('/').pop()) : null)
      const query = params.filter((p) => p.in === 'query')
      ops[op.operationId] = {
        method: method.toUpperCase(),
        path,
        permission: op['x-permission'] ? op['x-permission'] : null,
        auditTag: op['x-audit-tag'] ?? null,
        write: method.toLowerCase() !== 'get',
        idempotencyKey: params.some((p) => p.in === 'header' && p.name === 'Idempotency-Key'),
        request: nameOf(reqRef),
        response: nameOf(okRef),
        pathParams: params.filter((p) => p.in === 'path').map((p) => p.name),
        queryParams: query.map((p) => p.name),
      }
      if (query.length > 0) {
        const lines = [`export interface ${pascal(op.operationId)}Query {`]
        for (const p of query) lines.push(`  ${key(p.name)}${p.required ? '' : '?'}: ${typeOf(p.schema ?? { type: 'string' }, `${op.operationId}.${p.name}`)}`)
        lines.push('}')
        queryTypes.push(lines.join('\n'))
      }
    }
  }
  if (queryTypes.length > 0) L.push(queryTypes.join('\n\n'), '')

  L.push('export interface OperationInfo {')
  L.push('  method: string')
  L.push('  path: string')
  L.push('  // 所需权限；公开端点为 null。')
  L.push('  permission: string | null')
  L.push('  auditTag: string | null')
  L.push('  // 会改状态（非 GET）。')
  L.push('  write: boolean')
  L.push('  // 要求 Idempotency-Key 请求头。')
  L.push('  idempotencyKey: boolean')
  L.push('  request: string | null')
  L.push('  response: string | null')
  L.push('  pathParams: readonly string[]')
  L.push('  queryParams: readonly string[]')
  L.push('}')
  L.push('')
  L.push('export const OPERATIONS = {')
  for (const [id, o] of Object.entries(ops)) L.push(`  ${key(id)}: ${lit(o, 1)},`)
  L.push('} as const satisfies Record<string, OperationInfo>')
  L.push('')
  L.push('export type OperationId = keyof typeof OPERATIONS')
  L.push('')

  // 错误码表
  const codes = (spec['x-error-codes'] ?? []).map((c) => ({ code: c.code, http: c.http, retry: c.retry, note: c.note }))
  L.push('export interface ErrorCodeInfo {')
  L.push('  code: number')
  L.push('  http: number')
  L.push('  retry: string')
  L.push('  note: string')
  L.push('}')
  L.push('')
  L.push(`export const ERROR_CODES: readonly ErrorCodeInfo[] = ${lit(codes)}`)
  L.push('')
  return L.join('\n')
}

function arg(name) {
  const i = process.argv.indexOf(name)
  return i >= 0 ? process.argv[i + 1] : undefined
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const specPath = arg('--spec') ?? DEFAULT_SPEC
  const out = arg('--out') ?? DEFAULT_OUT
  const text = render(JSON.parse(readFileSync(specPath, 'utf8')))
  if (process.argv.includes('--check')) {
    const cur = existsSync(out) ? readFileSync(out, 'utf8') : ''
    if (cur !== text) {
      console.error(`${out} 与 admin-openapi.json 不一致：运行 node scripts/gen-api-types.mjs`)
      process.exit(1)
    }
    console.log('adminApi.ts 与 admin-openapi.json 一致')
  } else {
    writeFileSync(out, text)
    console.log('已写入', out)
  }
}
