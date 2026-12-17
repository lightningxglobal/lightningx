<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { formatInstant } from '../../shared/format/time.ts'
import { Banner, Button, Card, EmptyState, Skeleton, StatusPill, Tooltip } from '../../shared/ui/index.ts'
import type { InstrumentEndpoint } from '../../api/generated/adminApi.ts'
import type { StateResponse } from '../../api/types.ts'
import type { DataSource } from '../../shared/refresh/dataSource.ts'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import type { ActionId } from '../danger/actions.ts'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { writeExtraCheck } from '../danger/writeExtra.ts'
import PushAcksDrawer from './PushAcksDrawer.vue'
import PushActionFields from './PushActionFields.vue'
import PushActionResult from './PushActionResult.vue'
import { PUSH_STATES, isPushState, pushPill, releaseText, resultView, rowActions, safeText, sortEndpoints } from './pushModel.ts'
import { useInstrumentEndpointsSource } from './useInstrumentEndpointsSource.ts'

// 合约更新推送状态（只读，P1c）：每个端点一行——种类、角色、是否必需、状态、已采用与已暂存的 release、最近结果、最近心跳、成员。
// 状态与「必需采用方是否都已采用」都是后端按心跳算出的事实：这里原样列出，不写「已全部生效」；这条通道只投递目录包。
// 人工动作（P3）：每行的重发、重新同步、清除暂存、重提组、注销，和权威倒退的红条与裁决入口，都只给功能项 instrument.endpoints 写档的操作员；
// 都走危险操作对话框（单人、先审计后执行；注销键入端点名、裁决键入固定确认串）。动作不改变端点「已采用什么」，那只由它的心跳说了算。确认记录抽屉只读。
defineProps<{ state: DataSource<StateResponse> }>()
const { t, locale } = useI18n()
const source = useInstrumentEndpointsSource()
const write = useFeatureTier('instrument.endpoints')
const action = useDangerousAction({ extraCheck: (id, f) => writeExtraCheck(id, f, []) })

const d = computed(() => source.data.value)
const items = computed(() => sortEndpoints(d.value?.items ?? []))
const showSkeleton = computed(() => d.value === null && source.lastError.value === null)
const showError = computed(() => d.value === null && source.lastError.value !== null)
const stale = computed(() => d.value !== null && source.lastError.value !== null)
const reason = computed(() => (source.lastError.value ? refreshErrorText(t, source.lastError.value) : ''))
const notConfigured = computed(() => d.value?.status === 'not_configured')
const latest = computed(() => (d.value?.latest_release_id ? (d.value.latest_hash_prefix ? `${d.value.latest_release_id}（${d.value.latest_hash_prefix}）` : d.value.latest_release_id) : null))
const inForce = computed(() => d.value?.required_adopters_in_force)
const acksFor = ref<string | null>(null)
const regression = computed(() => (d.value?.regression?.active === true ? d.value.regression : null))
const halted = computed(() => regression.value !== null)
const actionResponse = computed(() => {
  const r = action.result.value
  return r?.ok === true ? (r.response.pushAction ?? null) : null
})
// 动作有了结果（成功、拒绝、未知）就重读：以后端为准。
watch(
  () => action.result.value,
  (r) => {
    if (r !== null) source.refresh()
  },
)
const label = (id: 'resend' | 'resync' | 'clearStaged' | 'resubmit' | 'deregister') => t(`instruments.push.actions.${id}`)
function act(id: ActionId, e: InstrumentEndpoint): void {
  action.begin(id, { payload: { endpoint: e.name, cluster_group: e.cluster_group ?? '', required: e.required ? '1' : '' } })
}
function adjudicate(): void {
  action.begin('adjudicateRegression', { payload: { action: 'handled', note: '' } })
}
const showActions = computed(() => write.canWrite.value)
const columns = computed(() => ['name', 'kind', 'role', 'required', 'state', 'adopted', 'staged', 'last', 'lastSeen', 'members', 'group', 'acks', ...(showActions.value ? ['actions'] : [])])
const colLabel = (c: string) => t(`instruments.push.columns.${c}`)
const dash = '—'
const when = (iso: string | undefined) => (iso ? formatInstant(iso, locale.value) : dash)
const stateLabel = (s: string) => (isPushState(s) ? t(`instruments.push.state.${s}`) : t('instruments.push.state.other'))
const stateHint = (s: string) => (isPushState(s) ? t(`instruments.push.stateHint.${s}`) : t('instruments.push.stateHint.other'))
const outcomeText = (o: 'adopted' | 'skipped' | 'other') => t(`instruments.push.outcome.${o}`)
</script>

