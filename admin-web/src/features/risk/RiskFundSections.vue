<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { FundGroup } from '../../api/generated/adminApi.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import { Banner, Button, Card, EmptyState, Input, Skeleton, StatusPill, type PillStatus } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { useReconcile } from '../accounts/useReconcile.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { writeExtraCheck } from '../danger/writeExtra.ts'
import { groupDigits } from '../overview/decimal.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import RetryLiquidationFields from './RetryLiquidationFields.vue'
import RiskReadBlocks from './RiskReadBlocks.vue'
import { rawToDecimal } from './riskModel.ts'
import { useRiskFundSource } from './useRiskFundSource.ts'

// 保险基金与对账（risk.read／risk.view）：各风控组按结算资产的保险基金权益（GET /risk/fund）、
// 风控四个读口（标记价、强平进行中、资金费残留、卡住的订单预留；下游没提供时区块明示具名状态），
// 以及用户身份与账户标志对账（GET /users/{user}/reconcile）。强平行的「重试强平」要 liquidation.retry（功能项 account.restrict 写档）。
const { t } = useI18n()
const session = useSessionStore()
const source = useRiskFundSource()
const data = source.data
const stale = computed(() => data.value !== null && source.lastError.value !== null)
const forbidden = computed(() => source.lastError.value?.kind === 'forbidden')
const reason = computed(() => (source.lastError.value ? refreshErrorText(t, source.lastError.value) : ''))
const showSkeleton = computed(() => data.value === null && source.lastError.value === null)
const showError = computed(() => data.value === null && source.lastError.value !== null)
const readOnly = computed(() => session.tierOf('risk.view') === 'read')

const GPILL: Record<FundGroup['status'], PillStatus> = { ok: 'healthy', unreachable: 'unreachable', not_configured: 'not_wired' }
const dash = '—'
function equityText(a: { equity?: string; scale: number; status: string }): string {
  if (a.status !== 'ok') return dash
  const d = rawToDecimal(a.equity, a.scale)
  return d === null ? dash : (groupDigits(d) ?? dash)
}

// ---- 风控读口与强平重试 ----
const groupIds = computed(() => (data.value?.groups ?? []).map((g) => g.group))
const blocks = ref<InstanceType<typeof RiskReadBlocks> | null>(null)
const retryTier = useFeatureTier('account.restrict')
const state = useStateSource()
const action = useDangerousAction({ extraCheck: (id, f) => writeExtraCheck(id, f, []) })
function onRetry(row: { account: string; instrument: string; group: string }): void {
  action.begin('retryLiquidation', { account: row.account, group: row.group, instrument: row.instrument })
}
// 重试有了结果（含终局拒绝）就重读清单：清单以风控为准。
watch(
  () => action.result.value,
  (r) => {
    if (r !== null && action.spec.value?.id === 'retryLiquidation') blocks.value?.reload()
  },
)

// ---- 对账 ----
const user = ref('')
const rec = useReconcile(user)
const RPILL: Record<string, PillStatus> = { ok: 'healthy', unreachable: 'unreachable', not_configured: 'not_wired', unknown_group: 'unhealthy' }
</script>

