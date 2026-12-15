"""Generate the Beacon order dashboard on stdout. Datasource UID: beacon-vm."""

import json

SOURCE = {"type": "prometheus", "uid": "beacon-vm"}
PERCENTILES = [("p50", "P50"), ("p90", "P90"), ("p99", "P99"), ("p999", "P99.9")]
GW = "ExchangeGateway.On"
OMS = "ExchangeOms.On"
ENG = "ExchangeEngine.On"
ACK = (GW + "WsRecv", GW + "AckWritten")
UPDATE = (GW + "WsRecv", GW + "WsWritten")


def query(start, end, pct=None):
    metric = "latency_us" if pct else "latency_count"
    labels = [
        'scenario="ExchangeOrderTimings"', 'group="exch.EXCHANGE"',
        f'from_milestone="{start}"', f'to_milestone="{end}"', 'outlier_category=""',
    ]
    if pct:
        labels.append(f'percentile="{pct}"')
    return metric + "{" + ",".join(labels) + "}"


def graph(index, title, lines, description="", count=False):
    return {
        "id": index + 1, "type": "timeseries", "title": title,
        "description": description, "datasource": SOURCE,
        "gridPos": {"x": 12 * (index % 2), "y": 9 * (index // 2), "w": 12, "h": 9},
        "fieldConfig": {"defaults": {
            "unit": "short" if count else "suffix: µs", "min": 0, "decimals": 0,
            "custom": {"lineWidth": 2, "fillOpacity": 5, "spanNulls": False},
        }, "overrides": []},
        "options": {
            "legend": {"displayMode": "table", "placement": "bottom",
                       "calcs": ["lastNotNull", "max"], "showLegend": True},
            "tooltip": {"mode": "multi", "sort": "desc"},
        },
        "targets": [
            {"refId": chr(65 + i), "expr": expr, "legendFormat": label,
             "range": True, "instant": False, "interval": "5s", "datasource": SOURCE}
            for i, (label, expr) in enumerate(lines)
        ],
    }


def dashboard():
    written = "写完指网关完成 WebSocket 写入，不含客户端网络和处理时间。"
    parallel = "两条线路并行，均从 OMS 收到委托开始计时，不保证 ACK 先发。"
    rows = [
        ("E2E · 网关收到委托 → 网关写完 ACK", *ACK, written),
        ("E2E · 网关收到委托 → 网关写完首条 OrderUpdate", *UPDATE, written),
        ("网关收到委托 → 网关发给 OMS 完毕", GW+"WsRecv", GW+"OmsSent", "含网关内部排队。"),
        ("OMS 收到委托 → OMS 发 ACK 给网关完毕", OMS+"CmdRecv", OMS+"AckSent", parallel),
        ("网关收到 ACK → 网关写完 ACK", GW+"AckRecv", GW+"AckWritten", written),
        ("OMS 收到委托 → OMS 发给撮合完毕", OMS+"CmdRecv", OMS+"EngineSent", parallel),
        ("撮合收到委托 → 撮合发完首条 OrderUpdate", ENG+"OrderRecv", ENG+"FirstUpdateSent",
         "首条 Aeron OrderUpdate，成交时可能是仅发给 OMS 的 TakerExecution 明细。"),
        ("撮合收到委托 → 撮合发完本单状态回报", ENG+"OrderRecv", ENG+"UpdateSent",
         "排除 TakerExecution 明细，计至本单状态发布成功。"),
        ("OMS 收到本单状态 → OMS 转发给网关完毕", OMS+"UpdateRecv", OMS+"ReplySent",
         "从 OMS 取到状态帧开始，包含内部队列、账户处理和回报发送。"),
        ("网关收到 OrderUpdate → 网关写完 OrderUpdate", GW+"ReplyRecv", GW+"WsWritten", written),
        ("网关发完委托 → OMS 收到委托", GW+"OmsSent", OMS+"CmdRecv", ""),
        ("OMS 发完委托 → 撮合收到委托", OMS+"EngineSent", ENG+"OrderRecv", ""),
        ("OMS 发完 ACK → 网关收到 ACK", OMS+"AckSent", GW+"AckRecv", ""),
        ("撮合发完本单状态 → OMS 收到本单状态", ENG+"UpdateSent", OMS+"UpdateRecv", ""),
        ("OMS 发完 OrderUpdate → 网关收到 OrderUpdate", OMS+"ReplySent", GW+"ReplyRecv", ""),
    ]
    panels = [
        graph(i, title, [(label, query(a, b, pct)) for pct, label in PERCENTILES],
              note + f"  {a} → {b}")
        for i, (title, a, b, note) in enumerate(rows)
    ]
    panels.append(graph(len(rows), "网关收单 → 写完对应回报 · 每窗口样本数", [
        ("网关收到委托 → 写完 ACK", query(*ACK)),
        ("网关收到委托 → 写完首条 OrderUpdate", query(*UPDATE)),
    ], count=True))
    return {
        "uid": "lx-order-timings", "title": "LightningX · 单笔委托时延",
        "description": "单笔 place_order。每条路径独立计时，各段分位数不能相加。" + written,
        "schemaVersion": 40, "timezone": "browser", "refresh": "5s",
        "time": {"from": "now-5m", "to": "now-5s"}, "panels": panels,
    }


if __name__ == "__main__":
    print(json.dumps(dashboard(), ensure_ascii=False, indent=2))