<template>
  <Card
    pad="lg"
    data-testid="push-card"
    :data-status="d?.status ?? (showError ? 'error' : 'loading')"
  >
    <div class="top">
      <div>
        <h2 class="h2">
          {{ t('instruments.push.title') }}
        </h2>
        <p class="desc">
          {{ t('instruments.push.desc') }}
        </p>
      </div>
      <RefreshControl
        :source="source"
        :reason="reason"
      />
    </div>

    <Banner
      variant="warn"
      data-testid="push-notice"
    >
      {{ t('instruments.push.notice') }}
    </Banner>

    <div
      v-if="showSkeleton"
      data-testid="push-loading"
    >
      <Skeleton
        :lines="4"
        height="32px"
        :label="t('app.loading')"
      />
    </div>
    <EmptyState
      v-else-if="showError"
      :title="t('instruments.push.errorTitle')"
      :description="reason"
      data-testid="push-error"
    >
      <template #actions>
        <Button
          variant="primary"
          @click="source.refresh()"
        >
          {{ t('market.retry') }}
        </Button>
      </template>
    </EmptyState>
    <EmptyState
      v-else-if="notConfigured"
      :title="t('instruments.push.notConfiguredTitle')"
      :description="t('instruments.push.notConfigured')"
      data-testid="push-not-configured"
    />
    <div
      v-else
      :class="{ stale }"
      :data-stale="stale ? 'true' : 'false'"
      data-testid="push-content"
    >
      <p
        v-if="stale"
        class="muted"
        data-testid="push-stale-note"
      >
        {{ t('market.staleNote') }}
      </p>
      <Banner
        v-if="regression"
        variant="error"
        data-testid="push-regression"
      >
        <strong>{{ t('instruments.push.regression.title') }}</strong>
        <p class="rg">
          {{ t('instruments.push.regression.body') }}
        </p>
        <dl class="rgf">
          <dt>{{ t('instruments.push.regression.endpoint') }}</dt>
          <dd
            class="mono"
            data-testid="push-regression-endpoint"
          >
            {{ regression.endpoint }}（{{ regression.kind && ['higher_release', 'same_release_other_hash'].includes(regression.kind) ? t(`instruments.push.regression.kind.${regression.kind}`) : regression.kind }}）
          </dd>
          <dt>{{ t('instruments.push.regression.reported') }}</dt>
          <dd
            class="mono"
            data-testid="push-regression-reported"
          >
            {{ releaseText(regression.reported_release_id, regression.reported_hash_prefix) ?? dash }}
          </dd>
          <dt>{{ t('instruments.push.regression.head') }}</dt>
          <dd
            class="mono"
            data-testid="push-regression-head"
          >
            {{ releaseText(regression.catalog_head_release_id, regression.catalog_head_hash_prefix) ?? dash }}
          </dd>
          <dt>{{ t('instruments.push.regression.since') }}</dt>
          <dd>{{ when(regression.since) }}</dd>
        </dl>
        <p class="rg">
          {{ t('instruments.push.regression.steps') }}
        </p>
        <p class="rg">
          {{ t('instruments.push.regression.flag') }}
        </p>
        <Button
          v-if="write.canWrite.value"
          variant="danger"
          data-testid="push-regression-adjudicate"
          @click="adjudicate"
        >
          {{ t('instruments.push.regression.adjudicate') }}
        </Button>
        <small
          v-else
          data-testid="push-regression-noperm"
        >{{ t('instruments.push.regression.noPermission') }}</small>
      </Banner>
      <dl
        class="facts"
        data-testid="push-facts"
      >
        <dt>{{ t('instruments.push.latest') }}</dt>
        <dd
          class="mono"
          data-testid="push-latest"
        >
          {{ latest ?? t('instruments.push.latestUnknown') }}
        </dd>
        <dt>{{ t('instruments.push.inForce') }}</dt>
        <dd data-testid="push-in-force">
          <template v-if="inForce === undefined">
            {{ dash }}
          </template>
          <template v-else>
            {{ inForce ? t('instruments.push.yes') : t('instruments.push.no') }}
          </template>
        </dd>
      </dl>
      <p
        class="muted"
        data-testid="push-facts-note"
      >
        {{ t('instruments.push.factsNote') }}
      </p>

      <details
        class="legend"
        data-testid="push-legend"
      >
        <summary>{{ t('instruments.push.legend') }}</summary>
        <dl>
          <template
            v-for="s in PUSH_STATES"
            :key="s"
          >
            <dt>
              <StatusPill
                :status="pushPill(s)"
                :label="stateLabel(s)"
              />
            </dt>
            <dd>{{ stateHint(s) }}</dd>
          </template>
        </dl>
      </details>

      <EmptyState
        v-if="items.length === 0"
        :title="t('instruments.push.emptyTitle')"
        :description="t('instruments.push.empty')"
        data-testid="push-empty"
      />
      <div
        v-else
        class="scroll"
      >
        <table
          class="tbl"
          role="table"
          data-testid="push-table"
        >
          <caption class="sr">
            {{ t('instruments.push.title') }}
          </caption>
          <thead
            class="hdr"
            role="rowgroup"
          >
            <tr role="row">
              <th
                v-for="c in columns"
                :key="c"
                scope="col"
                role="columnheader"
              >
                {{ t(`instruments.push.columns.${c}`) }}
              </th>
            </tr>
          </thead>
          <tbody role="rowgroup">
            <tr
              v-for="e in items"
              :key="e.name"
              role="row"
              :data-testid="`push-row-${e.name}`"
              :data-state="e.state"
            >
              <th
                scope="row"
                role="rowheader"
                class="name wide"
                :data-label="colLabel('name')"
              >
                {{ e.name }}
                <span
                  v-if="e.deregistered"
                  class="dereg"
                  :title="t('instruments.push.deregisteredHint')"
                  :data-testid="`push-dereg-${e.name}`"
                >{{ t('instruments.push.deregisteredBadge') }}</span>
              </th>
              <td
                role="cell"
                :data-label="colLabel('kind')"
              >
                {{ e.kind }}
              </td>
              <td
                role="cell"
                :data-label="colLabel('role')"
              >
                {{ e.role === 'authority' || e.role === 'follower' ? t(`instruments.push.role.${e.role}`) : e.role }}
              </td>
              <td
                role="cell"
                :data-label="colLabel('required')"
              >
                {{ e.required ? t('instruments.push.yes') : t('instruments.push.no') }}
              </td>
              <td
                role="cell"
                :data-testid="`push-state-${e.name}`"
                :data-label="colLabel('state')"
              >
                <Tooltip :text="stateHint(e.state)">
                  <template #default="{ describedby }">
                    <span
                      tabindex="0"
                      class="pillwrap"
                      :aria-describedby="describedby"
                    >
                      <StatusPill
                        :status="pushPill(e.state)"
                        :label="stateLabel(e.state)"
                      />
                    </span>
                  </template>
                </Tooltip>
                <span
                  v-if="e.ack_pending"
                  class="muted pend"
                  :data-testid="`push-ack-pending-${e.name}`"
                >{{ t('instruments.push.ackPending') }}</span>
              </td>
              <td
                role="cell"
                class="mono"
                :data-testid="`push-adopted-${e.name}`"
                :data-label="colLabel('adopted')"
              >
                {{ releaseText(e.adopted_release_id, e.adopted_hash_prefix) ?? dash }}
              </td>
              <td
                role="cell"
                class="mono"
                :data-testid="`push-staged-${e.name}`"
                :data-label="colLabel('staged')"
              >
                {{ releaseText(e.staged_release_id, e.staged_hash_prefix) ?? dash }}
              </td>
              <td
                role="cell"
                :data-testid="`push-last-${e.name}`"
                :data-label="colLabel('last')"
              >
                <template v-if="resultView(e.last_result)">
                  <span class="mono">{{ resultView(e.last_result)?.release ?? dash }}</span>
                  {{ outcomeText(resultView(e.last_result)?.outcome ?? 'other') }}
                  <template v-if="resultView(e.last_result)?.reason">
                    <span class="reason">{{ t('instruments.push.reasonIs', { reason: safeText(resultView(e.last_result)?.reason ?? '') }) }}</span>
                  </template>
                </template>
                <template v-else-if="resultView(e.last_known)">
                  <span
                    class="mono"
                    :data-testid="`push-last-known-${e.name}`"
                  >{{ resultView(e.last_known)?.release ?? dash }}</span>
                  {{ outcomeText(resultView(e.last_known)?.outcome ?? 'other') }}
                  <span class="muted">{{ t('instruments.push.lastKnown', { at: when(e.last_known?.at) }) }}</span>
                </template>
                <template v-else>
                  {{ dash }}
                </template>
              </td>
              <td
                role="cell"
                :data-testid="`push-seen-${e.name}`"
                :data-label="colLabel('lastSeen')"
              >
                {{ e.last_seen ? when(e.last_seen) : t('instruments.push.neverSeen') }}
              </td>
              <td
                role="cell"
                :data-testid="`push-members-${e.name}`"
                :data-label="colLabel('members')"
                :title="e.members.join(', ')"
              >
                {{ t('instruments.push.membersAlive', { alive: e.members_alive.length, total: e.members.length }) }}
              </td>
              <td
                role="cell"
                :data-label="colLabel('group')"
              >
                {{ e.cluster_group ?? dash }}
              </td>
              <td
                role="cell"
                :data-label="colLabel('acks')"
              >
                <Button
                  :data-testid="`push-acks-${e.name}`"
                  :aria-label="t('instruments.push.acks.open', { name: e.name })"
                  @click="acksFor = e.name"
                >
                  {{ t('instruments.push.acks.button') }}
                </Button>
              </td>
              <td
                v-if="showActions"
                role="cell"
                :data-testid="`push-actions-${e.name}`"
                class="wide"
                :data-label="colLabel('actions')"
              >
                <div
                  v-if="!e.deregistered"
                  class="acts"
                >
                  <Button
                    :data-testid="`push-act-resend-${e.name}`"
                    :disabled="rowActions(e, halted).pushDisabled"
                    :title="halted ? t('instruments.push.actions.haltedHint') : undefined"
                    :aria-label="t('instruments.push.actions.aria', { action: label('resend'), name: e.name })"
                    @click="act('resendEndpoint', e)"
                  >
                    {{ label('resend') }}
                  </Button>
                  <Button
                    :data-testid="`push-act-resync-${e.name}`"
                    :disabled="rowActions(e, halted).pushDisabled"
                    :title="halted ? t('instruments.push.actions.haltedHint') : undefined"
                    :aria-label="t('instruments.push.actions.aria', { action: label('resync'), name: e.name })"
                    @click="act('resyncEndpoint', e)"
                  >
                    {{ label('resync') }}
                  </Button>
                  <Button
                    v-if="rowActions(e, halted).clearStaged"
                    :data-testid="`push-act-clear-${e.name}`"
                    :aria-label="t('instruments.push.actions.aria', { action: label('clearStaged'), name: e.name })"
                    @click="act('clearStagedEndpoint', e)"
                  >
                    {{ label('clearStaged') }}
                  </Button>
                  <Button
                    v-if="rowActions(e, halted).resubmit"
                    :data-testid="`push-act-resubmit-${e.name}`"
                    :disabled="rowActions(e, halted).pushDisabled"
                    :title="halted ? t('instruments.push.actions.haltedHint') : undefined"
                    :aria-label="t('instruments.push.actions.ariaGroup', { action: label('resubmit'), name: e.cluster_group ?? '' })"
                    @click="act('resubmitGroup', e)"
                  >
                    {{ label('resubmit') }}
                  </Button>
                  <Button
                    variant="danger"
                    :data-testid="`push-act-deregister-${e.name}`"
                    :aria-label="t('instruments.push.actions.aria', { action: label('deregister'), name: e.name })"
                    @click="act('deregisterEndpoint', e)"
                  >
                    {{ label('deregister') }}
                  </Button>
                </div>
                <template v-else>
                  {{ dash }}
                </template>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <p
        v-if="showActions && items.length > 0"
        class="muted"
        data-testid="push-actions-note"
      >
        {{ t('instruments.push.actions.note') }}
      </p>
    </div>
    <DangerDialog
      :action="action"
      :state="state"
      :instruments="[]"
      :show-status="false"
    >
      <template #fields-after>
        <PushActionFields
          :action="action"
          :disabled="action.locked.value || action.finished.value || action.submitting.value"
        />
      </template>
      <template #receipt>
        <PushActionResult :response="actionResponse" />
      </template>
      <template #failure="{ info }">
        <PushActionResult :info="info" />
      </template>
    </DangerDialog>
    <PushAcksDrawer
      :name="acksFor"
      @close="acksFor = null"
    />
  </Card>
