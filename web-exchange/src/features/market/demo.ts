// 演示数据：fixture 里只有 BTC_USDT 的寥寥几条事件，盘口和 K 线撑不起一个界面。
// 这里的一切都会在界面上被标注为「演示数据」，且只用来补底图，不冒充 fixture。
import { emptyBook, type Book } from '../../api/book'
import { parseDecimalInput } from '../../shared/format/fixed'
import type { SymbolInfo } from '../../api/types'

interface Anchor {
  /** 演示盘口的最优买价（十进制字符串，按合约 price_scale 解析）。 */
  bestBid: string
  /** 演示盘口的最优卖价。 */
  bestAsk: string
}

// BTC 的两个价位刻意对齐 fixture：6512345000 是 book_delta 里的买价，
// 6513000000 是 book_delta 里被清空的卖价，这样 delta 叠上去时能看到真实的「改量」和「清空」。
const ANCHORS: Record<string, Anchor> = {
  BTC_USDT: { bestBid: '65123.45', bestAsk: '65130.00' },
  ETH_USDT: { bestBid: '3250.500', bestAsk: '3250.550' },
}

const LEVELS = 14

/** 演示底图：围绕锚点按 100 个 tick 一档，数量是 step 的整数倍，全部确定性生成。 */
export function demoBaseBook(sym: SymbolInfo): Book {
  const a = ANCHORS[sym.symbol]
  if (!a) return emptyBook()
  const bid = parseDecimalInput(a.bestBid, sym.priceScale)
  const ask = parseDecimalInput(a.bestAsk, sym.priceScale)
  if (!bid.ok || !ask.ok) throw new Error(`demo anchor of ${sym.symbol} does not fit the contract precision`)
  const book = emptyBook()
  const gap = sym.tickSize * 100n
  for (let i = 0; i < LEVELS; i++) {
    const n = BigInt(i)
    const qty = (k: number) => sym.stepSize * (20n + BigInt((i * k) % 80)) * 10n
    book.bids.set(bid.value - n * gap, qty(37))
    book.asks.set(ask.value + n * gap, qty(53))
  }
  return book
}
