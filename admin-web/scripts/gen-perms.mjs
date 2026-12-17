import { readFileSync, writeFileSync, existsSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const INPUT = resolve(here, '../../services/admin/contracts/permissions.json')
const OUT = resolve(here, '../src/api/generated/perms.ts')

export function render({ permissions, roles }) {
  const roleNames = Object.keys(roles).sort()
  const q = (s) => `'${s}'`
  const lines = [
    '// 由 scripts/gen-perms.mjs 从 services/admin/contracts/permissions.json 生成，不要手改（npm run check 会比对）。',
    `export const PERMISSIONS = [${permissions.map(q).join(', ')}] as const`,
    '',
    'export type Permission = (typeof PERMISSIONS)[number]',
    '',
    `export const ROLE_NAMES = [${roleNames.map(q).join(', ')}] as const`,
    '',
    'export type RoleName = (typeof ROLE_NAMES)[number]',
    '',
    'export const ROLES: Readonly<Record<RoleName, readonly Permission[]>> = {',
    ...roleNames.map((r) => `  ${q(r)}: [${roles[r].map(q).join(', ')}],`),
    '}',
    '',
  ]
  return lines.join('\n')
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const text = render(JSON.parse(readFileSync(INPUT, 'utf8')))
  if (process.argv.includes('--check')) {
    const cur = existsSync(OUT) ? readFileSync(OUT, 'utf8') : ''
    if (cur !== text) {
      console.error('src/api/generated/perms.ts 与 permissions.json 不一致：运行 node scripts/gen-perms.mjs')
      process.exit(1)
    }
    console.log('perms.ts 与 permissions.json 一致')
  } else {
    writeFileSync(OUT, text)
    console.log('已写入', OUT)
  }
}
