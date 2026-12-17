import { checkBootstrapPayload } from '../instruments/bootstrapForm.ts'
import { checkDelistPayload, checkListPayload, scaleOf } from '../instruments/listForm.ts'
import { riskCodes } from '../instruments/riskForm.ts'
import { riskEditCodes } from '../instruments/riskEdit.ts'
import { checkUpdatePayload } from '../instruments/updateForm.ts'
import type { SymbolRow } from '../../api/types.ts'
import type { ActionId } from './actions.ts'
import { matcherInstrumentId, sysFields } from './actionsWrite.ts'
import type { DangerFormState } from './useDangerousAction.ts'
import { assetScaleOf, checkAmount, checkAsset, checkOptionalAccount, checkPrice, checkRequestId, checkSysAcct, priceScaleOf } from './writeChecks.ts'

// 价格／资金／系统账户三页的表单问题（交给 useDangerousAction 的 extraCheck）。返回码是 writeForm.errors.<码>。
// 其余操作（交易控制、账户、访问控制）不归这里管，返回空。
const pstr = (f: DangerFormState, k: string): string => (typeof f.payload[k] === 'string' ? (f.payload[k] as string) : '')

// 0..15 的十进制整数字符串（小到可用 BigInt 比较，格式先由正则卡住）。
export const isTierValue = (s: string): boolean => /^(0|[1-9][0-9]?)$/.test(s) && BigInt(s) <= 15n

export function writeExtraCheck(id: ActionId, f: DangerFormState, instruments: readonly SymbolRow[], assetCodes?: readonly string[]): string[] {
  const out: string[] = []
  const push = (c: string | null) => {
    if (c) out.push(c)
  }
  switch (id) {
    case 'overrideMark':
    case 'setMark':
    case 'setSettlement':
      push(checkPrice(pstr(f, 'price'), priceScaleOf(instruments, f.instrument)))
      break
    case 'adjustLedger':
      push(checkAsset(pstr(f, 'asset')))
      if (!['trading', 'funding'].includes(pstr(f, 'bucket'))) out.push('bucket_required')
      push(checkAmount(pstr(f, 'amount'), assetScaleOf(instruments, pstr(f, 'asset')), true))
      break
    case 'adjustInsurance':
      push(checkAsset(pstr(f, 'asset')))
      push(checkAmount(pstr(f, 'amount'), assetScaleOf(instruments, pstr(f, 'asset')), true))
      break
    case 'releaseRestricted':
      push(checkAsset(pstr(f, 'asset')))
      push(checkAmount(pstr(f, 'amount'), assetScaleOf(instruments, pstr(f, 'asset')), false))
      break
    case 'closeFundsRequest':
      push(checkRequestId(pstr(f, 'request_id')))
      push(checkOptionalAccount(pstr(f, 'account')))
      break
    case 'retryLiquidation':
      // 合约号：0（全仓池）或 1–4294967295 的十进制整数
      if (!/^(0|[1-9][0-9]{0,9})$/.test(f.instrument) || BigInt(f.instrument) > 4294967295n) out.push('retry_instrument_invalid')
      break
    case 'pinTier':
      // 目标等级：0..15 的十进制整数字符串（不带前导零），不经 Number／parseInt
      if (pstr(f, 'tier') === '') out.push('tier_required')
      else if (!isTierValue(pstr(f, 'tier'))) out.push('tier_invalid')
      break
    case 'bootstrapCatalog':
      out.push(...checkBootstrapPayload(f.payload))
      break
    case 'registerInstrumentAsset': {
      const code = pstr(f, 'code')
      const scale = pstr(f, 'amount_scale')
      if (!/^[A-Z][A-Z0-9_]{0,15}$/.test(code)) out.push(code === '' ? 'asset_code_required' : 'asset_code_invalid')
      if (scaleOf(scale) === null) out.push(scale === '' ? 'asset_scale_required' : 'asset_scale_invalid')
      break
    }
    case 'registerInstrument':
      out.push(...checkListPayload(f.payload, assetCodes))
      break
    case 'listInstrument':
      out.push(...riskCodes(f.payload))
      break
    case 'updateInstrument':
      out.push(...checkUpdatePayload(f.payload))
      break
    case 'updateInstrumentRisk':
      out.push(...riskEditCodes(f.payload))
      break
    case 'delistInstrument':
      out.push(...checkDelistPayload(f.payload))
      break
    case 'addMatcherInstrument':
      if (matcherInstrumentId(f) === null) out.push('matcher_id_invalid')
      break
    case 'adjudicateRegression':
      if (pstr(f, 'action') !== 'handled' && pstr(f, 'action') !== 'false_alarm') out.push('adjudicate_action_invalid')
      // 备注可省略；有就是 1–128 个字符、无控制字符（与后端一致）
      if (pstr(f, 'note') !== '' && (Array.from(pstr(f, 'note')).length > 128 || Array.from(pstr(f, 'note')).some((c) => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127))) out.push('adjudicate_note_invalid')
      break
    case 'openSystemAccount':
      out.push(...checkSysAcct(sysFields(f)))
      break
    default:
      break
  }
  return out
}
