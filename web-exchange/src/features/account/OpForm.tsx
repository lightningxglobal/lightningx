// 「填几项、点一下、（先确认）、调一个接口」的表单。三种外壳共用同一个表单体 OpBody：
//   OpDialog（点操作按钮才弹出的对话框，安全中心用）、OpForm（卡片，认证页用）、或直接嵌在别的容器里。
// 提交前先在本地校验（不过就在字段旁说明，不清空已填的内容）；要确认的在同一个对话框里切到确认视图写明后果
// （危险操作的确认视图默认焦点在「取消」，回车不会误触发）；同一份内容的重试复用幂等键，改了内容换新键；
// 成功后清空字段（口令不留在界面里）。
import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { isNotEnabled } from '../../shared/errors/capability'
import { codeOf } from '../../shared/errors/errors'
import { useForm } from '../../shared/hooks/useForm'
import { Button, ErrorNotice, Notice, TextInput, UnavailableState } from '../../shared/ui'
import { LockDialog, useDialogLock, useScenario } from './common'
import { MockHint } from './mock'

export interface FieldSpec {
  name: string
  label: string
  /** 密码类字段用 password；其余 text。 */
  secret?: boolean
  autoComplete?: string
  inputMode?: 'numeric' | 'email'
  optional?: boolean
  hint?: string
  /** 非空时的格式校验；返回已经是文案的错误。 */
  check?: (value: string, all: Record<string, string>) => string | undefined
}

export interface OpBodyProps {
  fields: readonly FieldSpec[]
  submitLabel: string
  /** 给了就先切到确认视图，后果写在 body 里（会使会话失效的操作一律要有）。 */
  confirm?: { title: string; body: ReactNode; confirmLabel: string; danger?: boolean }
  /** idempotencyKey：这一次提交的幂等键（同一份内容的重试复用，改了内容换新）；不需要的调用方忽略它。 */
  run: (values: Record<string, string>, idempotencyKey: string) => Promise<void>
  /** 成功后的提示条；不给就不显示（比如操作会让页面离开）。 */
  successMessage?: string
  /** 按错误码覆盖的场景文案（没有就用 useScenario 的通用说法）。 */
  scenarios?: Readonly<Record<number, string>>
  /** 成功提示条里跟着的内容（如「去登录」链接）。 */
  afterSuccess?: ReactNode
  /** 字段的初始值（如从上一步带来的用户名）；不含口令类字段。 */
  prefill?: Readonly<Record<string, string>>
  /** 字段上方的附加内容。 */
  intro?: ReactNode
  /** 字段下方的附加内容（如「发送邮箱验证码」按钮）。 */
  extra?: ReactNode
  /** 必填项为空的文案。 */
  requiredMessage: string
  /** 成功后（提示条之外）通知外壳，比如对话框记下「邮箱已验证」。 */
  onSuccess?: () => void
  /** 对话框外壳给：成功后多一个「关闭」。 */
  onClose?: () => void
  testId?: string
}

