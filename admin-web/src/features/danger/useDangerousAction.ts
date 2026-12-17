import { computed, reactive, ref, shallowRef, watch } from 'vue'
import { useApi } from '../../api/index.ts'
import type { AdminErrorInfo } from '../../api/errors.ts'
import { useSessionStore } from '../../stores/session.ts'
import { ApiError } from '../../api/client.ts'
import { ACTIONS, type AccountFields, type ActionId, type ActionSpec, type BuiltRequest, type FormValues } from './actions.ts'
import { execute, stillOpen, type ActionResult } from './execute.ts'
import { rowsFromIntents, type OutcomeRow } from './outcome.ts'
import { makeRecord, recordIntact, sameOperator, useUnresolved, type UnresolvedRecord } from './unresolved.ts'
import { validateGroup, validateInstrument, validateNumericId, validateReason, validateRef, validateSpecificGroup, type FieldCode } from './validate.ts'

// 危险操作流程（docs/specs/admin-web.md §7.5）：表单 → 校验 → 键入确认 → 提交（单飞）→ 结果 → 核对。
// 键的生命周期：
// - 同一次表单会话内重试（未发出可重试的失败，如 3014）复用同一个键与同一请求体；
// - 改了任何字段（请求体变了）就换新键、清掉键入确认、重走确认；
// - 结果未知／待生效／部分生效后，请求进未决请求（持久化），同一目标不得开新表单重提，只能「用原键原体重放核对」。

export type DangerFormState = Omit<FormValues, 'payload'> & AccountFields & {
  // 访问控制页的表单内容（名称、角色、功能项档位…）；别的页不用。
  payload: Record<string, unknown>
  // 键入确认的输入
  typed: string
}

export type FieldErrors = Partial<Record<'ref' | 'reason' | 'group' | 'instrument' | 'user' | 'account', FieldCode>>

export interface ReadbackState {
  status: 'idle' | 'loading' | 'ok' | 'error'
  rows: OutcomeRow[]
  // 没有对应读权限：读口不可用，核对只靠写响应与同键重放（意图回读要 audit.read；解冻的身份回读要 risk.read）
  unavailable: boolean
  // 不可用时缺的是哪个权限
  need: 'audit.read' | 'risk.read'
  // 解冻回读：reconcile 读到的身份状态（别的操作为 null）
  identity: { user: string; frozen: boolean; at: number } | null
}

interface Attempt {
  key: string
  digest: string
  request: BuiltRequest
  // 之前的发送是否可能已有效果（结果未知／待生效）：只有这时再发才算「重放」。确定没发出（如 3014）的重试不算。
  mayHaveSent: boolean
}

export interface DangerousActionOptions {
  newKey?: () => string
  now?: () => number
  timeoutMs?: number
  // 访问控制页的前端先挡（互斥、改自己…）：返回问题代码，非空就不能提交。后端也会挡，两处都有。
  extraCheck?: (id: ActionId, form: DangerFormState) => string[]
}