</template>

<style scoped>
.top {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--sp-4);
  margin-bottom: var(--sp-4);
}
.h2 {
  margin: 0;
  font-size: var(--fs-section, 16px);
  font-weight: var(--fw-semibold);
}
.desc,
.muted {
  margin: 4px 0 0;
  color: var(--muted);
}
.facts {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: var(--sp-2) var(--sp-6);
  margin: var(--sp-4) 0 0;
}
.facts dt {
  color: var(--text-2);
}
.facts dd {
  margin: 0;
  min-width: 0;
  overflow-wrap: anywhere;
}
.mono {
  font-family: var(--font-mono);
}
.legend {
  margin: var(--sp-4) 0;
}
.legend summary {
  cursor: pointer;
}
.legend summary:focus-visible,
.pillwrap:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.legend dl {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: var(--sp-2) var(--sp-4);
  margin: var(--sp-3) 0 0;
  align-items: center;
}
.legend dd {
  margin: 0;
}
.scroll {
  overflow: visible;
}
/* 每个端点一张紧凑卡片：字段按列自动换行（窄屏两列、更窄一列），名称与操作各占一整行；不依赖横向滚动。 */
.tbl,
.tbl tbody {
  display: block;
  width: 100%;
  font-size: 13px;
  line-height: 20px;
}
/* 表头只对读屏可见：块级＋裁剪（表头行组上 overflow 不生效，必须先改成块级，否则绝对定位的内容会把整页撑宽）。 */
.tbl .hdr {
  position: absolute;
  display: block;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
.tbl tr {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 120px), 1fr));
  gap: var(--sp-2) var(--sp-3);
  padding: var(--sp-2) var(--sp-3);
  margin: 0 0 var(--sp-3);
  border: 1px solid var(--border);
  border-radius: var(--radius-md, 8px);
}
.tbl th.name,
.tbl td {
  min-width: 0;
  padding: 0;
  height: auto;
  border: 0;
  overflow-wrap: anywhere;
}
.tbl td::before,
.tbl th.name::before {
  content: attr(data-label);
  display: block;
  font-size: var(--fs-caption);
  color: var(--text-2);
}
.tbl th.name {
  background: none;
  color: inherit;
  font-family: var(--font-mono);
  text-align: left;
  font-weight: 600;
}
.wide {
  grid-column: 1 / -1;
}
.pend {
  display: block;
  font-size: var(--fs-caption);
  margin: 2px 0 0;
}
.reason {
  display: block;
  color: var(--text-2);
}
.rg {
  margin: var(--sp-2) 0;
}
.rgf {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 2px var(--sp-4);
  margin: var(--sp-2) 0;
}
.rgf dd {
  margin: 0;
}
.dereg {
  margin-left: var(--sp-2);
  font-size: var(--fs-caption);
  color: var(--text-2);
}
.acts {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2);
}
.stale {
  opacity: 0.55;
  filter: grayscale(1);
}
.sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
</style>
