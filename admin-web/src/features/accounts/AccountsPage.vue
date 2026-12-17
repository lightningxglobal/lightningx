<script setup lang="ts">
import AccountRecords from '../accounts/AccountRecords.vue'
import { useRoute } from 'vue-router'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { AccountPositionRow, ReconcileAccount } from '../../api/generated/adminApi.ts'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import WriteOnly from '../../shared/access/WriteOnly.vue'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { Banner, Button, Card, Input, Select } from '../../shared/ui/index.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import StatusPanel from '../danger/StatusPanel.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import type { ActionId } from '../danger/actions.ts'
import { ACTIONS } from '../danger/actions.ts'
import { checkCloseInstrument, checkCloseQty } from '../danger/writeChecks.ts'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { writeExtraCheck } from '../danger/writeExtra.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import LiquidationsBlock from '../risk/LiquidationsBlock.vue'
import RetryLiquidationFields from '../risk/RetryLiquidationFields.vue'
import AccountFlagsPanel from './AccountFlagsPanel.vue'
import AccountLookup from './AccountLookup.vue'
import PositionCloseFields from './PositionCloseFields.vue'
import PositionCloseResult from './PositionCloseResult.vue'
import PositionsPanel from './PositionsPanel.vue'
import TierPanel from './TierPanel.vue'
import TierPinFields from './TierPinFields.vue'
import TierResult from './TierResult.vue'
import { useTier } from './useTier.ts'
import { usePositions } from './usePositions.ts'
import { useReconcile, type ReconcileLookup } from './useReconcile.ts'

// 账户与用户（user.freeze／account.restrict）：冻结与解冻用户、账户限制标志、账户处置档位。
// 状态面板只读 state；账户标志只能经 reconcile（要 risk.read），没有这项权限的角色（如 account-admin）显示原因、不阻塞提交。
// 账户查询（账户→用户、账户→风控组）来自账户服务读口；查到的值只有操作员点「填入下方表单」才会带进表单，绝不自动填。读口没提供时目标组照常手选（docs/specs/admin-web.md §5.2）。
const { t } = useI18n()
const { canRead: useRecords } = useFeatureTier('user.freeze')
const state = useStateSource()
// 持仓与手工平仓：面板只在持有 position.close 功能项（独立功能项，仅编译角色 position-closer 与超管有）时显示；读档只读时没有平仓按钮。
const positions = usePositions()
const closeTier = useFeatureTier('position.close')
const action = useDangerousAction({
  extraCheck: (id, f) => {
    if (id !== 'closePosition') return writeExtraCheck(id, f, [])
    const qty = typeof f.payload['qty'] === 'string' ? (f.payload['qty'] as string) : ''
    const held = positions.heldFor(f.account, f.group, f.instrument)
    return [checkCloseInstrument(f.instrument), checkCloseQty(qty, held?.qty ?? null)].filter((c): c is string => c !== null)
  },
})
// 「填入下方表单」之后，打开账户类表单（以及持仓面板）带上查到的账户、用户、风控组；仍可修改。
const filled = ref<{ account: string; user: string; group: string } | null>(null)
function fillFromLookup(v: { account: string; user: string; group: string }): void {
  filled.value = v
  positions.account.value = v.account
  positions.group.value = v.group
}
// 只带这个操作用得上的字段
function begin(id: ActionId): void {
  const f = filled.value
  const s = ACTIONS[id]
  action.begin(id, f ? { ...(s.needsAccount ? { account: f.account } : {}), ...(s.needsUser ? { user: f.user } : {}), ...(s.needsGroup ? { group: f.group } : {}) } : {})
}
const freeze = useFeatureTier('user.freeze')
const restrict = useFeatureTier('account.restrict')
// 账户等级卡（契约 4）：读要 risk.read；固定／取消固定只在功能项 tier.pin 写档时出现。
const tier = useTier()
const tierFeature = useFeatureTier('tier.pin')
const anyWrite = computed(() => freeze.canWrite.value || restrict.canWrite.value || closeTier.canWrite.value || tierFeature.canWrite.value)
// 强平进行中（读口 state.read，重试强平 liquidation.retry）：风险基金页要 risk.read 才进得去，这里给只有 state.read 的角色（如 account-admin）一个入口。
// 风控组取自平台状态；清单区块与风险基金页是同一个组件。
const liqBlock = ref<InstanceType<typeof LiquidationsBlock> | null>(null)
const liqGroup = ref('')
const liqGroups = computed(() => (state.data.value?.groups ?? []).map((g) => g.group))
watch(
  liqGroups,
  (gs) => {
    if (!gs.includes(liqGroup.value)) liqGroup.value = gs[0] ?? ''
  },
  { immediate: true },
)
const liqOptions = computed(() => liqGroups.value.map((g) => ({ value: g, label: t('riskFund.groupTitle', { group: g }) })))
function onRetry(row: { account: string; instrument: string; group: string }): void {
  action.begin('retryLiquidation', { account: row.account, group: row.group, instrument: row.instrument })
}
function openTier(id: 'pinTier' | 'unpinTier'): void {
  action.begin(id, { account: tier.loadedFor.value, payload: id === 'pinTier' ? { tier: '' } : {} })
}
// 等级写有了结果（成功、拒绝、未知）就重读等级；重试强平有了结果就重读清单：以下游为准。
watch(
  () => action.result.value,
  (r) => {
    if (r === null) return
    const id = action.spec.value?.id
    if (id === 'pinTier' || id === 'unpinTier') void tier.reload()
    else if (id === 'retryLiquidation') liqBlock.value?.reload()
  },
)
const tierResponse = computed(() => {
  const r = action.result.value
  const id = action.spec.value?.id
  return r?.ok === true && (id === 'pinTier' || id === 'unpinTier') ? (r.response.tier ?? null) : null
})
const isTierAction = computed(() => action.spec.value?.id === 'pinTier' || action.spec.value?.id === 'unpinTier')
const auditBanner = computed(() => state.data.value?.audit_degraded === true || action.auditDegraded.value)

