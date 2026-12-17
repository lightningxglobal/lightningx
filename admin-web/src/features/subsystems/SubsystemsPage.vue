<script setup lang="ts">
import ReadReports from '../ReadReports.vue'
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Button, Card, EmptyState, Select, Skeleton, StatusPill, Table, type PillStatus, type TableColumn } from '../../shared/ui/index.ts'
import AdminName from '../../shared/ui/AdminName.vue'
import { formatInstant, formatUtcInstant } from '../../shared/format/time.ts'
import { useSessionStore } from '../../stores/session.ts'
import type { SubsystemItem } from '../../api/generated/adminApi.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { groupDigits, subDecimal } from '../overview/decimal.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import SubsystemHealthBlock from './SubsystemHealthBlock.vue'
import SubsystemRegistrationBlock from './SubsystemRegistrationBlock.vue'
import { itemHealth } from './health.ts'
import { useSubsystemsSource } from './useSubsystemsSource.ts'
import { marketProblem, useTickerSource } from '../market/useMarketSources.ts'
import { CTL_ID, FILTERS, FIXED_SERVICE_IDS, REG_PILL, REG_STATES, REPLICATED_IDS, ctlHealth, ctlPill, groupHealth, isReadonly, matches, regBySource, registrationView, type Filter, type Health, type SectionKey, type Subsystem } from './subsystemModel.ts'

const { t, locale } = useI18n()
const session = useSessionStore()
const source = useStateSource()
const subs = useSubsystemsSource()
const action = useDangerousAction()
const ticker = useTickerSource()
const filter = ref<Filter>('all')

const state = source.data
const stale = computed(() => state.value !== null && source.lastError.value !== null)
const forbidden = computed(() => source.lastError.value?.kind === 'forbidden')
const errorReason = computed(() => (source.lastError.value ? refreshErrorText(t, source.lastError.value) : ''))
const showSkeleton = computed(() => state.value === null && source.lastError.value === null)
const showError = computed(() => state.value === null && source.lastError.value !== null)

const marketHealth = computed<{ health: Health; note?: string }>(() => {
  const e = ticker.lastError.value
  if (ticker.data.value !== null && e === null) return { health: 'ready' }
  if (e === null) return { health: 'unknown' }
  const p = marketProblem(e)
  if (p === 'not_deployed') return { health: 'notReady', note: 'marketNotDeployed' }
  if (p === 'rate_limited') return { health: 'notReady', note: 'marketRateLimited' }
  return { health: 'unreachable', note: 'marketDown' }
})

const all = computed<Subsystem[]>(() => {
  const out: Subsystem[] = []
  for (const g of state.value?.groups ?? []) out.push({ id: `group-${g.group}`, section: 'risk', health: groupHealth(g), group: g })
  const ctlById = new Map((subs.data.value?.subsystems ?? []).map((x) => [x.id, x]))
  const mdsd = ctlById.get(CTL_ID['market'] ?? '')
  out.push({ id: 'market', section: 'market', ...marketHealth.value, ...(mdsd ? { ctl: mdsd } : {}) })
  for (const id of FIXED_SERVICE_IDS) {
    const c = ctlById.get(CTL_ID[id] ?? '')
    if (REPLICATED_IDS.includes(id) && !c) {
      out.push({ id, section: 'other', health: 'replicated' })
      continue
    }
    if (c) {
      out.push({ id, section: 'other', health: ctlHealth(c.state, c.health), ctl: c })
    } else if (subs.lastError.value) {
      out.push({ id, section: 'other', health: 'unknown', note: 'configurationUnknown' })
    } else if (subs.data.value === null) {
      out.push({ id, section: 'other', health: 'unknown', note: 'configurationLoading' })
    } else {
      out.push({ id, section: 'other', health: 'notWired', note: 'configurationMissing' })
    }
  }
  // 子系统表里有、页面没有固定卡片的，按后端给的名称补一张。
  const fixed = new Set(Object.values(CTL_ID))
  for (const c of subs.data.value?.subsystems ?? []) if (!fixed.has(c.id)) out.push({ id: `ctl-${c.id}`, section: 'other', health: ctlHealth(c.state, c.health), name: c.name, ctl: c })
  return out
})
const route = useRoute()
const shown = computed(() => {
  const target = route.params['subsystem']
  return all.value.filter(s => target ? s.id === target || s.ctl?.id === target : matches(s,filter.value))
})
const SECTIONS: SectionKey[] = ['risk', 'market', 'other']
const bySection = (k: SectionKey) => shown.value.filter((s) => s.section === k)
const riskRows = computed(() => bySection('risk').map((s) => ({ ...s.group, _health: s.health }) as Record<string, unknown>))

