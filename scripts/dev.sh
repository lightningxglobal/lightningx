#!/usr/bin/env bash
set -e
SESSION="lightning"

# 检查 cargo-watch
if ! command -v cargo-watch &>/dev/null; then
  echo "Installing cargo-watch..."
  cargo install cargo-watch
fi

# 如果 session 已存在，直接 attach
if tmux has-session -t "$SESSION" 2>/dev/null; then
  exec tmux attach -t "$SESSION"
fi

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

# 撮合引擎 (Aeron-based, communicates with desk-server via Aeron IPC)
tmux new-session  -d -s "$SESSION" -n engine \
  "cd '$ROOT_DIR' && DATABASE_URL=postgres://user:password@localhost:5432/mydb CATALOG_CONFIG=$(printf %q "$CATALOG_CONFIG") cargo watch -q -w services -w libs -x 'run --bin exchange-engine'; read"

# 柜台服务 (REST + WebSocket API, communicates with engine via Aeron)
tmux new-window   -t "$SESSION" -n desk \
  "cd '$ROOT_DIR' && DATABASE_URL=postgres://user:password@localhost:5432/mydb DESK_PORT=4003 cargo watch -q -w services -w libs -x 'run --bin desk-server'; read"

# 账户服务 (register / login / profile; PostgreSQL only, no Aeron)
tmux new-window   -t "$SESSION" -n account \
  "cd '$ROOT_DIR' && DATABASE_URL=postgres://user:password@localhost:5432/mydb ACCOUNT_PORT=4030 cargo watch -q -w services -w libs -x 'run --bin account-service'; read"
# Set CATALOG_CONFIG to the absolute path of the OMS trading JSON before launch.
tmux new-window   -t "$SESSION" -n query \
  "cd '$ROOT_DIR' && DATABASE_URL=postgres://user:password@localhost:5432/mydb CATALOG_CONFIG=$(printf %q "$CATALOG_CONFIG") QUERY_PORT=4050 cargo watch -q -w services -w libs -x 'run --bin query-service'; read"

# K 线聚合 (writes the klines table; the market gateway warms up from it)
tmux new-window   -t "$SESSION" -n kline \
  "cd '$ROOT_DIR' && DATABASE_URL=postgres://user:password@localhost:5432/mydb CATALOG_CONFIG=$(printf %q "$CATALOG_CONFIG") cargo watch -q -w services -w libs -x 'run --bin kline-service'; read"

# 历史数据服务 (PostgreSQL-backed fallback for the market gateway)
tmux new-window   -t "$SESSION" -n data \
  "cd '$ROOT_DIR' && DATABASE_URL=postgres://user:password@localhost:5432/mydb DATA_PORT=4002 cargo watch -q -w services -w libs -x 'run --bin lightning-data'; read"

# 公共行情网关 (tickers / klines from memory)
tmux new-window   -t "$SESSION" -n market \
  "cd '$ROOT_DIR' && MARKET_DATA_PORT=4010 cargo watch -q -w services -w libs -x 'run --bin market-data-gateway'; read"

# 做市商 (mirrors Binance prices, keeps orderbook liquid)
tmux new-window   -t "$SESSION" -n maker \
  "cd '$ROOT_DIR' && EXCHANGE_URL=http://localhost:4003 cargo watch -q -w tools -w libs -x 'run --bin market-maker'; read"

# 交易机器人 (generates synthetic trading activity)
tmux new-window   -t "$SESSION" -n bot \
  "cd '$ROOT_DIR' && EXCHANGE_URL=http://localhost:4003 cargo watch -q -w tools -w libs -x 'run --bin trade-bot'; read"

# 前端
tmux new-window   -t "$SESSION" -n frontend \
  "cd '$ROOT_DIR/../exchange-frontend' && npm run dev; read"

tmux select-window -t "$SESSION:engine"
exec tmux attach   -t "$SESSION"
