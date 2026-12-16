// 首页（/）：交易界面示意、实时行情、能力和学习资源、注册引导或账户概况、页脚。路由表（app/routes.tsx）从这里取页面组件。
// 行情数据走 app/data/useTickerTable（真数据：首屏 REST 一次、之后听 ticker 推送，不轮询；?mock-market=1 时是模拟行情）。
import { useMemo } from 'react'
import { useTranslation } from 'react-i18next'
import { listSymbols } from '../../api/instruments'
import { useAccounts } from '../../app/account/CurrentAccount'
import { initialStats, useTickerTable } from '../../app/data/useTickerTable'
import { useRemote } from '../../app/data/useRemote'
import { useSession } from '../../app/session/SessionProvider'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { MarketList, type HomeRow } from './MarketPanel'
import { AccountLine, CtaBand, Features, Footer, Hero, Resources } from './Sections'
import { PREVIEW_SYMBOL, TradingPreview } from './TradingPreview'
import './home.css'

/** 首页列出前几个合约。 */
const TOP_N = 8

export function HomePage() {
  const { t } = useTranslation('home')
  usePageTitle(t('title'))
  const { status } = useSession()
  const { current } = useAccounts()
  const loggedIn = status === 'authenticated' || status === 'restoring'
  const symbols = useRemote(() => listSymbols(), [])
  const top = useMemo(() => (symbols.data ?? []).slice(0, TOP_N), [symbols.data])
  const stats = useTickerTable(top)
  const rows: HomeRow[] = top.map((s) => ({ symbol: s.symbol, stats: stats.get(s.symbol) ?? initialStats() }))
  return (
    <div className="hm" data-testid="home-page">
      <Hero loggedIn={loggedIn} />
      <div className="hm-inner">
        <MarketList rows={rows} state={symbols.state}>
          <TradingPreview symbol={symbols.data?.find((s) => s.symbol === PREVIEW_SYMBOL)} loading={symbols.state.kind === 'loading'} />
        </MarketList>
        {/* 放在行情表之后：它的数据晚到时不会把上面的内容往下推 */}
        {current !== null && <AccountLine token={current.token} />}
        <Features />
        <Resources />
        {!loggedIn && <CtaBand />}
      </div>
      <Footer loggedIn={loggedIn} />
    </div>
  )
}
