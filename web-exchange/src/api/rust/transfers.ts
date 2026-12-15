import { read, currentUser } from './http'
import type { TransferStatus } from '../quota'
import type { TransferDirection, TransferResult } from '../transfer'
import { transferStatus } from './account'

function key(token: string) {
  return 'lx-pending-transfer-' + currentUser(token)
}
function result(token: string, id: string, state: string): TransferStatus {
  const status = state === 'done' ? 'completed' : state === 'rejected' ? 'not_executed' : 'pending'
  if (status !== 'pending' && sessionStorage.getItem(key(token)) === id) sessionStorage.removeItem(key(token))
  return { requestId: id, status, pollAfterMs: status === 'pending' ? 750 : null, errCode: null, validUntilNs: null }
}
export async function checkTransfer(token: string, id: string) {
  return result(token, id, await transferStatus(token, id))
}
export async function move(
  token: string,
  direction: TransferDirection,
  asset: string,
  amount: string,
  id: string,
): Promise<TransferResult> {
  if (asset !== 'USDT') throw new Error('Unsupported asset')
  const pending = sessionStorage.getItem(key(token))
  if (pending) {
    const state = await checkTransfer(token, pending)
    if (pending !== id) throw new Error('Check previous transfer: ' + pending + ' ' + state.status)
    return { status: state, acctSeq: null, duplicate: true }
  }
  sessionStorage.setItem(key(token), id)
  const response = await read<{ status: string }>('transfers', token, {
    amount,
    direction: direction === 'in' ? 'to_trading' : 'to_funding',
    client_transfer_id: id,
  })
  return { duplicate: false, status: result(token, id, response.status), acctSeq: null }
}
