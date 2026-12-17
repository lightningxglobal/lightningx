import { readFileSync, writeFileSync, existsSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const INPUT = resolve(here, '../../services/admin/contracts/features.json')
const OUT = resolve(here, '../src/api/generated/features.ts')

export function render({ features, roles }) {
  const q = (s) => `'${s}'`
  const arr = (a) => `[${a.map(q).join(', ')}]`
  const roleNames = Object.keys(roles).sort()
  const L = [
    '// 由 scripts/gen-features.mjs 从 services/admin/contracts/features.json 生成，不要手改（npm run check 会比对）。',
    `export const FEATURE_IDS = ${arr(features.map((f) => f.id))} as const`,
    '',
    'export type FeatureId = (typeof FEATURE_IDS)[number]',
    '',
    "export type FeatureTier = 'none' | 'read' | 'write'",
    '',
    'export interface FeatureDef {',
    '  group: string',
    '  // R：read 档授予；W：write 档在 R 之上追加。',
    '  read: readonly string[]',
    '  write: readonly string[]',
    '  readOnly: boolean',
    '  writeOnly: boolean',
    '  noGrant: boolean',
    '  compiledOnly: boolean',
    '}',
    '',
    'export const FEATURES: Readonly<Record<FeatureId, FeatureDef>> = {',
    ...features.map(
      (f) =>
        `  ${q(f.id)}: { group: ${q(f.group)}, read: ${arr(f.read)}, write: ${arr(f.write)}, readOnly: ${f.readOnly}, writeOnly: ${f.writeOnly}, noGrant: ${f.noGrant}, compiledOnly: ${f.compiledOnly} },`,
    ),
    '}',
    '',
    '// 编译角色的声明表：功能项 → 档位（缺省＝none）。',
    'export const ROLE_FEATURES: Readonly<Record<string, Readonly<Partial<Record<FeatureId, FeatureTier>>>>> = {',
    ...roleNames.map((r) => `  ${q(r)}: { ${Object.entries(roles[r]).map(([id, t]) => `${q(id)}: ${q(t)}`).join(', ')} },`),
    '}',
    '',
  ]
  return L.join('\n')
}

function arg(name) {
  const i = process.argv.indexOf(name)
  return i >= 0 ? process.argv[i + 1] : undefined
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const out = arg('--out') ?? OUT
  const text = render(JSON.parse(readFileSync(arg('--spec') ?? INPUT, 'utf8')))
  if (process.argv.includes('--check')) {
    const cur = existsSync(out) ? readFileSync(out, 'utf8') : ''
    if (cur !== text) {
      console.error(`${out} 与 features.json 不一致：运行 node scripts/gen-features.mjs`)
      process.exit(1)
    }
    console.log('features.ts 与 features.json 一致')
  } else {
    writeFileSync(out, text)
    console.log('已写入', out)
  }
}