interface Section {
  key: string
  feature: 'user.freeze' | 'account.restrict'
  actions: ActionId[]
}
const SECTIONS: Section[] = [
  { key: 'freeze', feature: 'user.freeze', actions: ['freezeUser', 'unfreezeUser'] },
  { key: 'status', feature: 'account.restrict', actions: ['setAccountStatus'] },
  { key: 'disposition', feature: 'account.restrict', actions: ['setAccountDisposition'] },
]
const tierOf = (f: Section['feature']) => (f === 'user.freeze' ? freeze.tier.value : restrict.tier.value)

const lookup = ref('')
const lookupKind = ref<ReconcileLookup>('account')
const lookupOptions = computed(() => [
  { value: 'account', label: t('accounts.flags.lookupAccount') },
  { value: 'user', label: t('accounts.fields.user') },
])
function changeLookupKind(value: string): void {
  if ((value === 'account' || value === 'user') && value !== lookupKind.value) {
    lookupKind.value = value
    lookup.value = ''
  }
}
const route = useRoute()
watch([() => route.params['user'], () => route.params['account']], ([user, account]) => {
  lookupKind.value = typeof user === 'string' ? 'user' : 'account'
  lookup.value = typeof user === 'string' ? user : typeof account === 'string' ? account : ''
}, { immediate: true })
const pageRec = useReconcile(lookup, lookupKind)
// 对话框内的账户标志区块：冻结／解冻按表单里的用户号读；状态／处置按页面查询的用户读。
const dialogUser = computed(() => {
  const spec = action.spec.value
  if (!spec) return ''
  if (spec.needsUser) return action.form.user
  return lookupKind.value === 'user' ? lookup.value : pageRec.data.value?.user ?? ''
})
const dialogRec = useReconcile(dialogUser)

