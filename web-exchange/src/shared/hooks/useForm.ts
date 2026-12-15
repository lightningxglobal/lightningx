import { useCallback, useRef, useState, type FormEvent } from 'react'
import { newIdempotencyKey } from '../errors/errors'

export interface UseFormOptions<V, E extends Partial<Record<keyof V, string>>> {
  initial: V
  /** 本地校验：返回「字段 → 已经是文案的错误」；空对象 = 通过。 */
  validate: (values: V) => E
  /** 提交。key 是这次提交的幂等键：内容没改之前的重试都用它。 */
  submit: (values: V, idempotencyKey: string) => Promise<void>
}

export interface FormApi<V, E> {
  values: V
  /** 改一个或几个字段：清掉上次提交的结果，并换新的幂等键（内容变了）。 */
  set: (patch: Partial<V>) => void
  /** 校验错误；提交过一次之后才显示（showErrors），不在用户刚开始填的时候就红一片。 */
  errors: E
  showErrors: boolean
  /** 提交中：同步置位，重复点击不会发第二次（6.7）。 */
  pending: boolean
  /** 提交抛出的错误（交给 ErrorNotice）；null = 没有。 */
  failure: unknown
  succeeded: boolean
  onSubmit: (e?: FormEvent) => void
  reset: () => void
}

/**
 * 表单的通用钩子（版式模板「表单页」配它用）：
 * 校验不通过不发请求、不清空已填内容；提交中禁止重复；同一份内容的重试复用幂等键，改了内容换新键。
 */
export function useForm<V extends object, E extends Partial<Record<keyof V, string>>>({ initial, validate, submit }: UseFormOptions<V, E>): FormApi<V, E> {
  const [values, setValues] = useState<V>(initial)
  const [showErrors, setShowErrors] = useState(false)
  const [pending, setPending] = useState(false)
  const [failure, setFailure] = useState<unknown>(null)
  const [succeeded, setSucceeded] = useState(false)
  const key = useRef<string | null>(null)
  const busy = useRef(false)
  const errors = validate(values)

  const set = useCallback((patch: Partial<V>) => {
    key.current = null
    setValues((v) => ({ ...v, ...patch }))
    setFailure(null)
    setSucceeded(false)
  }, [])

  const onSubmit = (e?: FormEvent) => {
    e?.preventDefault()
    setShowErrors(true)
    if (busy.current || Object.keys(errors).length > 0) return
    busy.current = true
    setPending(true)
    setFailure(null)
    setSucceeded(false)
    key.current ??= newIdempotencyKey()
    submit(values, key.current).then(
      () => {
        key.current = null
        setSucceeded(true)
        setShowErrors(false)
      },
      (err: unknown) => setFailure(err ?? new Error('failed')),
    ).finally(() => {
      busy.current = false
      setPending(false)
    })
  }

  const reset = useCallback(() => {
    key.current = null
    setValues(initial)
    setShowErrors(false)
    setFailure(null)
    setSucceeded(false)
    // initial 是调用方的常量
  }, [initial])

  return { values, set, errors, showErrors, pending, failure, succeeded, onSubmit, reset }
}
