import { rust } from './rust/http'
import { catalog } from './rust/market'
// 合约表：多个包都要读，基座提供（规划 7.1）。几乎不变，进页面取一次（7.2）。
import { MARKET } from '../apiPaths'
import { request } from './client'
import { symbolsFromWire } from './fromWire'
import type { SymbolInfo } from './types'

export async function listSymbols(): Promise<SymbolInfo[]> {
  if (rust) return catalog()
  return symbolsFromWire(await request('GET', `${MARKET}/instruments`))
}