function openClose(row: AccountPositionRow | null): void {
  action.begin('closePosition', { account: positions.account.value, group: positions.group.value, instrument: row?.instrument ?? '', payload: { qty: '' } })
}
// 平仓有了结果（成功含部分成交、拒绝、未知）就重读持仓：持仓以风控的为准。
watch(
  () => action.result.value,
  (r) => {
    if (r === null || action.spec.value?.id !== 'closePosition') return
    void positions.load()
  },
)
const closeResponse = computed(() => {
  const r = action.result.value
  return r?.ok === true && action.spec.value?.id === 'closePosition' ? (r.response.position ?? null) : null
})

function setFlagsFor(a: ReconcileAccount): void {
  action.begin('setAccountStatus', { account: a.account, group: a.group })
}
// 解冻成功后「去清除账户标志」：打开限制标志表单，flags 留空＝清除（整组替换）。
function clearFlags(): void {
  action.begin('setAccountStatus', { flags: [] })
}
</script>

<template>
  <div
    class="page"
    data-testid="accounts-page"
  >
    <div class="head">
      <h1 class="h1">
        {{ t('pages.accounts') }}
      </h1>
      <RefreshControl :source="state" />
    </div>

    <UnresolvedBanner />

    <Banner
      v-if="auditBanner"
      variant="error"
      data-testid="accounts-audit-banner"
    >
      <strong>{{ t('danger.audit.title') }}</strong>
      {{ t('danger.audit.body') }}
    </Banner>

    <ReadOnlyNotice v-if="!anyWrite" />

    <Banner
      variant="info"
      data-testid="accounts-gap"
    >
      {{ t('accounts.gap') }}
    </Banner>

    <AccountRecords v-if="useRecords" />
    <Card pad="lg">
      <StatusPanel :source="state" />
    </Card>

    <Card
      pad="lg"
      data-testid="section-lookup"
    >
      <h2 class="h2">
        {{ t('accounts.lookup.title') }}
      </h2>
      <p class="desc">
        {{ t('accounts.lookup.desc') }}
      </p>
      <AccountLookup
        :filled="filled !== null"
        @fill="fillFromLookup"
      />
    </Card>

    <Card
      v-for="s in SECTIONS"
      :key="s.key"
      pad="lg"
      :data-testid="`section-${s.key}`"
    >
      <h2 class="h2">
        {{ t(`accounts.sections.${s.key}.title`) }}
      </h2>
      <p class="desc">
        {{ t(`accounts.sections.${s.key}.desc`) }}
      </p>
      <WriteOnly
        :feature="s.feature"
        :notice="false"
      >
        <div class="btns">
          <Button
            v-for="id in s.actions"
            :key="id"
            :variant="id === 'freezeUser' ? 'danger' : 'secondary'"
            :data-testid="`open-${id}`"
            @click="begin(id)"
          >
            {{ t(`danger.actions.${id}.entry`) }}
          </Button>
        </div>
      </WriteOnly>
      <p
        v-if="tierOf(s.feature) !== 'write' && anyWrite"
        class="noaccess"
        :data-testid="`noaccess-${s.key}`"
      >
        {{ t('accounts.noAccess') }}
      </p>
    </Card>

    <Card
      pad="lg"
      data-testid="section-flags"
    >
      <h2 class="h2">
        {{ t('accounts.sections.flags.title') }}
      </h2>
      <p class="desc">
        {{ t('accounts.sections.flags.desc') }}
      </p>
      <div class="lookup">
        <Select
          :model-value="lookupKind"
          :label="t('accounts.flags.lookupBy')"
          :options="lookupOptions"
          data-testid="flags-lookup-kind"
          @update:model-value="changeLookupKind"
        />
        <Input
          v-model="lookup"
          :label="lookupKind === 'user' ? t('accounts.fields.user') : t('accounts.flags.lookupAccount')"
          :hint="t('accounts.fields.userHint')"
          autocomplete="off"
          data-testid="lookup-user"
        />
        <Button
          v-if="pageRec.status.value === 'ok' || pageRec.status.value === 'error'"
          data-testid="lookup-reload"
          @click="pageRec.load()"
        >
          {{ t('accounts.flags.reload') }}
        </Button>
      </div>
      <AccountFlagsPanel
        :source="pageRec"
        :user="lookup"
        :lookup-kind="lookupKind"
        :can-set="restrict.canWrite.value"
        @set-flags="setFlagsFor"
      />
    </Card>

    <Card
      v-if="closeTier.canRead.value"
      pad="lg"
      data-testid="section-positions"
    >
      <h2 class="h2">
        {{ t('accounts.positions.title') }}
      </h2>
      <p class="desc">
        {{ t('accounts.positions.desc') }}
      </p>
      <p
        v-if="!closeTier.canWrite.value"
        class="desc"
        data-testid="positions-readonly"
      >
        {{ t('accounts.positions.readOnly') }}
      </p>
      <PositionsPanel
        :positions="positions"
        :can-write="closeTier.canWrite.value"
        @close="openClose"
      />
    </Card>

    <Card
      pad="lg"
      data-testid="section-tier"
    >
      <h2 class="h2">
        {{ t('accounts.tier.title') }}
      </h2>
      <p class="desc">
        {{ t('accounts.tier.desc') }}
      </p>
      <TierPanel
        :tier="tier"
        :can-write="tierFeature.canWrite.value"
        @pin="openTier('pinTier')"
        @unpin="openTier('unpinTier')"
      />
    </Card>

    <Card
      pad="lg"
      data-testid="section-liquidations"
    >
      <h2 class="h2">
        {{ t('accounts.liqs.title') }}
      </h2>
      <p class="desc">
        {{ t('accounts.liqs.desc') }}
      </p>
      <Select
        v-model="liqGroup"
        :label="t('riskFund.read.group')"
        :options="liqOptions"
        :disabled="liqGroups.length === 0"
        data-testid="liqs-group"
      />
      <p
        v-if="liqGroups.length === 0"
        class="desc"
        data-testid="liqs-nogroup"
      >
        {{ t('accounts.liqs.noGroup') }}
      </p>
      <LiquidationsBlock
        v-else
        ref="liqBlock"
        :group="liqGroup"
        :can-retry="restrict.canWrite.value"
        @retry="onRetry"
      />
    </Card>

    <DangerDialog
      :action="action"
      :state="state"
      :instruments="[]"
      :account-count="dialogRec.accountCount.value"
      @clear-flags="clearFlags"
    >
      <template #fields-after>
        <RetryLiquidationFields
          v-if="action.spec.value?.id === 'retryLiquidation'"
          :action="action"
        />
        <TierPinFields
          v-if="isTierAction"
          :action="action"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
        <PositionCloseFields
          v-if="action.spec.value?.id === 'closePosition'"
          :action="action"
          :positions="positions"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
      </template>
      <template #receipt>
        <PositionCloseResult :response="closeResponse" />
        <TierResult :response="tierResponse" />
      </template>
      <template #failure="{ info }">
        <PositionCloseResult :info="info" />
        <TierResult :info="info" />
      </template>
      <template #context>
        <AccountFlagsPanel
          v-if="action.spec.value?.id !== 'closePosition' && action.spec.value?.id !== 'retryLiquidation' && !isTierAction"
          :source="dialogRec"
          :user="dialogUser"
          :by-page="!action.spec.value?.needsUser"
        />
      </template>
    </DangerDialog>
  </div>
</template>

<style scoped>
.page {
  display: grid;
  gap: var(--sp-4);
}
.head {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: var(--sp-4);
  flex-wrap: wrap;
}
.h1 {
  margin: 0;
  font-size: var(--fs-h2);
  line-height: var(--lh-h2);
}
.h2 {
  margin: 0 0 4px;
  font-size: 16px;
}
.desc {
  margin: 0 0 var(--sp-3);
  color: var(--text-2);
  font-size: 14px;
}
.btns {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-3);
}
.noaccess {
  margin: 0;
  color: var(--muted);
  font-size: 13px;
}
.lookup {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-3);
  flex-wrap: wrap;
  margin-bottom: var(--sp-3);
}
</style>
