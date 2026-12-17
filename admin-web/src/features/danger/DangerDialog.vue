<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink } from 'vue-router'
import { ENUM_VALUES } from '../../api/generated/adminApi.ts'
import type { SymbolRow, StateResponse } from '../../api/types.ts'
import { formatInstant } from '../../shared/format/time.ts'
import type { DataSource } from '../../shared/refresh/dataSource.ts'
import { Banner, Button, Dialog, Input, Select, Textarea } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import type { DangerousAction } from './useDangerousAction.ts'
import ImpactLevels from './ImpactLevels.vue'
import { safeText } from '../instruments/pushModel.ts'
import { haltView } from './haltView.ts'
import OutcomeList from './OutcomeList.vue'
import RequestSummary from './RequestSummary.vue'
import StatusPanel from './StatusPanel.vue'

// 危险操作对话框：状态面板 → 表单 → 影响说明 → 将发送的请求 → 键入确认 → 提交 → 结果 → 核对。
// 窄屏（<760px）变成底部抽屉样式。
// 账户与用户页：accountCount 是冻结影响说明里的账户数（读不到为 null，写「全部账户」）；context 插槽放账户标志区块。
// 价格／资金／系统账户页：fields-after 插槽放页面自己的表单项（价格、金额、资产…，在标准字段之后、引用之前）；receipt 插槽放写回执里没有逐组结果的独立响应体（开户结果、结案回执）。
// 失败插槽 failure：页面按错误详情补充具名文案（手工平仓的拒绝原因、部分结算）。
// 访问控制页（IAM）：showStatus=false 不显示平台状态面板；fields 插槽放页面自己的表单项；success 插槽放成功回执（一次性令牌）。
const props = withDefaults(defineProps<{ action: DangerousAction; state: DataSource<StateResponse>; instruments: SymbolRow[]; accountCount?: number | null; showStatus?: boolean }>(), { accountCount: null, showStatus: true })
const emit = defineEmits<{ cancelIntent: [intentId: string]; clearFlags: [] }>()
const { t, te, locale } = useI18n()
const session = useSessionStore()

const a = props.action
const proof = ref('')
const stepUp = computed(() => session.whoami?.step_up && (a.spec.value?.iam === true || ['freezeUser', 'unfreezeUser', 'pinTier', 'unpinTier', 'openSystemAccount'].includes(a.spec.value?.id ?? '')))
const disconnected = computed(() => session.whoami?.step_up && !stepUp.value)
watch(a.open, () => { proof.value = '' })
function submitWithFactor() {
  const value = proof.value
  proof.value = ''
  void a.submit(value || undefined)
}
const stack = ref<HTMLElement | null>(null)

// 提交按钮在结果出来后会消失（或提交中被禁用），焦点随之丢到 body，Esc 与 Tab 陷阱都失效：
// 结果出来后把焦点移到「关闭」按钮（对话框内）。
watch(
  () => a.result.value,
  async (r) => {
    if (!r) return
    await nextTick()
    stack.value?.closest<HTMLElement>('[role="dialog"]')?.querySelector<HTMLElement>('[data-testid="danger-close"]')?.focus()
  },
)
const spec = computed(() => a.spec.value)
const id = computed(() => spec.value?.id ?? 'haltAll')
const title = computed(() => t(`danger.actions.${id.value}.title`))
const form = a.form
const fieldsDisabled = computed(() => a.locked.value || a.finished.value || a.submitting.value)

const shown = computed(() => {
  const rec = a.pendingRecord.value
  if (rec) return { method: rec.method, path: rec.path, body: rec.body }
  const r = a.request.value
  return r ? { method: r.method, path: r.path, body: r.body } : null
})