export function OpBody({ fields, submitLabel, confirm, run, successMessage, afterSuccess, scenarios, prefill, intro, extra, requiredMessage, onSuccess, onClose, testId }: OpBodyProps) {
  const { t } = useTranslation('account')
  const { t: tc } = useTranslation()
  const baseScenario = useScenario()
  const scenario = (e: unknown): string | undefined => {
    const code = codeOf(e)
    return (code === null ? undefined : scenarios?.[code]) ?? baseScenario(e)
  }
  const [view, setView] = useState<'form' | 'confirm'>('form')
  const [done, setDone] = useState(false)
  const cancelRef = useRef<HTMLButtonElement>(null)
  const rootRef = useRef<HTMLDivElement>(null)
  const mounted = useRef(false)
  const initial = useState(() => Object.fromEntries(fields.map((f) => [f.name, prefill?.[f.name] ?? ''])))[0]
  const form = useForm<Record<string, string>, Record<string, string>>({
    initial,
    validate: (v) => {
      const errors: Record<string, string> = {}
      for (const f of fields) {
        const value = v[f.name] ?? ''
        if (value === '') {
          if (f.optional !== true) errors[f.name] = requiredMessage
        } else {
          const e = f.check?.(value, v)
          if (e !== undefined) errors[f.name] = e
        }
      }
      return errors
    },
    submit: (values, key) => run(values, key),
  })
  const { succeeded, failure, pending, reset } = form

  // 提交结束（pending 由真变假）才离开确认视图。只看「有失败」会把上一次遗留的失败当成这一次的：
  // 失败后不改内容直接重试（9001 要求重复同一个请求）时，一进确认视图就被弹回表单
  const wasPending = useRef(false)
  useEffect(() => {
    if (wasPending.current && !pending && view === 'confirm' && (succeeded || failure !== null)) setView('form')
    wasPending.current = pending
  }, [pending, view, succeeded, failure])
  useEffect(() => {
    if (succeeded) {
      setDone(true)
      reset() // 口令与验证码不留在界面里
      onSuccess?.()
    }
    // onSuccess 由外壳给，只在成功那一刻调一次
  }, [succeeded, reset])
  useDialogLock(pending) // 请求进行中不让对话框被关掉
  // 表单视图与确认视图互相切换时，焦点移到新视图的第一个可聚焦元素（键盘与读屏用户不会丢在已经消失的按钮上）
  useEffect(() => {
    if (!mounted.current) { mounted.current = true; return }
    rootRef.current?.querySelector<HTMLElement>('input, button:not(:disabled), [tabindex]')?.focus()
  }, [view])
  useEffect(() => {
    if (view === 'confirm' && confirm?.danger === true) cancelRef.current?.focus() // 危险确认：默认焦点在「取消」，在上面那条之后覆盖它
  }, [view, confirm?.danger])

  const hasErrors = Object.keys(form.errors).length > 0
  const onSubmit = (e: FormEvent) => {
    e.preventDefault()
    setDone(false)
    if (hasErrors || confirm === undefined) form.onSubmit()
    else setView('confirm')
  }

  const confirmId = testId === undefined ? undefined : `${testId}-confirm`
  if (view === 'confirm' && confirm !== undefined) {
    return (
      <div ref={rootRef} className="acct-confirm" data-testid={confirmId}>
        <h3>{confirm.title}</h3>
        <div className="acct-confirm-body">{confirm.body}</div>
        <div className="acct-actions acct-actions-end">
          <Button ref={cancelRef} disabled={pending} onClick={() => setView('form')}>{tc('action.cancel')}</Button>
          <Button variant={confirm.danger === true ? 'danger' : 'primary'} loading={pending} onClick={() => form.onSubmit()}>{confirm.confirmLabel}</Button>
        </div>
      </div>
    )
  }

  return (
    <div ref={rootRef}>
    <form className="acct-form" onSubmit={onSubmit} noValidate data-testid={testId}>
      {intro}
      {fields.map((f) => (
        <TextInput
          key={f.name}
          label={f.optional === true ? `${f.label} (${t('field.optional')})` : f.label}
          type={f.secret === true ? 'password' : 'text'}
          autoComplete={f.autoComplete ?? 'off'}
          {...(f.inputMode === undefined ? {} : { inputMode: f.inputMode })}
          value={form.values[f.name] ?? ''}
          onChange={(e) => { setDone(false); form.set({ [f.name]: e.target.value }) }}
          error={form.showErrors ? form.errors[f.name] : undefined}
          {...(f.hint === undefined ? {} : { hint: f.hint })}
        />
      ))}
      {extra}
      {failure !== null && (isNotEnabled(failure) && scenarios?.[1017] === undefined // 调用方给了 1017 的场景文案：这里的 1017 是「找不到这个对象」，不是「功能没开」
        ? <><UnavailableState /><MockHint /></>
        : <ErrorNotice error={failure} {...(scenario(failure) === undefined ? {} : { scenario: scenario(failure) as string })} />)}
      {done && successMessage !== undefined && <Notice kind="success" title={successMessage}>{afterSuccess}</Notice>}
      <div className="acct-actions acct-actions-end">
        {onClose !== undefined && done && <Button onClick={onClose}>{tc('action.close')}</Button>}
        <Button type="submit" variant={confirm?.danger === true ? 'danger' : 'primary'} loading={form.pending && confirm === undefined}>{submitLabel}</Button>
      </div>
    </form>
    </div>
  )
}

/** 点操作按钮才弹出的对话框：页面本身不出现输入框。内容在关闭时卸载，所以已填的口令不会留着。 */
export function OpDialog({ open, onOpenChange, title, description, ...body }: OpBodyProps & { open: boolean; onOpenChange: (open: boolean) => void; title: string; description?: string }) {
  return (
    <LockDialog open={open} onOpenChange={onOpenChange} title={title} {...(description === undefined ? {} : { description })}>
      <OpBody {...body} onClose={() => onOpenChange(false)} />
    </LockDialog>
  )
}

/** 认证页用的卡片外壳（重设密码等）。 */
export function OpForm({ title, description, testId, ...body }: OpBodyProps & { title: string; description?: string; testId: string }) {
  const headingId = useId()
  return (
    <section className="ui-card ui-form acct-section" aria-labelledby={headingId} data-testid={`${testId}-card`}>
      <header>
        <h2 id={headingId}>{title}</h2>
        {description !== undefined && <p className="muted">{description}</p>}
      </header>
      <OpBody {...body} testId={testId} />
    </section>
  )
}
