import { useRef, type ReactNode } from 'react'
import { AlertDialog, Dialog as RDialog, DropdownMenu, Popover, Tooltip as RTooltip } from 'radix-ui'
import { useTranslation } from 'react-i18next'
import { Button, IconButton } from './Button'
import { cx } from './cx'
import { Icon } from './Icon'

export interface DialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description?: ReactNode
  headerAction?: ReactNode
  children?: ReactNode
  /** 底部按钮区。 */
  footer?: ReactNode
  /** 上锁（正显示一次性秘密、请求进行中）：右上角关闭按钮禁用；Esc 与遮罩由调用方拦。 */
  locked?: boolean
}

/** 弹窗：焦点留在弹窗内、Esc 关闭、关闭后焦点回到触发处（6.7），由行为库给出。 */
export function Dialog({ open, onOpenChange, title, description, headerAction, children, footer, locked = false }: DialogProps) {
  const { t } = useTranslation()
  const close = <RDialog.Close asChild><IconButton icon="x" label={t('action.close')} size="sm" disabled={locked} /></RDialog.Close>
  return (
    <RDialog.Root open={open} onOpenChange={onOpenChange}>
      <RDialog.Portal>
        <RDialog.Overlay className="ui-overlay" />
        <RDialog.Content className="ui-dialog" {...(description === undefined ? { 'aria-describedby': undefined } : {})}>
          <header className="ui-dialog-head">
            <RDialog.Title className="ui-dialog-title">{title}</RDialog.Title>
            {headerAction === undefined ? close : <div className="ui-dialog-actions">{headerAction}{close}</div>}
          </header>
          {description !== undefined && <RDialog.Description className="ui-dialog-desc">{description}</RDialog.Description>}
          {children !== undefined && <div className="ui-dialog-body">{children}</div>}
          {footer !== undefined && <footer className="ui-dialog-foot">{footer}</footer>}
        </RDialog.Content>
      </RDialog.Portal>
    </RDialog.Root>
  )
}

/** 点击问号查看说明。内容留在触发按钮所在的弹窗内。 */
export function HelpPopover({ title, children }: { title: string; children: ReactNode }) {
  const { t } = useTranslation()
  return (
    <Popover.Root>
      <Popover.Trigger asChild>
        <Button className="ui-help-trigger" variant="ghost" size="sm" aria-label={title} title={title}>?</Button>
      </Popover.Trigger>
      <Popover.Content className="ui-popover ui-help" align="end" sideOffset={6} collisionPadding={12} aria-label={title}>
        <div className="ui-help-head">
          <h3>{title}</h3>
          <Popover.Close asChild><IconButton icon="x" label={t('action.close')} size="sm" /></Popover.Close>
        </div>
        {children}
      </Popover.Content>
    </Popover.Root>
  )
}

export interface ConfirmDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  /** 写明后果（6.7）：确认之后会发生什么。 */
  children: ReactNode
  confirmLabel: string
  cancelLabel?: string
  /**
   * 不可逆操作（冻结账户、停用验证器）：确认按钮用危险色，且**不是默认焦点**——打开时焦点在「取消」上，
   * 回车不会误触发。普通确认（下单、划转）默认焦点在确认按钮上。
   */
  danger?: boolean
  /** 确认进行中：按钮进入等待态，弹窗不关。 */
  pending?: boolean
  onConfirm: () => void
}