const errorText = (field: 'ref' | 'reason' | 'group' | 'instrument' | 'user' | 'account'): string | undefined => {
  const code = a.errors.value[field]
  // 没动过的空字段先不报红，提交按钮禁用已经说明问题。
  // 确认词都键入了、说明用户想提交：这时空的必填项也要报，别只让按钮灰着。
  return code && !(code === 'required' && form[field] === '' && !a.typedOk.value) ? t(`danger.errors.${field}.${code}`) : undefined
}
// 后台对合约符号答 422（不认识）：没有字段级信息，就在合约字段上给提示（前端校验已过、只是后台不认）。
// 恢复一个本来就没暂停的合约：后台幂等、照样答「已生效」，结果词区分不了；用公共合约表的实时状态做前置提示（读不到表就不判断）。
const pickedRow = computed(() => props.instruments.find((i) => i.symbol === form.instrument))
// 判断取自状态读口的逐组暂停清单（公共表不含风控暂停）；公共表还须说它在交易中（CLOSE_ONLY 恢复后会变，不能说「没有变化」）；任一读不到就不判断。
const resumeNotHalted = computed(
  () =>
    id.value === 'resumeInstrument' &&
    // 结果已出来就不再对已执行的操作重新判定前置提示（刷新后状态变了，会冒出「未暂停」的误导）。
    a.result.value === null &&
    pickedRow.value?.trading_state === 'TRADING' &&
    haltView(props.state.data.value, pickedRow.value.instrument === undefined ? undefined : String(pickedRow.value.instrument)) === 'running',
)
const formReady = computed(() => Object.keys(a.errors.value).length === 0 && a.extra.value.length === 0)
// 只对交易控制的几个动作：它们的 422 基本就是合约符号不被认识；改价／改结算价的 422 还可能是价格、版本等别的原因，不在字段上乱指。
const INSTRUMENT_422_ACTIONS: readonly string[] = ['haltInstrument', 'resumeInstrument', 'loosenToCloseOnly', 'closeOnly']
// 422 的原因（后台的话原样给运维：不认识、已登记还没上币…）跟在固定说明后面；去掉控制字符，不据此分支。
const instrumentError = computed(() => {
  const own = errorText('instrument')
  if (own !== undefined) return own
  const i = a.info.value
  if (i?.kind !== 'invalid_params' || !INSTRUMENT_422_ACTIONS.includes(id.value)) return undefined
  const said = i.errMsg ? safeText(i.errMsg) : ''
  return said === '' ? t('danger.errors.instrument.rejected') : `${t('danger.errors.instrument.rejected')} ${t('danger.errors.instrument.serverSaid', { text: said })}`
})
// 下拉里的状态：公共表只说交易模式、不含风控暂停，所以公共表说「交易中」时以状态读口的逐组暂停清单为准；读不到再回退公共表并标注来源。
function optionState(s: SymbolRow): string {
  const word = (st: string): string => (te(`instruments.catalog.tradingStates.${st}`) ? t(`instruments.catalog.tradingStates.${st}`) : st)
  if (s.trading_state !== 'TRADING') return word(s.trading_state)
  const v = haltView(props.state.data.value, s.instrument === undefined ? undefined : String(s.instrument))
  if (v === 'halted') return word('HALTED')
  if (v === 'mixed') return t('danger.fields.stateMixed')
  return v === 'running' ? word(s.trading_state) : `${word(s.trading_state)} (${t('danger.fields.sourcePublic')})`
}
const instrumentOptions = computed(() => [
  { value: '', label: t('danger.fields.instrumentPick') },
  ...props.instruments.map((s) => ({ value: s.symbol, label: `${s.symbol} · ${optionState(s)}` })),
])
const FLAG_VALUES = ['no-trade', 'no-withdraw', 'no-deposit'] as const
const tierOptions = ENUM_VALUES['DispositionRequest.tier'].map((v) => ({ value: v, label: t(`accounts.tiers.${v}.label`) }))
function toggleFlag(f: string, on: boolean): void {
  const next = on ? [...form.flags, f] : form.flags.filter((x) => x !== f)
  // 保持契约里的固定顺序，同一选择永远得到同一请求体。
  form.flags = FLAG_VALUES.filter((v) => next.includes(v))
}
// 冻结影响说明：N 读不到时写「全部账户」。
const impactKey = computed(() => (id.value === 'freezeUser' && props.accountCount === null ? 'danger.impact.text.freezeUserUnknown' : undefined))
const freezeReasonKey = computed(() => {
  const r = info.value?.reason
  return id.value === 'freezeUser' && (r === 'unknown_group' || r === 'freeze_failed') ? `accounts.freeze.reason.${r}` : ''
})
const iamReasonText = computed(() => {
  const r = info.value?.reason
  if (r === undefined) return ''
  return te(`iam.reasons.${r}`) ? t(`iam.reasons.${r}`) : t('iam.reasons.unknown', { reason: r })
})
const unfreezeOk = computed(() => id.value === 'unfreezeUser' && res.value?.ok === true)
const freezeEmpty = computed(() => id.value === 'freezeUser' && res.value?.ok === true && res.value.rows.length === 0)
const canClearFlags = computed(() => session.canWrite('account.restrict'))
const readbackNeed = computed(() => (a.readback.need === 'risk.read' ? 'danger.readback.unavailableRisk' : 'danger.readback.unavailable'))
const knownGroups = computed(() => (props.state.data.value?.groups ?? []).map((g) => g.group).join(', '))

