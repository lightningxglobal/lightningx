// 初始化合约目录（POST /api/pri/v1/admin/instruments/bootstrap）的表单内容：一份 JSON 文本（资产、首批合约，编号都显式；外加账户级限制），页面只做形状上的拦截，
// 其余（资产是否被引用、编号是否唯一、十进制与 scale）由目录判断，拒绝词原样展示。纯函数。

// 键入确认的固定词（目录库为空时的一次性操作，没有合约名可键入）。
export const BOOTSTRAP_CONFIRM = 'bootstrap'

// 模板：资产与合约同 scripts/genesis/bootstrap-body.json（常驻栈的首批合约 BTC_USDT 10、ETH_USDT 20）；操作员在文本里改。
// account_limits 是账户级限制（跨合约，必填，只在初始化时写入一次）：max_open_orders＝每个账户跨全部合约的挂单数上限，
// reduce_only_sweep_keys＝一次只减仓清理扫描访问的（账户, 合约）键数；模板的 1000／16 与部署脚本用的 scripts/genesis/risk-input.json 相同。
export const BOOTSTRAP_TEMPLATE = {
  assets: [
    { id: 1, code: 'BTC', amount_scale: 8 },
    { id: 2, code: 'ETH', amount_scale: 8 },
    { id: 3, code: 'USDT', amount_scale: 5 },
  ],
  instruments: [
    { instrument_id: 10, symbol: 'BTC_USDT', product: 'PERPETUAL', payoff: 'LINEAR', base_asset: 'BTC', quote_asset: 'USDT', settle_asset: 'USDT', price_scale: 5, qty_scale: 8, qty_unit: 'BASE_ASSET', tick_size: '0.01', step_size: '0.01', min_qty: '0.01', max_qty_limit: '10000', max_qty_market: '10000', matcher_instance: 1 },
    { instrument_id: 20, symbol: 'ETH_USDT', product: 'PERPETUAL', payoff: 'LINEAR', base_asset: 'ETH', quote_asset: 'USDT', settle_asset: 'USDT', price_scale: 4, qty_scale: 8, qty_unit: 'BASE_ASSET', tick_size: '0.01', step_size: '0.01', min_qty: '0.01', max_qty_limit: '10000', max_qty_market: '10000', matcher_instance: 1 },
  ],
  account_limits: { max_open_orders: 1000, reduce_only_sweep_keys: 16 },
} as const

export const bootstrapTemplateText = (): string => JSON.stringify(BOOTSTRAP_TEMPLATE, null, 2)

export interface BootstrapContent {
  assets: Record<string, unknown>[]
  instruments: Record<string, unknown>[]
  account_limits: Record<string, unknown>
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v)

// 文本 → 内容；不是 JSON、不是 {assets:[...], instruments:[...], account_limits:{...}}（两个非空对象数组加一个对象）、或带了别的键都返回 null。
// account_limits 的两项必须是正整数（取值上限由后端判）。
export function parseBootstrapContent(text: string): BootstrapContent | null {
  let v: unknown
  try {
    v = JSON.parse(text)
  } catch {
    return null
  }
  if (!isObj(v) || Object.keys(v).some((k) => k !== 'assets' && k !== 'instruments' && k !== 'account_limits')) return null
  const { assets, instruments, account_limits } = v
  if (!Array.isArray(assets) || !Array.isArray(instruments) || assets.length === 0 || instruments.length === 0) return null
  if (!assets.every(isObj) || !instruments.every(isObj)) return null
  if (!isObj(account_limits) || Object.keys(account_limits).length !== 2) return null
  for (const k of ['max_open_orders', 'reduce_only_sweep_keys']) {
    const n = account_limits[k]
    if (typeof n !== 'number' || !Number.isInteger(n) || n < 1) return null
  }
  return { assets, instruments, account_limits }
}

// 提交前的问题码（对应 writeForm.errors.*）：文本为空先不报红（按钮禁用已说明）。
export function checkBootstrapPayload(payload: Readonly<Record<string, unknown>> | undefined): string[] {
  const text = typeof payload?.['content'] === 'string' ? (payload['content'] as string) : ''
  if (text.trim() === '') return ['bootstrap_content_required']
  return parseBootstrapContent(text) === null ? ['bootstrap_content_invalid'] : []
}
