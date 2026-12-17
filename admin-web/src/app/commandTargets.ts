import { validateInstrument } from '../features/danger/validate.ts'
import { NAV } from './nav.ts'

const bases = { symbol: '/market', account: '/accounts', user: '/users', subsystem: '/subsystems', intent: '/pending' } as const
export type EntityKind = keyof typeof bases
export interface Places { recent: string[]; favorites: string[] }
export const pageItems = NAV.flatMap(group => group.items)

export function entityPath(kind: EntityKind, id: string): string | null {
  switch (kind) {
    case 'account':
    case 'user': {
      const max = kind === 'user' ? '9223372036854775807' : '18446744073709551615'
      if (!/^[1-9]\d*$/.test(id) || id.length > max.length || (id.length === max.length && id > max)) return null
      break
    }
    case 'symbol':
      if (validateInstrument(id) !== null) return null
      break
    case 'subsystem':
      if (!/^[a-zA-Z][a-zA-Z0-9_-]{0,63}$/.test(id)) return null
      break
    case 'intent':
      if (!/^[a-zA-Z0-9][a-zA-Z0-9_.:-]{0,127}$/.test(id)) return null
      break
  }
  return bases[kind] + '/' + id
}

export function parsePlace(path: string) {
  const page = pageItems.find(p => p.path === path)
  if (page) return { page, kind: undefined, id: '' }
  const parts = path.split('/')
  if (parts.length !== 3) return null
  const id = parts[2] ?? ''
  for (const kind of Object.keys(bases) as EntityKind[]) {
    if (entityPath(kind,id) !== path) continue
    const parent = pageItems.find(p => p.path === (kind === 'user' ? '/accounts' : bases[kind]))
    if (parent) return { page: parent, kind, id }
  }
  return null
}

function validPlaces(stored: Partial<Places>): Places {
  const valid = (values: unknown): string[] => Array.isArray(values)
    ? [...new Set(values.filter((value): value is string => typeof value === 'string' && parsePlace(value) !== null))]
    : []
  return { recent: valid(stored.recent).slice(0,8), favorites: valid(stored.favorites) }
}

export function readPlaces(operator: string): Places {
  try {
    return validPlaces(JSON.parse(localStorage.getItem('admin-web.places.' + operator) ?? '{}') as Partial<Places>)
  } catch {
    return { recent: [], favorites: [] }
  }
}

export function savePlaces(operator: string, places: Places): void {
  if (!operator) return
  try { localStorage.setItem('admin-web.places.' + operator, JSON.stringify(validPlaces(places))) } catch { /* preferences are optional */ }
}

export function visitPlace(places: Places, path: string): void {
  if (parsePlace(path)) places.recent = [path, ...places.recent.filter(x => x !== path)].slice(0, 8)
}

export const commandActions = {
  '/trading': ['haltAll','haltInstrument','closeOnly','resumeAll','resumeInstrument','loosenToCloseOnly','serviceClose','serviceOpen'],
  '/pricing': ['setMark','overrideMark','setSettlement'],
} as const
