export const INDICATOR_KINDS = ['ma', 'ema', 'macd', 'kdj'] as const
export type IndicatorKind = (typeof INDICATOR_KINDS)[number]
type IndicatorOption = { enabled: boolean; periods: ReadonlyArray<number> }
export type IndicatorSettings = Record<IndicatorKind, IndicatorOption>

export const MAX_INDICATOR_PERIOD = 500
export const DEFAULT_INDICATORS: IndicatorSettings = {
  ma: { enabled: false, periods: [7, 25, 99] },
  ema: { enabled: false, periods: [7, 25, 99] },
  macd: { enabled: false, periods: [12, 26, 9] },
  kdj: { enabled: false, periods: [9, 3, 3] },
}

function validPeriods(kind: IndicatorKind, periods: unknown): periods is number[] {
  if (!Array.isArray(periods) || periods.length < 1 || periods.length > 3 ||
    !periods.every((n: unknown) => typeof n === 'number' && Number.isInteger(n) && n >= 1 && n <= MAX_INDICATOR_PERIOD)) return false
  if (kind === 'ma' || kind === 'ema') return new Set(periods).size === periods.length
  return periods.length === 3 && (kind === 'kdj' || periods[0] < periods[1])
}

export function isIndicatorSettings(value: unknown): value is IndicatorSettings {
  if (value === null || typeof value !== 'object' || Object.keys(value).length !== INDICATOR_KINDS.length) return false
  const fields = value as Record<string, unknown>
  return INDICATOR_KINDS.every((kind) => {
    const option = fields[kind]
    if (!Object.hasOwn(fields, kind) || option === null || typeof option !== 'object' ||
      Object.keys(option).length !== 2 || !Object.hasOwn(option, 'enabled') || !Object.hasOwn(option, 'periods')) return false
    const { enabled, periods } = option as Partial<IndicatorOption>
    return typeof enabled === 'boolean' && validPeriods(kind, periods)
  })
}

export function parseIndicatorPeriods(kind: IndicatorKind, text: string): number[] | null {
  const source = text.split(/[,，]/).map((v) => v.trim())
  if (source.length > 3 || source.some((v) => !/^[1-9][0-9]{0,2}$/.test(v))) return null
  const periods: unknown = JSON.parse(`[${source.join(',')}]`)
  return validPeriods(kind, periods) ? periods : null
}
