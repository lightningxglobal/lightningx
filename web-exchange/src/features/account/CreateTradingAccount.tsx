// 新建交易账号对话框：备注名（可空）、幂等键、上限 20（含主账户）满额就不给表单。顶栏与管理页共用这一个（状态在 tradingAccounts.tsx）。
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import type { SubAccount } from '../../api/subaccounts'
import { MAX_TRADING_ACCOUNTS } from '../../api/subaccounts'
import { Button, Notice } from '../../shared/ui'
import { LockDialog } from './common'
import { OpBody } from './OpForm'
import { useSwitchAccount } from './AccountSwitcher'
import { useTradingAccounts } from './tradingAccounts'

function Body({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation('account')
  const ta = useTradingAccounts()
  const switchAccount = useSwitchAccount()
  const [made, setMade] = useState<SubAccount | null>(null)
  if (ta.full && made === null) return <Notice kind="warn">{t('trading.create.full', { max: MAX_TRADING_ACCOUNTS })}</Notice>
  return (
    <OpBody
      testId="create-trading-account"
      intro={<p className="muted">{t('trading.create.description')}</p>}
      fields={[{ name: 'label', label: t('trading.create.name'), optional: true, hint: t('trading.create.nameHint'), check: (v) => (Array.from(v).length > 32 || v.trim() === '' ? t('trading.create.nameLength') : undefined) }]}
      submitLabel={t('trading.create.submit')}
      requiredMessage={t('validate.required')}
      scenarios={{ 6002: t('trading.create.conflict') }}
      run={async (v, key) => { setMade(await ta.create((v['label'] ?? '').trim(), key)) }}
      successMessage={t('trading.create.done')}
      afterSuccess={made === null ? undefined : (
        <Button size="sm" variant="primary" onClick={() => { onClose(); void switchAccount(made.id) }}>{t('trading.create.switchNow')}</Button>
      )}
      onClose={onClose}
    />
  )
}

export function CreateTradingAccountDialog() {
  const { t } = useTranslation('account')
  const ta = useTradingAccounts()
  return (
    <LockDialog open={ta.createOpen} onOpenChange={ta.setCreateOpen} title={t('trading.create.title')}>
      <Body onClose={() => ta.setCreateOpen(false)} />
    </LockDialog>
  )
}