/** 确认弹窗（版式模板之一）。点遮罩不会关闭，必须明确选一个。 */
export function ConfirmDialog({ open, onOpenChange, title, children, confirmLabel, cancelLabel, danger = false, pending = false, onConfirm }: ConfirmDialogProps) {
  const { t } = useTranslation()
  const confirmRef = useRef<HTMLButtonElement>(null)
  const cancelRef = useRef<HTMLButtonElement>(null)
  return (
    <AlertDialog.Root open={open} onOpenChange={onOpenChange}>
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="ui-overlay" />
        <AlertDialog.Content
          className="ui-dialog"
          // 确认进行中：Esc 也不能关（取消按钮已禁用），结果出来之前弹窗留着
          onEscapeKeyDown={(e) => { if (pending) e.preventDefault() }}
          onOpenAutoFocus={(e) => {
            e.preventDefault()
            ;(danger ? cancelRef : confirmRef).current?.focus()
          }}
        >
          <header className="ui-dialog-head">
            <AlertDialog.Title className="ui-dialog-title">{title}</AlertDialog.Title>
          </header>
          <AlertDialog.Description asChild><div className="ui-dialog-body">{children}</div></AlertDialog.Description>
          <footer className="ui-dialog-foot">
            <AlertDialog.Cancel asChild><Button ref={cancelRef} disabled={pending}>{cancelLabel ?? t('action.cancel')}</Button></AlertDialog.Cancel>
            {/* 不用 AlertDialog.Action：它一点就关，而确认往往要等服务端应答 */}
            <Button ref={confirmRef} variant={danger ? 'danger' : 'primary'} loading={pending} onClick={onConfirm}>{confirmLabel}</Button>
          </footer>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  )
}

/** 悬停或聚焦时的补充说明（全值、UTC 时间）。 */
export function Tooltip({ content, children }: { content: ReactNode; children: ReactNode }) {
  return (
    <RTooltip.Root>
      <RTooltip.Trigger asChild>{children}</RTooltip.Trigger>
      <RTooltip.Portal>
        <RTooltip.Content className="ui-tooltip" sideOffset={4}>{content}</RTooltip.Content>
      </RTooltip.Portal>
    </RTooltip.Root>
  )
}

export const TooltipProvider = RTooltip.Provider

export type MenuEntry =
  | { kind: 'item'; label: ReactNode; onSelect: () => void; danger?: boolean; disabled?: boolean }
  | { kind: 'separator' }
  | { kind: 'label'; label: ReactNode }
  | { kind: 'radio'; label: string; value: string; onChange: (value: string) => void; options: readonly { value: string; label: ReactNode }[] }
  | { kind: 'check'; label: ReactNode; checked: boolean; onChange: (checked: boolean) => void }

/** 下拉菜单（顶栏的用户菜单、偏好设置）。trigger 必须是能接收 ref 的按钮。 */
export function Menu({ trigger, entries, align = 'end' }: { trigger: ReactNode; entries: readonly MenuEntry[]; align?: 'start' | 'end' }) {
  return (
    <DropdownMenu.Root>
      <DropdownMenu.Trigger asChild>{trigger}</DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content className="ui-popover ui-menu" align={align} sideOffset={4}>
          {entries.map((e, i) => {
            switch (e.kind) {
              case 'separator':
                return <DropdownMenu.Separator key={i} className="ui-menu-sep" />
              case 'label':
                return <DropdownMenu.Label key={i} className="ui-menu-label">{e.label}</DropdownMenu.Label>
              case 'item':
                return (
                  <DropdownMenu.Item key={i} className={cx('ui-menu-item', e.danger === true && 'ui-menu-danger')} disabled={e.disabled === true} onSelect={e.onSelect}>
                    {e.label}
                  </DropdownMenu.Item>
                )
              case 'check':
                return (
                  <DropdownMenu.CheckboxItem key={i} className="ui-menu-item" checked={e.checked} onCheckedChange={(v) => e.onChange(v === true)} onSelect={(ev) => ev.preventDefault()}>
                    {e.label}
                    <DropdownMenu.ItemIndicator className="ui-menu-check"><Icon name="check" /></DropdownMenu.ItemIndicator>
                  </DropdownMenu.CheckboxItem>
                )
              case 'radio':
                return (
                  <DropdownMenu.Group key={i}>
                    <DropdownMenu.Label className="ui-menu-label">{e.label}</DropdownMenu.Label>
                    <DropdownMenu.RadioGroup value={e.value} onValueChange={e.onChange}>
                      {e.options.map((o) => (
                        <DropdownMenu.RadioItem key={o.value} value={o.value} className="ui-menu-item" onSelect={(ev) => ev.preventDefault()}>
                          {o.label}
                          <DropdownMenu.ItemIndicator className="ui-menu-check"><Icon name="check" /></DropdownMenu.ItemIndicator>
                        </DropdownMenu.RadioItem>
                      ))}
                    </DropdownMenu.RadioGroup>
                  </DropdownMenu.Group>
                )
            }
          })}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  )
}
