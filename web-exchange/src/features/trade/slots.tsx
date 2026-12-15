// 交易包在交易页里的三格：下单区、底部页签、账户风险条（规划 7.1）。交易页（app/trade/TradePage.tsx）从这里取；
// 三格读同一份数据（tradeData.tsx），所以交易页在格子外面包一层 TradeBoundary。
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import type { SymbolInfo } from '../../api/types'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { LoginRequired } from '../../app/session/guards'
import { useTradePage } from '../../app/trade/TradePageContext'
import { Panel } from '../../shared/ui'
import { BottomPanel } from './BottomPanel'
import { OrderForm } from './OrderForm'
import { RiskBar } from './RiskBar'
import { TradeDataProvider } from './tradeData'
// 引入 ./mock 是为了让 ?mock-trade=1 在页面载入时就生效（只在开发服务器里，见 mock.tsx）
import './mock'
import './trade.css'

/**
 * 交易页把三格包在里面：登录后取余额、仓位、委托并听私有流；未登录什么都不取。
 * 放在交易页「按合约重建」的那一层外面：换合约时私有流的订阅与账户数据留着，只重取本合约的委托与风险参数。
 */
export function TradeBoundary({ sym, symbols, children }: { sym: SymbolInfo; symbols: readonly SymbolInfo[]; children: ReactNode }) {
  return <TradeDataProvider sym={sym} symbols={symbols}>{children}</TradeDataProvider>
}

/** 下单区。未登录显示「登录后可用」。 */
export function OrderFormSlot() {
  const { t } = useTranslation()
  const account = useCurrentAccount()
  const { sym } = useTradePage()
  if (account === null) {
    return (
      <Panel title={t('tradePage.slotOrderForm')}>
        <LoginRequired />
      </Panel>
    )
  }
  return <OrderForm key={JSON.stringify([account.token, sym.symbol])} sym={sym} />
}

/** 底部页签：仓位、当前委托、历史委托、成交（本合约）。未登录显示「登录后可用」。 */
export function BottomSlot() {
  const { t } = useTranslation()
  const account = useCurrentAccount()
  const { sym } = useTradePage()
  if (account === null) {
    return (
      <Panel title={t('tradePage.slotBottom')}>
        <LoginRequired />
      </Panel>
    )
  }
  return <BottomPanel key={JSON.stringify([account.token, sym.symbol])} sym={sym} />
}

/** 账户风险条：独立组件（第 9 节的口子）。 */
export function RiskSlot() {
  const { t } = useTranslation()
  const { t: tt } = useTranslation('trade')
  const account = useCurrentAccount()
  const { sym } = useTradePage()
  if (account === null) {
    return (
      <Panel title={t('tradePage.slotRisk')} data-testid="risk-slot">
        <p className="trade-hint">{tt('risk.loggedOut')}</p>
      </Panel>
    )
  }
  return <RiskBar sym={sym} />
}
