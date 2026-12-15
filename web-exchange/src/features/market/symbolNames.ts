// 合约名（BTC_USDT）拆出基础币与计价币的代码，用在表头与标签上（不要在界面文案里写死 USDT）。
import type { SymbolInfo } from '../../api/types'

export const quoteOf = (sym: Pick<SymbolInfo, 'symbol'>): string => sym.symbol.split('_')[1] ?? ''
export const baseOf = (sym: Pick<SymbolInfo, 'symbol'>): string => sym.symbol.split('_')[0] ?? sym.symbol

/** 计价额按资产的小数位显示（币种目录给的位数）：目录没到或位数不比线上更少就原样；只截断（向零），不四舍五入。 */
export function inAssetScale(d: { value: bigint; scale: number }, assetScale: number | null | undefined): { value: bigint; scale: number } {
  if (assetScale === null || assetScale === undefined || assetScale >= d.scale) return d
  return { value: d.value / 10n ** BigInt(d.scale - assetScale), scale: assetScale }
}