export function useDangerousAction(opts: DangerousActionOptions = {}) {
  const session = useSessionStore()
  const unresolved = useUnresolved()
  const newKey = opts.newKey ?? (() => crypto.randomUUID())
  const now = opts.now ?? Date.now

  const spec = shallowRef<ActionSpec | null>(null)
  const open = ref(false)
  const form = reactive<DangerFormState>({ ref: '', reason: '', group: 'all', instrument: '', intentId: '', user: '', account: '', flags: [], tier: '', version: '', typed: '', payload: {} })
  const attempt = shallowRef<Attempt | null>(null)
  const submitting = ref(false)
  const result = shallowRef<ActionResult | null>(null)
  const auditDegraded = ref(false)
  const readback = reactive<ReadbackState>({ status: 'idle', rows: [], unavailable: false, need: 'audit.read', identity: null })

  const request = computed<BuiltRequest | null>(() => (spec.value ? spec.value.request(form) : null))
  const digest = computed(() => (request.value ? JSON.stringify([request.value.operationId, request.value.path, request.value.body]) : ''))
  const target = computed(() => (spec.value ? spec.value.target(form) : ''))
  // 同一目标已有未决请求：不得开新表单重提，只能重放核对。
  const pendingRecord = computed<UnresolvedRecord | undefined>(() => (spec.value ? unresolved.forTarget(target.value) : undefined))
  const locked = computed(() => pendingRecord.value !== undefined)
  const confirmWord = computed(() => (spec.value ? spec.value.confirmWord(form) : ''))

  const errors = computed<FieldErrors>(() => {
    const s = spec.value
    if (!s) return {}
    const e: FieldErrors = {}
    const r = validateRef(form.ref)
    if (r) e.ref = r
    const rs = validateReason(form.reason)
    if (rs) e.reason = rs
    if (s.needsGroup) {
      const g = s.groupSpecific ? validateSpecificGroup(form.group) : validateGroup(form.group)
      if (g) e.group = g
    }
    if (s.needsUser) {
      const u = validateNumericId(form.user)
      if (u) e.user = u
    }
    if (s.needsAccount) {
      const a = validateNumericId(form.account)
      if (a) e.account = a
    }
    if (s.needsInstrument) {
      const i = validateInstrument(form.instrument)
      if (i) e.instrument = i
    }
    return e
  })
  const extra = computed<string[]>(() => (spec.value && opts.extraCheck ? opts.extraCheck(spec.value.id, form) : []))
  const valid = computed(() => Object.keys(errors.value).length === 0 && extra.value.length === 0)
  const typedOk = computed(() => confirmWord.value !== '' && form.typed === confirmWord.value)
  // 已确定做完（全部 applied 或确定的终态）：不再允许用同样内容再提交，关掉对话框重新开始。
  // 失败响应的逐组结果里有已 applied 的组、且没有还要核对的组：部分风控组已生效、其余确定失败（终局）。
  // 此时用新键重发同一请求体会让已生效的组重复执行，所以锁住、保留键，只许关闭后重读状态再另起新请求。
  const appliedFinal = (r: ActionResult): boolean => !r.ok && !stillOpen(r) && r.rows.some((x) => x.outcome === 'applied')
  const finished = computed(() => {
    const r = result.value
    if (r === null) return false
    if (r.ok) return !stillOpen(r)
    return appliedFinal(r)
  })
  const canSubmit = computed(() => spec.value !== null && valid.value && typedOk.value && !submitting.value && !locked.value && !finished.value)

  const operatorMatches = computed(() => pendingRecord.value !== undefined && sameOperator(pendingRecord.value.operator, session.whoami?.operator))
  // 记录被改动过（摘要对不上）：拒绝重放。
  const intact = computed(() => pendingRecord.value === undefined || recordIntact(pendingRecord.value))
  const canReplay = computed(() => pendingRecord.value?.check === 'replay' && operatorMatches.value && intact.value && !submitting.value)

  // 改了任何字段：换新键、重走确认、旧结果作废。
  watch(digest, (d) => {
    if (attempt.value && attempt.value.digest !== d) {
      attempt.value = null
      form.typed = ''
      result.value = null
      resetReadback()
    }
  })

  function resetReadback(): void {
    readback.status = 'idle'
    readback.rows = []
    readback.unavailable = false
    readback.identity = null
  }

  function begin(id: ActionId, preset: Partial<FormValues> = {}): void {
    spec.value = ACTIONS[id]
    const s = ACTIONS[id]
    // 限制标志与处置档位要具体组号：默认的 all 在这里无效，留空让操作员手选。
    Object.assign(form, {
      ref: '',
      reason: '',
      group: s.groupSpecific ? '' : 'all',
      instrument: '',
      intentId: '',
      user: '',
      account: '',
      flags: [],
      // 处置档位默认「只许平仓」（后端省略 tier 时的默认）；其他操作不带
      tier: s.needsTier ? 'reduce-only' : '',
      // version 在打开表单时先定一个，提交新请求时再按当时的时间刷新（后端要求不比其时钟晚 1 分钟以上）
      version: s.needsVersion ? String(now()) : '',
      typed: '',
      payload: {},
      ...preset,
    })
    attempt.value = null
    result.value = null
    submitting.value = false
    resetReadback()
    open.value = true
  }

  function close(): void {
    open.value = false
  }

  // 一次性令牌只在成功回执里：对话框关掉（无论怎么关）、或操作员点了「我已保存」，就从内存里抹掉。
  function scrubSecrets(): void {
    const r = result.value
    if (r && r.ok && r.response.iam?.password !== undefined) {
      const iam = { ...r.response.iam }
      delete iam.password
      result.value = { ...r, response: { ...r.response, iam } }
    }
  }
  watch(open, (o) => {
    if (!o) scrubSecrets()
  })

  function conclude(res: ActionResult, a: Attempt): void {
    auditDegraded.value = res.auditDegraded
    if (!res.ok && res.error instanceof ApiError) session.handleApiError(res.error)
    // 发送前已写入「已发出」记录；这里按结果清除（全部 applied／确定性失败／确定没发出）或保留。
    if (!stillOpen(res)) unresolved.remove(a.key)
    a.mayHaveSent = stillOpen(res) || (!res.ok && res.info.effect !== 'not_sent')
    // 只有「确定没发出且可用原键重试」的失败才保留键；其余（含 6002、参数无效）下次提交换新键并重走确认。
    if (!res.ok) {
      const keep = (res.info.effect === 'not_sent' && res.info.advice.replaySameKey) || appliedFinal(res)
      if (!keep) {
        attempt.value = null
        form.typed = ''
      }
    }
    result.value = res
    resetReadback()
    // 结果不能丢：对话框已被关掉也要重新打开显示。
    open.value = true
  }

  async function submit(proof?: string): Promise<void> {
    // 单飞：同步置位，提交中的重复点击一律忽略。
    if (!canSubmit.value || submitting.value) return
    const req = request.value
    if (!req) return
    submitting.value = true
    try {
      let sendReq = req
      if (!attempt.value || attempt.value.digest !== digest.value) {
        // 新请求：version 按提交这一刻定下（改它会改摘要，下面的新键与新摘要一并取）。
        if (spec.value?.needsVersion) form.version = String(now())
        sendReq = request.value ?? req
        attempt.value = { key: newKey(), digest: digest.value, request: sendReq, mayHaveSent: false }
      }
      const a = attempt.value
      const isReplay = a.mayHaveSent
      // 先同步写入「已发出」记录再发：此时刷新页面、或请求挂住，记录都在，同一目标不能换新键重提。
      const s = spec.value
      if (s) unresolved.add(makeRecord(s.id, s.target(form), a.request, a.key, session.whoami?.operator ?? '', now()))
      conclude(await execute(useApi(), a.request, a.key, isReplay, now, opts.timeoutMs, proof), a)
    } finally {
      submitting.value = false
    }
  }

  // 用原键、原请求体重放核对（只在操作员名与记录一致时允许）。
  async function replay(): Promise<void> {
    const rec = pendingRecord.value
    if (!rec || !canReplay.value || submitting.value) return
    submitting.value = true
    try {
      const req: BuiltRequest = { operationId: rec.operationId, method: rec.method, path: rec.path, pathArgs: rec.pathArgs, body: rec.body }
      conclude(await execute(useApi(), req, rec.key, true, now, opts.timeoutMs), { key: rec.key, digest: '', request: req, mayHaveSent: true })
    } finally {
      submitting.value = false
    }
  }

  // 回读核对：有 intents 读口且持 audit.read 才可用，按派生请求号（没有就按幂等键）过滤。
  async function doReadback(): Promise<void> {
    const key = attempt.value?.key ?? pendingRecord.value?.key
    if (!key) return
    const op = pendingRecord.value?.operationId ?? spec.value?.operationId
    // 解冻不走幂等库：核对靠回读用户身份状态（reconcile，要 risk.read），不是意图读口。
    if (op === 'unfreezeUser') {
      await readbackIdentity(pendingRecord.value?.pathArgs['user'] ?? form.user)
      return
    }
    if (!session.has('audit.read')) {
      readback.status = 'idle'
      readback.unavailable = true
      readback.need = 'audit.read'
      return
    }
    readback.unavailable = false
    readback.status = 'loading'
    const r = result.value
    const derived = r?.ok === true && r.response.derived_request_id !== '' ? r.response.derived_request_id : ''
    try {
      const res = await useApi().intents(derived ? { derived_request_id: derived } : { idempotency_key: key })
      readback.rows = rowsFromIntents(res.items)
      readback.status = 'ok'
    } catch (e) {
      if (e instanceof ApiError) session.handleApiError(e)
      readback.rows = []
      readback.status = 'error'
    }
  }

  async function readbackIdentity(user: string): Promise<void> {
    readback.identity = null
    readback.rows = []
    if (!session.has('risk.read')) {
      readback.status = 'idle'
      readback.unavailable = true
      readback.need = 'risk.read'
      return
    }
    readback.unavailable = false
    readback.status = 'loading'
    try {
      const r = await useApi().reconcile(user)
      readback.identity = { user: r.user, frozen: r.frozen, at: now() }
      readback.status = 'ok'
    } catch (e) {
      if (e instanceof ApiError) session.handleApiError(e)
      readback.status = 'error'
    }
  }

  const info = computed<AdminErrorInfo | null>(() => (result.value && !result.value.ok ? result.value.info : null))

  return {
    spec,
    open,
    form,
    errors,
    extra,
    scrubSecrets,
    valid,
    request,
    target,
    confirmWord,
    typedOk,
    canSubmit,
    submitting,
    result,
    info,
    auditDegraded,
    readback,
    pendingRecord,
    locked,
    finished,
    operatorMatches,
    intact,
    canReplay,
    begin,
    close,
    submit,
    replay,
    readBack: doReadback,
  }
}

export type DangerousAction = ReturnType<typeof useDangerousAction>