const filterOptions = computed(() => FILTERS.map((f) => ({ value: f, label: t(`subsystems.filters.${f}`) })))
const PILL: Record<Health, PillStatus> = { ready: 'healthy', notReady: 'unhealthy', unreachable: 'unreachable', unknown: 'neutral', notWired: 'not_wired', replicated: 'not_wired' }
const pillLabel = (h: Health) => t(`subsystems.health.${h}`)
const dash = '—'
const yesNo = (b: boolean | undefined) => (b === undefined ? dash : b ? t('subsystems.yes') : t('subsystems.no'))
const num = (v: string | undefined) => (v === undefined || v === '' ? dash : (groupDigits(v) ?? v))
const lagOf = (g: { journal_end?: string; applied_seq?: string }) => {
  const l = subDecimal(g.journal_end, g.applied_seq)
  return l === null ? dash : (groupDigits(l) ?? l)
}
const lagBehind = (g: { journal_end?: string; applied_seq?: string }) => {
  const l = subDecimal(g.journal_end, g.applied_seq)
  return l !== null && l !== '0'
}
const asG = (r: Record<string, unknown>) => r as unknown as import('../../api/types.ts').GroupState & { _health: Health }
const haltText = (g: import('../../api/types.ts').GroupState) => {
  const h = g.trading_halt
  if (!h) return dash
  return h.platform ? t('subsystems.haltPlatform') : t('subsystems.haltCount', { n: h.count })
}

// ---- 进程工作线程的暂停／继续（不是交易暂停） ----
const subsError = subs.lastError
const subsFetched = computed(() => formatUtcInstant(subs.lastSuccessAt.value))
const subsErrorText = computed(() => (subsError.value ? (subsError.value.kind === 'forbidden' ? t('subsystems.ctl.listForbidden') : t('subsystems.ctl.listError', { reason: refreshErrorText(t, subsError.value) })) : ''))
const ctlLabel = (st: SubsystemItem['state']) => t(`subsystems.ctl.state.${st}`)
const canPause = computed(() => session.has('subsystem.pause'))
const canResume = computed(() => session.has('subsystem.resume'))
const cardName = (s: Subsystem) => s.name ?? (s.group ? t('subsystems.groupTitle', { group: s.group.group }) : t(`subsystems.items.${s.id}.name`))
const hv = (c: SubsystemItem) => itemHealth(c)
// Registration: only rows whose members register themselves carry it; static rows (matcher members) show no block.
const rv = (c: SubsystemItem) => registrationView(c)
const anyRegistration = computed(() => (subs.data.value?.subsystems ?? []).some((c) => c.registration !== undefined))
const lastText = (c: SubsystemItem) =>
  c.last
    ? t('subsystems.ctl.last', {
        action: t(`subsystems.ctl.actions.${c.last.action}`),
        result: t(`subsystems.ctl.results.${c.last.result}`),
        at: formatInstant(c.last.at, locale.value),
        operator: c.last.operator,
      })
    : t('subsystems.ctl.lastNone')
function begin(kind: 'pauseSubsystem' | 'resumeSubsystem', c: SubsystemItem): void {
  action.begin(kind, { payload: { id: c.id, name: c.name } })
}
const target = computed(() => {
  const n = action.form.payload['name']
  const id = action.form.payload['id']
  return typeof id === 'string' ? `${typeof n === 'string' ? n : id}（${id}）` : ''
})
const ctlReceipt = computed(() => {
  const r = action.result.value
  return r?.ok === true ? (r.response.subsystem ?? null) : null
})
// 指令有了确定结果（成功或「暂不支持」）后立即重读列表；状态未知时不改，等操作员同键重试。
watch(action.result, (r) => {
  if (r?.ok === true && r.response.subsystem) void subs.refresh()
})

const columns = computed<TableColumn[]>(() =>
  ['group', 'health', 'state', 'serviceOpen', 'applied', 'journalEnd', 'lag', 'incarnation', 'groupSeq', 'halt', 'reason', 'openedBy'].map((k) => ({
    key: k,
    label: t(`subsystems.columns.${k}`),
    numeric: ['applied', 'journalEnd', 'lag', 'incarnation', 'groupSeq'].includes(k),
  })),
)
</script>

