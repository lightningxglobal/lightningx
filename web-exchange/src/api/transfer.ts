import {rust} from './rust/http'
import {move} from './rust/transfers'
// 资金账户与交易账户互转（契约：openapi 的 transfer／transfer-out，需要 user-command 能力）。
// amount 是十进制字符串，不经过 number；幂等键由调用方给（同一次提交的重试用同一个键）。
import { V1 } from '../apiPaths'
import { parseFixed } from '../shared/format/fixed'
import { request } from './client'
import { transferStatusFromWire, type TransferStatus } from './quota'

export type TransferDirection = 'in' | 'out'

export interface TransferResult {
  /** true = 同一个键的重放，上次已经生效。 */
  duplicate: boolean
  /** 这条命令之后的账户事件序号（读后写水位）：重取余额时带 min_acct_seq。部署了资金发送方时应答是 TransferStatus，没有它，是 null。 */
  acctSeq: bigint | null
  /**
   * 部署了资金发送方（M17）时的结果：pending（202，结果确认中，不是失败，不要重复提交，按 pollAfterMs 读 /transfer/status）、
   * completed（200）等；没有资金发送方时是 null（应答是 UserCommandResponse）。
   */
  status: TransferStatus | null
}

/** in：资金账户 → 交易账户；out：交易账户 → 资金账户。 */
export async function transfer(token: string, direction: TransferDirection, asset: string, amount: string, idempotencyKey: string): Promise<TransferResult> {
  if(rust) return move(token,direction,asset,amount,idempotencyKey)
  const opts = { token, body: { asset, amount }, idempotencyKey }
  const raw = direction === 'in' ? await request('POST', `${V1}/transfer`, opts) : await request('POST', `${V1}/transfer-out`, opts)
  const o = typeof raw === 'object' && raw !== null ? (raw as Record<string, unknown>) : {}
  // 两种应答形状：TransferStatus（有 status）与 UserCommandResponse（有 duplicate、acct_seq）
  if (Object.hasOwn(o, 'status')) return { duplicate: false, acctSeq: null, status: transferStatusFromWire(o) }
  if (typeof o['duplicate'] !== 'boolean') throw new Error('划转应答缺 duplicate')
  if (typeof o['acct_seq'] !== 'string') throw new Error('划转应答缺 acct_seq')
  return { duplicate: o['duplicate'], acctSeq: parseFixed(o['acct_seq']), status: null }
}
