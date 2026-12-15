// 开发用的账户模拟数据层的开关与登记。
// 打开方式（只在开发服务器里有效，生产构建里整段被摇掉）：
//   1. 环境变量 VITE_MOCK_ACCOUNT=1 启动 Vite；或者
//   2. 不重启：打开任一地址时带上 ?mock-account=1（如 /login?mock-account=1），之后在站内跳转一直有效，
//      整页刷新要再带一次（不写任何存储，刷新后模拟数据本来就重置）。
// 打开后：fetch 外壳（api/mockFetch.ts）里登记了账户路由组，应用外壳的「模拟数据」条（app/shell/MockBar）里多一项，
// 带「模拟信箱」按钮。
import { useState, useSyncExternalStore } from 'react'
import { useTranslation } from 'react-i18next'
import { installAccountMock, MOCK_ACCOUNTS, MOCK_CODE, mockMails, subscribeMock } from '../../api/accountMock'
import { registerMockBadge } from '../../app/shell/mockRegistry'
import { i18n } from '../../shared/i18n'
import { Button, Dialog } from '../../shared/ui'

function requested(): boolean {
  if (import.meta.env['VITE_BACKEND'] !== 'reference') return false
  if (!import.meta.env.DEV || typeof window === 'undefined') return false
  return import.meta.env['VITE_MOCK_ACCOUNT'] === '1' || new URLSearchParams(window.location.search).get('mock-account') === '1'
}

let on = false
let removers: (() => void)[] = []

const info = (): string => i18n.t('account:mock.body', { accounts: MOCK_ACCOUNTS.join(' / '), password: 'password1', code: MOCK_CODE })

/** 「模拟信箱」按钮与它的对话框：示范账户说明与模拟邮件。 */
function MockMailbox() {
  const { t } = useTranslation('account')
  const mails = useSyncExternalStore(subscribeMock, mockMails, mockMails)
  const [open, setOpen] = useState(false)
  return (
    <>
      <Button size="sm" variant="ghost" onClick={() => setOpen(true)}>{t('mock.mailbox')}{mails.length > 0 ? ` (${mails.length})` : ''}</Button>
      <Dialog open={open} onOpenChange={setOpen} title={t('mock.mailbox')} description={info()}>
        {mails.length === 0
          ? <p className="muted">{t('mock.noMail')}</p>
          : <ul className="acct-mock-mails" aria-label={t('mock.mailbox')}>{mails.map((m) => <li key={m.id}>{t(`mock.mail.${m.kind}`, { to: m.to, code: m.code })}</li>)}</ul>}
      </Dialog>
    </>
  )
}

/** 打开模拟层（幂等）。 */
export function enableMock(opts: { delayMs?: number } = {}): void {
  if (!import.meta.env.DEV) return
  disableMock()
  removers = [installAccountMock(opts), registerMockBadge({ id: 'account', title: () => i18n.t('account:mock.title'), info, Extra: MockMailbox })]
  on = true
}

/** 关掉模拟层（测试用）。 */
export function disableMock(): void {
  for (const r of removers) r()
  removers = []
  on = false
}

export const isMock = (): boolean => on

if (import.meta.env.DEV && requested()) enableMock()

/** 后端没开这项能力时的开发提示：告诉开发者怎么看模拟界面。 */
export function MockHint({ trading = false }: { trading?: boolean }) {
  const { t } = useTranslation('account')
  if (import.meta.env['VITE_BACKEND'] !== 'reference' || !import.meta.env.DEV || (on && !trading)) return null
  return <p className="muted">{trading ? t('mock.hintTrading') : t('mock.hint')}</p>
}