const canCancel = computed(() => session.canWrite('pending.cancel') && spec.value !== null && session.canWrite(spec.value.feature) && spec.value.id !== 'cancelPending')
const res = computed(() => a.result.value)
const mixedFinal = computed(() => a.finished.value && res.value !== null && !res.value.ok)
const info = computed(() => a.info.value)
const showGoPending = computed(() => info.value !== null && (info.value.effect === 'pending' || info.value.effect === 'partial'))
const needReadbackBtn = computed(() => res.value !== null && ((info.value?.advice.readBack ?? false) || (res.value.ok && res.value.outcome.counts.pending > 0)))
const recAt = computed(() => (a.pendingRecord.value ? formatInstant(new Date(a.pendingRecord.value.at).toISOString(), locale.value) : ''))
const replayText = computed(() => (a.pendingRecord.value?.check === 'readback' ? '' : t('danger.buttons.replay')))
</script>

<template>
  <Dialog
    v-model="a.open.value"
    class="dd"
    :title="title"
    danger
    data-testid="danger-dialog"
  >
    <div
      ref="stack"
      class="stack"
    >
      <p class="intro">
        {{ t(`danger.actions.${id}.intro`) }}
      </p>

      <Banner
        v-if="a.auditDegraded.value"
        variant="error"
        data-testid="danger-audit-banner"
      >
        <strong>{{ t('danger.audit.title') }}</strong>
        {{ t('danger.audit.body') }}
      </Banner>

      <Banner
        v-if="a.pendingRecord.value && !a.submitting.value"
        variant="warn"
        data-testid="danger-blocked"
      >
        <strong>{{ t('danger.blocked.title') }}</strong>
        {{ t('danger.blocked.body', { time: recAt }) }}
        <template v-if="a.pendingRecord.value.check === 'readback'">
          {{ t('danger.blocked.readback') }}
        </template>
        <template v-else-if="!a.intact.value">
          <span data-testid="danger-tampered">{{ t('danger.unresolved.tampered') }}</span>
        </template>
        <template v-else-if="!a.operatorMatches.value">
          <span data-testid="danger-operator-mismatch">{{ t('danger.blocked.otherOperator', { operator: a.pendingRecord.value.operator }) }}</span>
        </template>
      </Banner>

      <StatusPanel
        v-if="showStatus"
        :source="state"
      />
      <slot name="context" />
      <Banner
        v-if="resumeNotHalted"
        variant="info"
        data-testid="resume-not-halted"
      >
        {{ t('danger.notHalted') }}
      </Banner>
      <ImpactLevels
        v-if="spec"
        :impact="spec.impact"
        :action-id="spec.id"
        :text-key="impactKey"
        :params="{ n: accountCount ?? 0 }"
      />
      <Banner
        v-if="id === 'unfreezeUser'"
        variant="warn"
        data-testid="unfreeze-notice"
      >
        <strong>{{ t('accounts.unfreeze.noticeTitle') }}</strong>
        {{ t('accounts.unfreeze.notice') }}
      </Banner>
      <p
        v-if="id === 'setAccountDisposition'"
        class="note"
        data-testid="disposition-note"
      >
        {{ t('accounts.disposition.note') }}
      </p>
      <p
        v-if="id === 'setAccountStatus'"
        class="note"
        data-testid="status-note"
      >
        {{ t('accounts.status.note') }}
      </p>

      <div class="form">
        <slot
          name="fields"
          :form="form"
          :disabled="fieldsDisabled"
        />
        <Input
          v-if="spec?.needsUser"
          v-model="form.user"
          :label="t('accounts.fields.user')"
          :hint="t('accounts.fields.userHint')"
          :error="errorText('user')"
          :disabled="fieldsDisabled"
          autocomplete="off"
          data-testid="field-user"
        />
        <Input
          v-if="spec?.needsAccount"
          v-model="form.account"
          :label="t('accounts.fields.account')"
          :hint="t('accounts.fields.accountHint')"
          :error="errorText('account')"
          :disabled="fieldsDisabled"
          autocomplete="off"
          data-testid="field-account"
        />
        <Input
          v-if="spec?.needsGroup"
          v-model="form.group"
          :label="t('danger.fields.group')"
          :hint="spec.groupSpecific ? t('accounts.fields.groupHint', { groups: knownGroups || '—' }) : t('danger.fields.groupHint', { groups: knownGroups || '—' })"
          :error="errorText('group')"
          :disabled="fieldsDisabled"
          data-testid="field-group"
        />
        <template v-if="spec?.needsInstrument">
          <Select
            v-if="instruments.length > 0"
            v-model="form.instrument"
            :label="t('danger.fields.instrumentSymbol')"
            :options="instrumentOptions"
            :error="instrumentError"
            :disabled="fieldsDisabled"
            data-testid="field-instrument"
          />
          <Input
            v-else
            v-model="form.instrument"
            :label="t('danger.fields.instrumentSymbol')"
            :hint="t('danger.fields.instrumentManual')"
            :error="instrumentError"
            :disabled="fieldsDisabled"
            data-testid="field-instrument"
          />
        </template>
        <fieldset
          v-if="spec?.needsFlags"
          class="flags full"
          :disabled="fieldsDisabled"
          data-testid="field-flags"
        >
          <legend>{{ t('accounts.fields.flags') }}</legend>
          <label
            v-for="f in FLAG_VALUES"
            :key="f"
            class="chk"
          >
            <input
              type="checkbox"
              :checked="form.flags.includes(f)"
              :data-testid="`flag-${f}`"
              @change="toggleFlag(f, ($event.target as HTMLInputElement).checked)"
            >
            <span><code>{{ f }}</code> {{ t(`accounts.flagText.${f}`) }}</span>
          </label>
          <small>{{ form.flags.length === 0 ? t('accounts.fields.flagsClear') : t('accounts.fields.flagsReplace') }}</small>
        </fieldset>
        <div
          v-if="spec?.needsTier"
          class="full"
        >
          <Select
            v-model="form.tier"
            :label="t('accounts.fields.tier')"
            :options="tierOptions"
            :disabled="fieldsDisabled"
            data-testid="field-tier"
          />
          <p
            class="note"
            data-testid="tier-desc"
          >
            {{ t(`accounts.tiers.${form.tier || 'reduce-only'}.desc`) }}
          </p>
        </div>
        <slot
          name="fields-after"
          :form="form"
          :disabled="fieldsDisabled"
        />
        <Input
          v-model="form.ref"
          :label="t('danger.fields.ref')"
          :hint="t('danger.fields.refHint')"
          :error="errorText('ref')"
          :disabled="fieldsDisabled"
          data-testid="field-ref"
        />
        <div class="full">
          <Textarea
            v-model="form.reason"
            :label="t('danger.fields.reason')"
            :hint="t('danger.fields.reasonHint')"
            :error="errorText('reason')"
            :rows="2"
            :disabled="fieldsDisabled"
            data-testid="field-reason"
          />
        </div>
      </div>

      <RequestSummary
        v-if="shown"
        :method="shown.method"
        :path="shown.path"
        :body="shown.body"
      />
      <p
        v-if="spec?.needsVersion"
        class="note"
        data-testid="version-note"
      >
        {{ t('accounts.versionNote') }}
      </p>

      <div
        v-if="(!a.locked.value || a.submitting.value) && !a.finished.value"
        class="confirm"
        data-testid="danger-confirm"
      >
        <Input
          v-model="form.typed"
          :label="t('danger.confirm.prompt', { word: a.confirmWord.value })"
          :placeholder="a.confirmWord.value"
          :disabled="a.submitting.value"
          autocomplete="off"
          data-testid="danger-confirm-input"
        />
        <small>{{ !a.typedOk.value ? t('danger.confirm.pending') : formReady ? t('danger.confirm.ok') : t('danger.confirm.blocked') }}</small>
        <Input
          v-if="stepUp"
          v-model="proof"
          :label="t('login.totp')"
          autocomplete="one-time-code"
          data-testid="step-up-code"
        />
        <small class="front">{{ t(id === 'addMatcherInstrument' ? 'danger.confirm.matcherAdd' : 'danger.confirm.frontOnly') }}</small>
      </div>

      <div
        v-if="res"
        class="result"
        data-testid="danger-result"
        aria-live="polite"
      >
        <template v-if="res.ok">
          <p
            v-if="res.replayed"
            class="note"
          >
            {{ t('danger.result.replayed') }}
          </p>
          <template v-if="spec?.iam">
            <p
              class="note"
              data-testid="iam-ok"
            >
              {{ t('iam.result.ok') }}
            </p>
            <Banner
              v-if="res.response.iam?.high_risk"
              variant="warn"
              data-testid="iam-high-risk"
            >
              {{ t('iam.result.highRisk') }}
            </Banner>
            <slot
              name="success"
              :result="res"
            />
          </template>
          <OutcomeList
            v-else
            :rows="res.rows"
            :can-cancel="canCancel"
            @cancel="(i) => emit('cancelIntent', i)"
          />
          <slot
            v-if="!spec?.iam"
            name="receipt"
            :result="res"
          />
          <p
            v-if="freezeEmpty"
            class="note"
            data-testid="freeze-no-accounts"
          >
            {{ t('accounts.freeze.noAccounts') }}
          </p>
          <Banner
            v-if="unfreezeOk"
            variant="warn"
            data-testid="unfreeze-done"
          >
            <strong>{{ t('accounts.unfreeze.doneTitle', { user: res.response.unfreeze?.user ?? form.user }) }}</strong>
            {{ t('accounts.unfreeze.done') }}
            <Button
              v-if="canClearFlags"
              data-testid="go-clear-flags"
              @click="emit('clearFlags')"
            >
              {{ t('accounts.unfreeze.goClear') }}
            </Button>
            <span
              v-else
              data-testid="clear-flags-noaccess"
            >{{ t('accounts.unfreeze.noAccess') }}</span>
          </Banner>
        </template>
        <template v-else-if="info">
          <Banner
            variant="warn"
            :data-testid="`result-${info.kind}`"
          >
            <strong>{{ t(`danger.effect.${info.effect}`) }}</strong>
            {{ t(info.i18nKey) }}
            <span v-if="info.kind === 'rate_limited' && info.retryAfterMs && info.retryAfterMs !== '0'">{{ t('danger.result.retryAfter', { ms: info.retryAfterMs }) }}</span>
            <small
              v-if="info.requestId"
              class="rid"
            >{{ t('danger.result.requestId', { id: info.requestId }) }}</small>
          </Banner>
          <slot
            name="failure"
            :info="info"
          />
          <Banner
            v-if="info.kind === 'iam_rule' && info.reason"
            variant="error"
            data-testid="iam-rule-reason"
          >
            {{ iamReasonText }}
          </Banner>
          <Banner
            v-if="freezeReasonKey"
            variant="error"
            data-testid="freeze-partial"
          >
            {{ t(freezeReasonKey) }}
          </Banner>
          <Banner
            v-if="mixedFinal"
            variant="error"
            data-testid="danger-mixed-final"
          >
            {{ t('danger.result.mixedFinal') }}
          </Banner>
          <OutcomeList
            v-if="res.rows.length > 0"
            :rows="res.rows"
            :can-cancel="canCancel"
            @cancel="(i) => emit('cancelIntent', i)"
          />
          <ul
            class="advice"
            data-testid="danger-advice"
          >
            <li v-if="info.advice.newKey">
              {{ t('danger.advice.newKey') }}
            </li>
            <li v-if="info.advice.replaySameKey">
              {{ info.effect === 'not_sent' ? t('danger.advice.retrySameKey') : t('danger.advice.replay') }}
            </li>
            <li v-if="info.advice.readBack">
              {{ id === 'unfreezeUser' ? t('accounts.unfreeze.advice') : t('danger.advice.readBack') }}
            </li>
            <li v-if="info.advice.manual">
              {{ t('danger.advice.manual') }}
            </li>
          </ul>
          <RouterLink
            v-if="showGoPending"
            to="/pending"
            data-testid="go-pending"
          >
            {{ t('danger.result.goPending') }}
          </RouterLink>
        </template>
      </div>

      <div
        v-if="a.readback.status !== 'idle' || a.readback.unavailable"
        class="readback"
        data-testid="danger-readback-result"
      >
        <p
          v-if="a.readback.unavailable"
          class="note"
          data-testid="readback-unavailable"
        >
          {{ t(readbackNeed) }}
        </p>
        <p
          v-else-if="a.readback.status === 'loading'"
          class="note"
        >
          {{ t('danger.readback.loading') }}
        </p>
        <p
          v-else-if="a.readback.status === 'error'"
          class="note"
        >
          {{ t('danger.readback.failed') }}
        </p>
        <p
          v-else-if="a.readback.identity"
          class="note"
          data-testid="readback-identity"
        >
          {{ t(a.readback.identity.frozen ? 'accounts.unfreeze.readbackFrozen' : 'accounts.unfreeze.readbackActive', { user: a.readback.identity.user }) }}
        </p>
        <template v-else>
          <p
            v-if="a.readback.rows.length === 0"
            class="note"
          >
            {{ t('danger.readback.empty') }}
          </p>
          <OutcomeList
            v-else
            :rows="a.readback.rows"
            :headline="false"
          />
        </template>
      </div>
    </div>

    <template #footer="{ close }">
      <span
        v-if="spec"
        class="hint"
      >{{ t('danger.audit.hint') }}</span>
      <Button
        variant="secondary"
        data-testid="danger-close"
        @click="close"
      >
        {{ res || a.locked.value ? t('danger.buttons.close') : t('danger.buttons.cancel') }}
      </Button>
      <Button
        v-if="id !== 'addMatcherInstrument' && !a.submitting.value && (needReadbackBtn || a.pendingRecord.value)"
        data-testid="danger-readback"
        @click="a.readBack()"
      >
        {{ t('danger.buttons.readback') }}
      </Button>
      <Button
        v-if="a.submitting.value"
        variant="danger"
        disabled
        loading
        data-testid="danger-submit"
      >
        {{ t('danger.buttons.submitting') }}
      </Button>
      <Button
        v-else-if="disconnected"
        disabled
        data-testid="danger-unavailable"
      >
        {{ locale.startsWith('zh') ? '该操作尚未接入' : 'Operation unavailable' }}
      </Button>
      <Button
        v-else-if="a.pendingRecord.value && a.pendingRecord.value.check === 'replay'"
        variant="primary"
        :disabled="!a.canReplay.value"
        :loading="a.submitting.value"
        data-testid="danger-replay"
        @click="a.replay()"
      >
        {{ replayText }}
      </Button>
      <Button
        v-else-if="!a.locked.value && !a.finished.value"
        variant="danger"
        :disabled="!a.canSubmit.value || (stepUp && !/^\d{6}$/.test(proof))"
        :loading="a.submitting.value"
        data-testid="danger-submit"
        @click="submitWithFactor"
      >
        {{ a.submitting.value ? t('danger.buttons.submitting') : t(`danger.actions.${id}.submit`) }}
      </Button>
    </template>
  </Dialog>
