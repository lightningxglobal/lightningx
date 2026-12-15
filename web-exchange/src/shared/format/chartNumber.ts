import { formatFixed } from './fixed'

// Convert only at the chart boundary. Tables and analytics retain exact decimals.
export function toChartNumber(value: bigint, scale: number): number {
  return Number(formatFixed(value, scale))
}
