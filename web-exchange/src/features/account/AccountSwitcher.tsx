// 顶栏的交易账户切换位：点「当前账户」弹出下拉，列出名下全部交易账户（名称、编号、类型、当前勾选），
// 可「新建交易账号」「管理账户」。没有账户列表来源时仍是原来那个静态标签、不可点。
// 手机上这个槽位隐藏，同样的条目并入用户菜单（useAccountMenuEntries）。
import { forwardRef, useEffect, type ButtonHTMLAttributes } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { PATHS } from '../../app/paths'
import { describeError } from '../../shared/errors/errors'
import { Icon, Menu, Tag, useToast, type MenuEntry } from '../../shared/ui'
import { CreateTradingAccountDialog } from './CreateTradingAccount'
import { useTradingAccounts } from './tradingAccounts'
import type { SubAccount } from '../../api/subaccounts'

/** 账户在界面上的名字：主账户叫「主账户」，其余用备注名，没有备注就用编号。 */
export function useAccountName(): (a: SubAccount) => string {
  const { t } = useTranslation('account')
  return (a) => (a.isMain ? t('trading.mainName') : (a.label ?? `#${a.id}`))
}

/** 切换并给出结果提示（成功、失败各一条）：下拉、管理页、新建后的「立即切换」共用。 */
export function useSwitchAccount(): (id: string) => Promise<void> {
  const { t } = useTranslation('account')
  const ta = useTradingAccounts()
  const nameOf = useAccountName()
  const toast = useToast()
  return async (id) => {
    if (id === ta.currentId || ta.switching) return
    const target = ta.list.find((a) => a.id === id)
    const err = await ta.switchTo(id)
    if (err === null) toast({ kind: 'success', title: t('trading.switched', { name: target === undefined ? id : nameOf(target) }) })
    else toast({ kind: 'error', title: t('trading.switchFailed'), description: describeError(err).message })
  }
}

/** 下拉与用户菜单共用的条目：账户单选组、新建、管理。列表不可用时是空数组。 */
export function useAccountMenuEntries(): MenuEntry[] {
  const { t } = useTranslation('account')
  const ta = useTradingAccounts()
  const nameOf = useAccountName()
  const navigate = useNavigate()
  const switchAccount = useSwitchAccount()
  if (ta.state !== 'available') return []
  const onSwitch = (id: string) => void switchAccount(id)
  return [
    {
      kind: 'radio',
      label: t('trading.menuLabel'),
      value: ta.currentId ?? '',
      onChange: onSwitch,
      options: ta.list.map((a) => ({
        value: a.id,
        label: (
          <span className="acct-switch-opt">
            <span className="acct-switch-name">{nameOf(a)}</span>
            <span className="muted num">{t('trading.idLabel', { id: a.id })}</span>
            <Tag tone={a.isMain ? 'accent' : 'neutral'}>{a.isMain ? t('trading.kind.main') : t('trading.kind.sub')}</Tag>
          </span>
        ),
      })),
    },
    { kind: 'separator' },
    { kind: 'item', label: ta.full ? t('trading.newAccountFull') : t('trading.newAccount'), disabled: ta.full, onSelect: () => ta.setCreateOpen(true) },
    { kind: 'item', label: t('trading.manage'), onSelect: () => void navigate(PATHS.tradingAccounts) },
  ]
}

const SwitcherButton = forwardRef<HTMLButtonElement, ButtonHTMLAttributes<HTMLButtonElement> & { text: string }>(function SwitcherButton({ text, ...rest }, ref) {
  return (
    <button ref={ref} type="button" className="ui-btn ui-btn-ghost ui-btn-md app-account-slot app-account-trigger" {...rest}>
      <Icon name="user" />
      <span className="app-user-name" data-testid="account-name">{text}</span>
      <Icon name="chevronDown" />
    </button>
  )
})

export function AccountSwitcher() {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const ta = useTradingAccounts()
  const current = useCurrentAccount()
  const nameOf = useAccountName()
  const entries = useAccountMenuEntries()
  const toast = useToast()
  // 服务端不认本标签页遗留的所选账户（页面刷新后恢复会话时）：已经回到主账户，提示一次
  useEffect(() => {
    if (!ta.dropped) return
    toast({ kind: 'info', title: t('trading.accountDropped') })
    ta.ackDropped()
  }, [ta, toast, t])
  const active = ta.state === 'available' ? ta.list.find((a) => a.id === ta.currentId) : undefined
  if (ta.selectedId !== null && active === undefined) {
    // 令牌属于所选账户，但列表没读到（或不含它）：按编号显示、不写「主账户」；读失败时给重试
    return (
      <>
        <span className="app-account-slot" aria-label={tc('nav.currentAccount')} data-testid="account-slot">
          <Icon name="user" />
          <span className="app-user-name" data-testid="account-name">{t('trading.accountById', { id: ta.selectedId })}</span>
          {ta.state === 'error' && <button type="button" className="ui-link" onClick={ta.reload}>{tc('action.retry')}</button>}
        </span>
        {ta.state === 'available' && <CreateTradingAccountDialog />}
      </>
    )
  }
  if (ta.state !== 'available' || active === undefined) {
    // 没有账户列表来源（或还没认出当前账户）：保持原来的静态标签，不可点；有列表时新建对话框仍要能用（管理页的「新建」）
    return (
      <>
        <span className="app-account-slot" aria-label={tc('nav.currentAccount')} data-testid="account-slot">
          <Icon name="user" />
          <span className="app-user-name">{current?.name ?? tc('nav.mainAccount')}</span>
        </span>
        {ta.state === 'available' && <CreateTradingAccountDialog />}
      </>
    )
  }
  return (
    <>
      <Menu trigger={<SwitcherButton text={ta.switching ? t('trading.switching') : nameOf(active)} aria-label={t('trading.switcher')} disabled={ta.switching} aria-busy={ta.switching} data-testid="account-slot" />} entries={entries} align="end" />
      <CreateTradingAccountDialog />
    </>
  )
}