</template>

<style scoped>
.dd {
  --dialog-width: 680px;
}
.stack {
  display: grid;
  gap: 12px;
}
.intro {
  margin: 0;
  color: var(--text-2);
  font-size: 14px;
}
.form {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px 16px;
}
.form .full {
  grid-column: 1 / -1;
}
.confirm {
  border: 1px dashed var(--bad);
  border-radius: 14px;
  padding: 12px 16px;
  background: color-mix(in srgb, var(--bad-bg) 55%, var(--surface));
  display: grid;
  gap: 4px;
}
.confirm small {
  color: var(--bad);
  font-size: 12px;
}
.confirm .front {
  color: var(--muted);
}
.result,
.readback {
  display: grid;
  gap: 8px;
}
.note {
  margin: 0;
  color: var(--text-2);
  font-size: 13px;
}
.advice {
  margin: 0;
  padding-left: 18px;
  font-size: 13px;
}
.rid {
  display: block;
  color: var(--muted);
}
.hint {
  margin-right: auto;
  font-size: 12px;
  color: var(--muted);
}
.flags {
  margin: 0;
  padding: 8px 12px;
  border: 1px solid var(--border);
  border-radius: 12px;
  display: grid;
  gap: 4px;
  min-width: 0;
}
.flags legend {
  font-size: 12px;
  font-weight: 500;
  color: var(--muted);
}
.flags small {
  color: var(--muted);
}
.chk {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 14px;
}
@media (max-width: 760px) {
  .dd {
    align-items: flex-end;
    padding: 0;
  }
  .dd :deep(.dialog) {
    width: 100%;
    max-height: 94vh;
    border-radius: 18px 18px 0 0;
  }
  .form {
    grid-template-columns: 1fr;
  }
}
/* 底栏粘在对话框底部：提交按钮不必滚两屏才找得到（对话框自身 padding 为 20px） */
.dd :deep(.foot) {
  position: sticky;
  bottom: -20px;
  margin: 16px 0 -20px;
  padding: 12px 0 20px;
  background: var(--surface);
  border-top: 1px solid var(--border);
  flex-wrap: wrap;
}
</style>
