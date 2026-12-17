import {defaultLeverages} from '../../api/rust/market'
// 本合约在交易页里的「账户视角」：结算资产、可用、仓位行、杠杆、风险参数。下单区、底部页签、风险条共用。
import type { Dec, Position, RiskRow } from '../../api/accountRead'
import type { RiskParamsItem } from '../../api/riskParams'
import type { SymbolInfo } from '../../api/types'
import { formatAmount, truncateScale } from '../../shared/format/number'
import { useTradeData } from './tradeData'

export interface SymbolAccountView {
  base: string
  quote: string
  /** 结算资产：风险参数里有就用它，没有就取合约名的计价部分。 */
  asset: string
  risk: RiskParamsItem | null
  riskRow: RiskRow | null
  /** 本合约的仓位行（含没有持仓但设过杠杆的行）。 */
  position: Position | null
  /** 仓位读口读成功了（没有该合约的行也算）。读失败、未开启、还在读都是 false：这时不知道模式与杠杆，不能拿默认值充数。 */
  positionsKnown: boolean
  /** 有效杠杆：仓位行的杠杆；仓位读成功但没有该合约的行时用风险参数的默认杠杆；其余 null（杠杆控件与快捷档因此禁用）。 */
  leverage: bigint | null
  /** 本合约有持仓（净仓位非零）。 */
  holding: boolean
  /** 金额显示：按结算资产的小数位（风险参数的 asset_scale，没有就 2 位）向零截断，带千分位。 */
  money: (d: Dec) => string
}

const DEFAULT_ASSET_SCALE = 2

export const moneyOf = (assetScale: number) => (d: Dec): string => {
  const to = Math.min(d.scale, assetScale)
  return formatAmount(truncateScale(d.value, d.scale, to), to)
}

export function useSymbolAccount(sym: SymbolInfo, mode?: 'cross' | 'isolated'): SymbolAccountView {
  const data = useTradeData()
  const [base = sym.symbol, quote = ''] = sym.symbol.split('_')
  const risk = data.riskParams.data?.items.find((i) => i.symbol === sym.symbol) ?? null
  const asset = risk?.asset ?? quote
  const riskRow = data.balance.data?.risk.find((r) => r.asset === asset) ?? null
  const position = data.positions.data?.positions.find((p) => p.symbol === sym.symbol && (!mode || p.mode === mode)) ?? null
  const positionsKnown = data.positions.data !== null
  const fallback = defaultLeverages.get(sym.symbol)
  const leverage = position !== null ? BigInt(position.leverage) : positionsKnown && risk !== null ? BigInt(risk.defaultLeverage) : positionsKnown && fallback ? BigInt(fallback) : null
  return { base, quote, asset, risk, riskRow, position, positionsKnown, leverage, holding: position !== null && position.net.value !== 0n, money: moneyOf(risk?.assetScale ?? DEFAULT_ASSET_SCALE) }
}