<template>
  <div
    class="page"
    data-testid="risk-page"
  >
    <div class="head">
      <div>
        <h1 class="h1">
          {{ t('pages.riskFund') }}
        </h1>
        <p class="sub">
          {{ t('riskFund.subtitle') }}
        </p>
      </div>
      <RefreshControl
        :source="source"
        :reason="reason"
      />
    </div>
    <UnresolvedBanner />
    <ReadOnlyNotice v-if="readOnly" />
    <Banner
      variant="warn"
      data-testid="risk-gaps"
    >
      {{ t('riskFund.gapsNote') }}
    </Banner>

    <section class="sec">
      <h2 class="h2">
        {{ t('riskFund.fundTitle') }}
      </h2>
      <div
        v-if="showSkeleton"
        data-testid="risk-loading"
      >
        <Skeleton
          :lines="3"
          height="48px"
          :label="t('app.loading')"
        />
      </div>
      <Card
        v-else-if="showError"
        data-testid="risk-error"
      >
        <EmptyState
          :title="t('riskFund.errorTitle')"
          :description="forbidden ? t('riskFund.forbiddenBody') : reason"
        >
          <template #actions>
            <Button
              variant="primary"
              @click="source.refresh()"
            >
              {{ t('riskFund.retry') }}
            </Button>
          </template>
        </EmptyState>
      </Card>
      <div
        v-else
        :class="{ stale }"
        :data-stale="stale ? 'true' : 'false'"
        data-testid="risk-content"
      >
        <p
          v-if="stale"
          class="muted"
          data-testid="stale-note"
        >
          {{ t('riskFund.staleNote') }}
        </p>
        <EmptyState
          v-if="data && data.groups.length === 0"
          :title="t('riskFund.emptyTitle')"
          :description="t('riskFund.emptyBody')"
          data-testid="risk-empty"
        />
        <div
          class="cards"
          :aria-hidden="stale ? 'true' : undefined"
          :inert="stale ? true : undefined"
        >
          <Card
            v-for="g in data?.groups ?? []"
            :key="g.group"
            pad="lg"
            :data-testid="`fund-group-${g.group}`"
            :data-status="g.status"
          >
            <div class="ch">
              <h3>{{ t('riskFund.groupTitle', { group: g.group }) }}</h3>
              <StatusPill
                class="pill"
                :status="GPILL[g.status]"
                :label="t(`riskFund.groupStatus.${g.status}`)"
              />
            </div>
            <p
              v-if="g.status !== 'ok'"
              class="muted"
            >
              {{ t(`riskFund.groupNote.${g.status}`) }}
            </p>
            <template v-else>
              <p class="muted nb">
                {{ t('riskFund.asOfSeq', { seq: g.as_of_seq === undefined ? dash : (groupDigits(g.as_of_seq) ?? g.as_of_seq) }) }}
              </p>
              <p
                v-if="!g.assets || g.assets.length === 0"
                class="muted"
              >
                {{ t('riskFund.noAssets') }}
              </p>
              <table
                v-else
                class="tbl"
              >
                <thead>
                  <tr>
                    <th scope="col">
                      {{ t('riskFund.columns.asset') }}
                    </th>
                    <th
                      scope="col"
                      class="num"
                    >
                      {{ t('riskFund.columns.equity') }}
                    </th>
                    <th scope="col">
                      {{ t('riskFund.columns.status') }}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <tr
                    v-for="a in g.assets"
                    :key="a.asset"
                    :data-testid="`fund-asset-${g.group}-${a.asset}`"
                  >
                    <td class="mono">
                      {{ a.asset }}
                    </td>
                    <td class="num mono nb">
                      {{ equityText(a) }}
                    </td>
                    <td>
                      <StatusPill
                        :status="a.status === 'ok' ? 'healthy' : 'unhealthy'"
                        :label="t(`riskFund.assetStatus.${a.status}`)"
                      />
                    </td>
                  </tr>
                </tbody>
              </table>
            </template>
          </Card>
        </div>
      </div>
    </section>

    <section
      class="sec"
      data-testid="risk-read-section"
    >
      <h2 class="h2">
        {{ t('riskFund.read.title') }}
      </h2>
      <RiskReadBlocks
        ref="blocks"
        :groups="groupIds"
        :can-retry="retryTier.canWrite.value"
        @retry="onRetry"
      />
    </section>

    <section class="sec">
      <h2 class="h2">
        {{ t('riskFund.reconcileTitle') }}
      </h2>
      <Card pad="lg">
        <p class="muted">
          {{ t('riskFund.reconcileHint') }}
        </p>
        <Input
          v-model="user"
          :label="t('riskFund.userLabel')"
          :placeholder="t('riskFund.userPlaceholder')"
          autocomplete="off"
          data-testid="reconcile-user"
        />
        <p
          v-if="rec.status.value === 'idle'"
          class="muted"
          data-testid="reconcile-idle"
        >
          {{ t('riskFund.reconcileIdle') }}
        </p>
        <p
          v-else-if="rec.status.value === 'forbidden'"
          data-testid="reconcile-forbidden"
        >
          {{ t('riskFund.reconcileForbidden') }}
        </p>
        <p
          v-else-if="rec.status.value === 'loading'"
          class="muted"
          data-testid="reconcile-loading"
        >
          {{ t('app.loading') }}
        </p>
        <p
          v-else-if="rec.status.value === 'error'"
          data-testid="reconcile-error"
        >
          {{ t('riskFund.reconcileError') }}
        </p>
        <div
          v-else-if="rec.data.value"
          data-testid="reconcile-result"
        >
          <p>
            <StatusPill
              :status="rec.data.value.consistent ? 'healthy' : 'unhealthy'"
              :label="rec.data.value.consistent ? t('riskFund.consistent') : t('riskFund.inconsistent')"
              data-testid="reconcile-consistent"
            />
            <span class="gap">{{ rec.data.value.frozen ? t('riskFund.identityFrozen') : t('riskFund.identityNormal') }}</span>
          </p>
          <table class="tbl">
            <thead>
              <tr>
                <th
                  v-for="c in ['account', 'group', 'status', 'flags', 'version', 'pending', 'differences']"
                  :key="c"
                  scope="col"
                >
                  {{ t(`riskFund.reconcileColumns.${c}`) }}
                </th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="a in rec.data.value.accounts"
                :key="a.account"
                :data-testid="`reconcile-account-${a.account}`"
              >
                <td class="mono nb">
                  {{ a.account }}
                </td>
                <td class="mono">
                  {{ a.group }}
                </td>
                <td>
                  <StatusPill
                    :status="RPILL[a.status] ?? 'neutral'"
                    :label="t(`riskFund.accountStatus.${a.status}`)"
                  />
                </td>
                <td class="mono">
                  {{ a.flags && a.flags.length > 0 ? a.flags.join(', ') : dash }}
                </td>
                <td class="mono nb">
                  {{ a.version ?? dash }}
                </td>
                <td class="mono nb">
                  {{ a.pending }}
                </td>
                <td>
                  <template v-if="a.differences && a.differences.length > 0">
                    <div
                      v-for="d in a.differences"
                      :key="d"
                    >
                      {{ t(`riskFund.differences.${d}`) }}
                    </div>
                  </template>
                  <template v-else>
                    {{ dash }}
                  </template>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </Card>
    </section>

    <DangerDialog
      :action="action"
      :state="state"
      :instruments="[]"
    >
      <template #fields-after>
        <RetryLiquidationFields
          v-if="action.spec.value?.id === 'retryLiquidation'"
          :action="action"
        />
      </template>
    </DangerDialog>
  </div>