<template>
  <div
    class="page"
    data-testid="subsystems-page"
  >
    <ReadReports
      v-if="session.whoami?.step_up && session.has('state.read')"
      section="pipes"
    />
    <div class="head">
      <div>
        <h1 class="h1">
          {{ t('pages.subsystems') }}
        </h1>
        <p class="sub">
          {{ t('subsystems.subtitle') }}
        </p>
        <p class="sub" data-testid="health-last-fetch">
          {{ subsFetched ? t('subsystems.hl.lastFetch', { time: subsFetched }) : t('refresh.neverSucceeded') }}
        </p>
      </div>
      <RefreshControl :source="source" />
    </div>

    <Banner
      variant="warn"
      data-testid="subsystems-scope-note"
    >
      {{ t('subsystems.scopeNote') }}
    </Banner>
    <Banner
      variant="info"
      data-testid="ctl-not-trading"
    >
      {{ t('subsystems.ctl.notTrading') }}
    </Banner>
    <Banner
      v-if="subsError"
      variant="warn"
      data-testid="ctl-list-error"
    >
      {{ subsErrorText }}
    </Banner>
    <UnresolvedBanner />
    <Banner
      v-if="state?.audit_degraded"
      variant="error"
      data-testid="audit-degraded-banner"
    >
      {{ t('subsystems.auditDegraded') }}
    </Banner>

    <div
      v-if="showSkeleton"
      data-testid="subsystems-loading"
    >
      <Skeleton
        :lines="4"
        height="64px"
        :label="t('app.loading')"
      />
    </div>
    <Card
      v-else-if="showError"
      data-testid="subsystems-error"
    >
      <EmptyState
        :title="t('subsystems.errorTitle')"
        :description="forbidden ? t('subsystems.forbiddenBody') : errorReason"
      >
        <template #actions>
          <Button
            variant="primary"
            @click="source.refresh()"
          >
            {{ t('subsystems.retry') }}
          </Button>
        </template>
      </EmptyState>
    </Card>

    <div
      v-else
      class="body"
      :class="{ stale }"
      :data-stale="stale ? 'true' : 'false'"
      data-testid="subsystems-content"
    >
      <p
        v-if="stale"
        class="stale-note"
        data-testid="stale-note"
      >
        {{ t('subsystems.staleNote') }}
      </p>
      <div
        class="inner"
        :aria-hidden="stale ? 'true' : undefined"
        :inert="stale ? true : undefined"
      >
        <div class="filter">
          <Select
            v-model="filter"
            :label="t('subsystems.filterLabel')"
            :options="filterOptions"
            data-testid="subsystems-filter"
          />
          <span
            class="count"
            data-testid="subsystems-count"
          >{{ t('subsystems.count', { shown: shown.length, total: all.length }) }}</span>
        </div>

        <dl
          v-if="anyRegistration"
          class="legend"
          data-testid="reg-legend"
          :aria-label="t('subsystems.reg.legendTitle')"
        >
          <template
            v-for="st in REG_STATES"
            :key="st"
          >
            <dt>
              <StatusPill
                :status="REG_PILL[st]"
                :label="t(`subsystems.reg.state.${st}`)"
              />
            </dt>
            <dd :data-testid="`reg-legend-${st}`">
              {{ t(`subsystems.reg.legend.${st}`) }}
            </dd>
          </template>
        </dl>

        <EmptyState
          v-if="shown.length === 0"
          :title="t('subsystems.emptyTitle')"
          :description="t('subsystems.emptyBody')"
          data-testid="subsystems-empty"
        />

        <template
          v-for="sec in SECTIONS"
          :key="sec"
        >
          <section
            v-if="bySection(sec).length > 0"
            class="sec"
            :data-testid="`section-${sec}`"
          >
            <h2 class="h2">
              {{ t(`subsystems.sections.${sec}`) }}
            </h2>
            <div class="cards">
              <Card
                v-for="s in bySection(sec)"
                :key="s.id"
                pad="lg"
                :data-testid="`sub-card-${s.id}`"
                :data-health="s.health"
              >
                <div class="ch">
                  <h3>
                    <RouterLink :to="{ name: 'entity-subsystem', params: { subsystem: s.ctl?.id ?? s.id } }">{{ cardName(s) }}</RouterLink>
                  </h3>
                  <StatusPill
                    v-if="!(s.ctl && s.section === 'other')"
                    class="pill"
                    :status="PILL[s.health]"
                    :label="pillLabel(s.health)"
                  />
                </div>
                <template v-if="s.group">
                  <p
                    v-if="s.group.status === 'unreachable'"
                    class="muted"
                  >
                    {{ t('subsystems.unreachableNote') }}
                  </p>
                  <dl
                    v-else
                    class="dl"
                  >
                    <dt>{{ t('subsystems.columns.lag') }}</dt>
                    <dd
                      class="mono nb"
                      :class="{ behind: lagBehind(s.group) }"
                    >
                      {{ lagOf(s.group) }}
                    </dd>
                    <dt>{{ t('subsystems.columns.state') }}</dt>
                    <dd class="mono">
                      {{ s.group.state ?? dash }}
                    </dd>
                    <dt>{{ t('subsystems.columns.serviceOpen') }}</dt>
                    <dd>{{ yesNo(s.group.service_open) }}</dd>
                  </dl>
                </template>
                <p
                  v-else-if="s.health === 'replicated'"
                  class="muted"
                  :data-testid="s.health === 'replicated' ? `replicated-${s.id}` : undefined"
                >
                  {{ t(`subsystems.items.${s.id}.note`) }}
                </p>
                <template v-else-if="!s.ctl || s.section !== 'other'">
                  <p class="muted">
                    {{ s.note ? t(`subsystems.${s.note}`) : t(`subsystems.items.${s.id}.note`) }}
                  </p>
                </template>
                <div
                  v-if="s.ctl"
                  class="ctl"
                  :data-testid="`ctl-${s.ctl.id}`"
                >
                  <SubsystemRegistrationBlock
                    v-if="rv(s.ctl)"
                    :id="s.ctl.id"
                    :registration="rv(s.ctl)!"
                  />
                  <SubsystemHealthBlock
                    v-if="hv(s.ctl)"
                    :id="s.ctl.id"
                    :health="hv(s.ctl)!"
                    :reg="regBySource(rv(s.ctl))"
                  />
                  <p
                    v-if="isReadonly(s.ctl)"
                    class="muted"
                    :data-testid="`ctl-readonly-${s.ctl.id}`"
                  >
                    {{ t('subsystems.hl.readonly') }}
                  </p>
                  <div
                    v-if="!isReadonly(s.ctl)"
                    class="ctl-state"
                  >
                    <span
                      :data-testid="`ctl-state-${s.ctl.id}`"
                      :data-state="s.ctl.state"
                    >
                      <StatusPill
                        :status="ctlPill(s.ctl.state)"
                        :label="ctlLabel(s.ctl.state)"
                      />
                    </span>
                  </div>
                  <p
                    v-if="!isReadonly(s.ctl)"
                    class="muted"
                    :data-testid="`ctl-last-${s.ctl.id}`"
                  >
                    {{ lastText(s.ctl) }}
                  </p>
                  <p
                    v-if="s.ctl.last?.result === 'not_supported'"
                    class="muted"
                    :data-testid="`ctl-notsupported-${s.ctl.id}`"
                  >
                    {{ t('subsystems.ctl.notSupported') }}
                  </p>
                  <p
                    v-if="s.ctl.last?.result === 'unknown'"
                    class="muted"
                    :data-testid="`ctl-unknown-${s.ctl.id}`"
                  >
                    {{ t('subsystems.ctl.unknownRetry') }}
                  </p>
                  <div
                    v-if="s.ctl.state !== 'unsupported_replicated' && !isReadonly(s.ctl) && (canPause || canResume)"
                    class="btns"
                  >
                    <Button
                      v-if="canPause"
                      variant="secondary"
                      :data-testid="`ctl-pause-${s.ctl.id}`"
                      @click="begin('pauseSubsystem', s.ctl)"
                    >
                      {{ t('danger.actions.pauseSubsystem.entry') }}
                    </Button>
                    <Button
                      v-if="canResume"
                      variant="secondary"
                      :data-testid="`ctl-resume-${s.ctl.id}`"
                      @click="begin('resumeSubsystem', s.ctl)"
                    >
                      {{ t('danger.actions.resumeSubsystem.entry') }}
                    </Button>
                  </div>
                </div>
              </Card>
            </div>

            <p
              v-if="sec === 'risk'"
              class="muted repl"
              data-testid="replicated-risk"
            >
              {{ t('subsystems.riskReplicated') }}
            </p>
            <Card
              v-if="sec === 'risk'"
              pad="none"
              class="detail"
            >
              <Table
                :columns="columns"
                :rows="riskRows"
                row-key="group"
                :caption="t('subsystems.detailCaption')"
                data-testid="subsystems-risk-table"
              >
                <template #cell-group="{ row }">
                  <span
                    class="mono"
                    :data-testid="`sub-row-${asG(row).group}`"
                  >{{ asG(row).group }}</span>
                </template>
                <template #cell-health="{ row }">
                  <StatusPill
                    :status="PILL[asG(row)._health]"
                    :label="pillLabel(asG(row)._health)"
                  />
                </template>
                <template #cell-state="{ row }">
                  <span class="mono">{{ asG(row).state ?? dash }}</span>
                </template>
                <template #cell-serviceOpen="{ row }">
                  {{ yesNo(asG(row).service_open) }}
                </template>
                <template #cell-applied="{ row }">
                  <span class="mono nb">{{ num(asG(row).applied_seq) }}</span>
                </template>
                <template #cell-journalEnd="{ row }">
                  <span class="mono nb">{{ num(asG(row).journal_end) }}</span>
                </template>
                <template #cell-lag="{ row }">
                  <span
                    class="mono nb"
                    :class="{ behind: lagBehind(asG(row)) }"
                  >{{ lagOf(asG(row)) }}</span>
                </template>
                <template #cell-incarnation="{ row }">
                  <span class="mono nb">{{ num(asG(row).incarnation) }}</span>
                </template>
                <template #cell-groupSeq="{ row }">
                  <span class="mono nb">{{ num(asG(row).group_seq) }}</span>
                </template>
                <template #cell-halt="{ row }">
                  {{ haltText(asG(row)) }}
                </template>
                <template #cell-reason="{ row }">
                  <span class="mono">{{ asG(row).reason ?? dash }}</span>
                </template>
                <template #cell-openedBy="{ row }">
                  <AdminName
                    v-if="asG(row).opened_by"
                    :value="asG(row).opened_by as string"
                  />
                  <template v-else>
                    {{ dash }}
                  </template>
                </template>
              </Table>
            </Card>
          </section>
        </template>
      </div>
    </div>

    <DangerDialog
      :action="action"
      :state="source"
      :instruments="[]"
      :show-status="false"
    >
      <template #fields>
        <p
          class="target"
          data-testid="ctl-target"
        >
          {{ t('subsystems.ctl.target', { target }) }}
        </p>
        <Banner
          variant="info"
          class="full"
        >
          {{ t('subsystems.ctl.notTrading') }}
        </Banner>
      </template>
      <template #receipt>
        <Banner
          v-if="ctlReceipt?.result === 'not_supported'"
          variant="info"
          data-testid="ctl-receipt-not-supported"
        >
          {{ t('subsystems.ctl.notSupported') }}
        </Banner>
        <Banner
          v-else-if="ctlReceipt"
          variant="info"
          data-testid="ctl-receipt-ok"
        >
          {{ t('subsystems.ctl.okReceipt', { name: ctlReceipt.id, state: t(`subsystems.ctl.state.${ctlReceipt.state === 'paused' ? 'paused' : 'running'}`) }) }}
        </Banner>
      </template>
    </DangerDialog>
  </div>
