// 币种目录（GET market/currency，仅公共行情网关）：资产代码、金额的固定小数位数、最小单位。几乎不变，进页面取一次（规划 7.2）。
// 金额字符串全程 bigint＋位数，不经过 number；min_unit 与 tick_size 是十进制字符串，原样保留。
import { MARKET } from '../apiPaths'
import { request } from './client'

export interface Currency {
  /** 资产号；与账户行里的 asset_id 是同一个值。 */
  id: bigint
  code: string
  /** 该资产金额字符串的固定小数位数（0–18）。 */
  scale: number
  /** 最小单位 10^-scale，按 scale 位小数格式化的字符串。 */
  minUnit: string
}

const DECIMAL = /^(0|[1-9]\d*)(\.\d+)?$/

export function currenciesFromWire(v: unknown): Currency[] {
  if (!Array.isArray(v)) throw new Error('currency list is not an array')
  return v.map((row, i) => {
    if (typeof row !== 'object' || row === null) throw new Error(`currency[${i}] is not an object`)
    const o = row as Record<string, unknown>
    const id = typeof o['id'] === 'number' && Number.isInteger(o['id']) && o['id'] >= 1 ? BigInt(o['id']) : null
    const scale = o['scale']
    const minUnit = o['min_unit']
    if (id === null) throw new Error(`currency[${i}].id is not a positive integer`)
    if (typeof o['code'] !== 'string' || o['code'] === '') throw new Error(`currency[${i}].code is empty`)
    if (typeof scale !== 'number' || !Number.isInteger(scale) || scale < 0 || scale > 18) throw new Error(`currency[${i}].scale is out of range`)
    if (typeof minUnit !== 'string' || !DECIMAL.test(minUnit)) throw new Error(`currency[${i}].min_unit is not a decimal string`)
    return { id, code: o['code'], scale, minUnit }
  })
}

export async function getCurrencies(): Promise<Currency[]> {
  return currenciesFromWire(await request('GET', `${MARKET}/currency`))
}

/** 某个资产代码的金额小数位数；目录里没有它返回 null。 */
export const scaleOf = (list: readonly Currency[], code: string): number | null => list.find((c) => c.code === code)?.scale ?? null
