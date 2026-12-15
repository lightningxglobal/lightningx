// 资产与记录包的页面入口。路由表（app/routes.tsx）从这里取页面组件；本包只替换这里的实现，不改路由表。
// 引入 ./mock 是为了让 ?mock-assets=1 在页面载入时就生效（只在开发服务器里，见 mock.tsx）。
import './mock'

export { FuturesPnlPage } from './FuturesPnlPage'
export { AssetsPage } from './AssetsPage'
export { HistoryFillsPage } from './HistoryFills'
export { HistoryLedgerPage } from './HistoryLedger'
export { HistoryOrdersPage } from './HistoryOrders'