</template>

<style scoped>
.page {
  display: flex;
  flex-direction: column;
  gap: var(--sp-6);
}
.head {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  justify-content: space-between;
  gap: var(--sp-4);
}
.h1 {
  margin: 0;
  font-size: var(--fs-page);
  line-height: var(--lh-page);
  font-weight: var(--fw-semibold);
  letter-spacing: -0.01em;
}
.h2 {
  margin: 0 0 var(--sp-4);
  font-size: 18px;
  line-height: 26px;
  font-weight: var(--fw-semibold);
}
.sub {
  margin: 2px 0 0;
  color: var(--text-2);
}
.cards {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 380px), 1fr));
  gap: var(--card-gap);
}
.ch {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin-bottom: var(--sp-3);
}
.ch h3 {
  margin: 0;
  font-size: 16px;
  font-weight: var(--fw-semibold);
}
.pill {
  margin-left: auto;
}
.muted {
  color: var(--muted);
}
.tbl {
  width: 100%;
  border-collapse: collapse;
  font-size: 13px;
  line-height: 20px;
}
th {
  text-align: left;
  color: var(--text-2);
  padding: 6px 8px;
  border-bottom: 1px solid var(--border);
}
td {
  padding: 6px 8px;
  border-bottom: 1px solid var(--border);
}
.num {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.mono {
  font-family: var(--font-mono);
}
.nb {
  white-space: nowrap;
}
.gap {
  margin-left: var(--sp-3);
}
.stale .cards {
  opacity: 0.55;
  filter: grayscale(1);
}
</style>
