// 交易页的格子（规划 6.3、6.6）。基座只管布局：六个格子的位置、三个断点、手机的分区切换与底部固定的买卖按钮；
// 格子里的内容由行情包（行情条、K 线、盘口与最近成交）与交易包（下单区、底部页签、风险条）填。
import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { useBreakpoint } from '../../shared/hooks/useBreakpoint'
import { Button, Tabs } from '../../shared/ui'
import { useTradePage, type MobileTab } from './TradePageContext'

export interface TradeSlots {
  ticker: ReactNode
  chart: ReactNode
  book: ReactNode
  orderForm: ReactNode
  bottom: ReactNode
  risk: ReactNode
}

export function TradeLayout({ ticker, chart, book, orderForm, bottom, risk }: TradeSlots) {
  const { t } = useTranslation()
  const narrow = useBreakpoint() === 'narrow'
  const { mobileTab, setMobileTab, requestSide } = useTradePage()
  return (
    // 手机上所有格子都保持挂载、只隐藏不在当前分区的：切分区不丢已填的表单，也不重建图表
    <div className="trade" data-testid="trade-layout" data-mobile-tab={narrow ? mobileTab : undefined}>
      <div className="trade-slot trade-ticker" aria-label={t('tradePage.slotTicker')}>{ticker}</div>
      <div className="trade-slot trade-chart">{chart}</div>
      <div className="trade-slot trade-book">{book}</div>
      <div className="trade-slot trade-form">{orderForm}</div>
      <div className="trade-slot trade-bottom">{bottom}</div>
      <div className="trade-slot trade-risk">{risk}</div>
      {narrow && (
        <div className="trade-mobile-bar">
          <Tabs<MobileTab>
            variant="segment"
            label={t('tradePage.mobileTabs')}
            value={mobileTab}
            onChange={setMobileTab}
            items={[
              { value: 'chart', label: t('tradePage.tabChart') },
              { value: 'book', label: t('tradePage.tabBook') },
              { value: 'order', label: t('tradePage.tabOrder') },
              { value: 'positions', label: t('tradePage.tabPositions') },
            ]}
          />
          <div className="trade-mobile-actions">
            <Button variant="buy" size="lg" wide onClick={() => requestSide('SIDE_BUY')}>{t('tradePage.buy')}</Button>
            <Button variant="sell" size="lg" wide onClick={() => requestSide('SIDE_SELL')}>{t('tradePage.sell')}</Button>
          </div>
        </div>
      )}
    </div>
  )
}