</template>

<style scoped>
.page,
.body,
.inner {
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
.sub {
  margin: 2px 0 0;
  color: var(--text-2);
}
.h2 {
  margin: 0 0 var(--sp-4);
  font-size: 18px;
  line-height: 26px;
  font-weight: var(--fw-semibold);
}
.filter {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-4);
}
.count,
.muted,
.stale-note {
  color: var(--muted);
}
.cards {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 300px), 1fr));
  gap: var(--card-gap);
}
.detail {
  margin-top: var(--sp-4);
  overflow: auto;
}
.ch {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin-bottom: var(--sp-4);
}
.ch h3 {
  margin: 0;
  font-size: 16px;
  font-weight: var(--fw-semibold);
}
.pill {
  margin-left: auto;
}
.dl {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: var(--sp-1) var(--sp-3);
  margin: 0;
}
.dl dt {
  color: var(--text-2);
}
.dl dd {
  margin: 0;
}
.legend {
  display: grid;
  grid-template-columns: max-content 1fr;
  align-items: center;
  gap: var(--sp-1) var(--sp-3);
  margin: 0;
  color: var(--muted);
}
.legend dd {
  margin: 0;
}
.mono {
  font-family: var(--font-mono);
}
.nb {
  white-space: nowrap;
}
.behind {
  color: var(--warn);
  font-weight: var(--fw-semibold);
}
.ctl {
  margin-top: var(--sp-4);
  display: grid;
  gap: var(--sp-2);
}
.ctl p {
  margin: 0;
}
.btns {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2);
}
.repl {
  margin: var(--sp-4) 0 0;
}
.target {
  margin: 0;
  font-weight: var(--fw-semibold);
}
.stale .inner {
  opacity: 0.55;
  filter: grayscale(1);
}
</style>
