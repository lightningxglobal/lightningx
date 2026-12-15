// 行情包的页面入口。路由表（app/routes.tsx）从这里取页面组件；行情包只替换这里的实现，不改路由表。
import { useTranslation } from 'react-i18next'
import { listSymbols } from '../../api'
import type { SymbolInfo } from '../../api/types'
import { scaleOf } from '../../api/currency'
import { useCurrencies } from '../../app/data/useCurrencies'
import { useRemote } from '../../app/data/useRemote'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { PageLayout, StateView } from '../../shared/ui'
import { MOCK_MARKET, useMockTickers } from './marketMock'
import { MarketMovers, MarketsTable, type MarketRow } from './MarketsTable'
import { initialStats, type MarketStats } from './useMarketStats'
import { useRealMarketTable } from './useMarketTable'
import './market.css'

// 模拟行情只在开发服务器里存在（模块级选定，生产构建里模拟代码整段被摇掉）
const SIMULATED = import.meta.env.DEV && MOCK_MARKET
const useTableSource: (symbols: readonly SymbolInfo[]) => Map<string, MarketStats> = SIMULATED
  ? (symbols) => useMockTickers(symbols, true)
  : (symbols) => useRealMarketTable(symbols, true)

function Table({ symbols }: { symbols: readonly SymbolInfo[] }) {
  const stats = useTableSource(symbols)
  const rows: MarketRow[] = symbols.map((sym) => ({ sym, stats: stats.get(sym.symbol) ?? initialStats() }))
  const catalog = useCurrencies() // 币种目录：成交额按计价币的位数显示；读不到就用线上自带的位数
  return (
    <>
      <MarketMovers rows={rows} />
      <div className="ui-card">
        <MarketsTable rows={rows} assetScale={(code) => (catalog.status === 'ready' ? scaleOf(catalog.list, code) : null)} />
      </div>
    </>
  )
}

/** /markets：行情列表（首页）。 */
export function MarketsPage() {
  const { t } = useTranslation('market')
  usePageTitle(t('markets.title'))
  const symbols = useRemote(() => listSymbols(), [])
  return (
    <PageLayout title={t('markets.title')} description={t('markets.description')}>
      <StateView state={symbols.state}>{symbols.data !== null && <Table symbols={symbols.data} />}</StateView>
    </PageLayout>
  )
}
