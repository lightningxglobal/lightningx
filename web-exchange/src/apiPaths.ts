// The one place the web client's REST and WebSocket path prefix lives (G1). It must equal
// apipath.Prefix in internal/gateway/apipath (a Go spec reads this literal and compares them).
export const API_PREFIX = '/api'
export const V1 = `${API_PREFIX}/v1`
// Public market data (REST and the market-data WebSocket) lives under /api/v1/market.
export const MARKET = `${V1}/market`
