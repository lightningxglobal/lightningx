import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from 'react'
import { Toast as RToast } from 'radix-ui'
import { useTranslation } from 'react-i18next'
import { cx } from './cx'
import { Icon, type IconName } from './Icon'

/** 轻提示的种类：成交、被拒、撤单各有区分（6.7），每种有自己的图标，不只靠颜色。 */
export type ToastKind = 'info' | 'success' | 'error' | 'fill' | 'reject' | 'cancel'

export interface ToastInput {
  kind: ToastKind
  title: string
  description?: ReactNode
}

interface ToastEntry extends ToastInput {
  id: number
  open: boolean
}

const ICON: Record<ToastKind, IconName> = { info: 'info', success: 'check', error: 'warn', fill: 'check', reject: 'ban', cancel: 'x' }

const ToastContext = createContext<((t: ToastInput) => void) | null>(null)

/** 发一条轻提示：`const toast = useToast(); toast({ kind: 'fill', title: … })`。 */
export function useToast(): (t: ToastInput) => void {
  const push = useContext(ToastContext)
  if (push === null) throw new Error('useToast must be used inside <ToastProvider>')
  return push
}

const DURATION_MS = 5000
const MAX_VISIBLE = 4

export function ToastProvider({ children }: { children: ReactNode }) {
  const { t } = useTranslation()
  const [items, setItems] = useState<ToastEntry[]>([])
  const nextId = useRef(1)
  const push = useCallback((input: ToastInput) => {
    const id = nextId.current++
    setItems((prev) => [...prev.slice(-(MAX_VISIBLE - 1)), { ...input, id, open: true }])
  }, [])
  const close = (id: number) => setItems((prev) => prev.filter((x) => x.id !== id))
  const value = useMemo(() => push, [push])
  return (
    <ToastContext.Provider value={value}>
      <RToast.Provider label={t('toast.region')} duration={DURATION_MS} swipeDirection="right">
        {children}
        {items.map((x) => (
          <RToast.Root
            key={x.id}
            className={cx('ui-toast', `ui-toast-${x.kind}`)}
            // 被拒与出错要立刻读出；其余不打断读屏
            type={x.kind === 'error' || x.kind === 'reject' ? 'foreground' : 'background'}
            onOpenChange={(open) => { if (!open) close(x.id) }}
          >
            <Icon name={ICON[x.kind]} className="ui-toast-icon" />
            <div className="ui-toast-text">
              <RToast.Title className="ui-toast-title">{x.title}</RToast.Title>
              {x.description !== undefined && <RToast.Description className="ui-toast-desc">{x.description}</RToast.Description>}
            </div>
            <RToast.Close className="ui-btn ui-btn-ghost ui-btn-icon ui-btn-sm" aria-label={t('action.dismiss')}>
              <Icon name="x" />
            </RToast.Close>
          </RToast.Root>
        ))}
        <RToast.Viewport className="ui-toast-viewport" label={t('toast.region')} />
      </RToast.Provider>
    </ToastContext.Provider>
  )
}
