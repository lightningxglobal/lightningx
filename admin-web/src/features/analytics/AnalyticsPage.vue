<script setup lang="ts">
import ReadReports from '../ReadReports.vue'
import { computed, onBeforeUnmount, onMounted, ref, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import type { AnalyticsStatusResponse } from '../../api/generated/adminApi.ts'
import { useApi } from '../../api/index.ts'
import { ANALYTICS_TABLES } from '../../api/types.ts'
import { formatUtcInstant } from '../../shared/format/time.ts'
import { Banner, Button, Card, StatusPill } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { feeCutMissing, readError, reasonKey, reasonSeverity, REGISTRATION_PILLS, STATE_PILLS } from './analyticsModel.ts'

const { t } = useI18n()
const session = useSessionStore()
const status = shallowRef<AnalyticsStatusResponse | null>(null)
const loading = ref(true)
const error = ref<ReturnType<typeof readError> | null>(null)
let pending: AbortController | undefined

async function refresh(): Promise<void> {
  pending?.abort()
  const request = new AbortController()
  pending = request
  loading.value = true
  error.value = null
  try {
    const response = await useApi().getAnalyticsStatus(request.signal)
    if (!request.signal.aborted) status.value = response
  } catch (e) {
    if (!request.signal.aborted && !session.handleApiError(e)) {
      status.value = null
      error.value = readError(e)
    }
  } finally {
    if (pending === request) {
      pending = undefined
      loading.value = false
    }
  }
}

onMounted(() => { void refresh() })
onBeforeUnmount(() => pending?.abort())

const reasons = computed(() => [...new Set(status.value?.reasons.map(reasonKey) ?? [])])
const alerts = computed(() => {
  const groupState = status.value?.sources.some((source) => source.state === 'unavailable') ? 'unavailable' : undefined
  return reasons.value.map((key) => ({ key, severity: reasonSeverity(key, groupState) }))
})
const rebuilding = computed(() => status.value?.has_rebuilding && status.value.rebuilding)
const unknown = '—'
const time = (value: string) => formatUtcInstant(value) ?? unknown
const variant = (severity: ReturnType<typeof reasonSeverity>) =>
  severity === 'critical' || severity === 'error' ? 'error' : severity === 'warn' ? 'warn' : 'info'
</script>

<template>
  <div
    class="page"
    data-testid="analytics-page"
  >
    <ReadReports
      v-if="session.whoami?.step_up && session.has('reconcile.read')"
      section="analytics"
    />
    <header class="page-head">
      <h1>{{ t('pages.analytics') }}</h1>
      <Button
        variant="secondary"
        :disabled="loading"
        data-testid="analytics-refresh"
        @click="refresh"
      >
        {{ t('analytics.refresh') }}
      </Button>
    </header>

    <p
      v-if="loading && !status"
      role="status"
    >
      {{ t('app.loading') }}
    </p>
    <Banner
      v-if="error"
      :variant="error === 'old_backend' ? 'info' : 'error'"
      data-testid="analytics-error"
    >
      {{ t(`analytics.errors.${error}`) }}
    </Banner>

    <template v-if="status">
      <Card
        pad="lg"
        data-testid="analytics-summary"
      >
        <div class="card-head">
          <h2>{{ t('analytics.summary') }}</h2>
          <StatusPill
            :status="STATE_PILLS[status.state]"
            :label="t(`analytics.states.${status.state}`)"
          />
        </div>
        <dl class="details">
          <dt>{{ t('analytics.registrationState') }}</dt>
          <dd data-testid="analytics-registration">
            <StatusPill
              :status="REGISTRATION_PILLS[status.registration_state]"
              :label="t(`analytics.registration.${status.registration_state}`)"
            />
          </dd>
          <dt>{{ t('analytics.reachability.label') }}</dt>
          <dd>{{ t(status.reachable ? 'analytics.reachability.reachable' : 'analytics.reachability.unreachable') }}</dd>
          <dt>{{ t('analytics.member') }}</dt>
          <dd class="mono">
            {{ status.member || unknown }}
          </dd>
          <dt>{{ t('analytics.checkedAt') }}</dt>
          <dd><time :datetime="status.checked_at">{{ time(status.checked_at) }}</time></dd>
          <dt>{{ t('analytics.startedAt') }}</dt>
          <dd data-testid="analytics-started-at">
            <time
              v-if="status.started_at"
              :datetime="status.started_at"
            >{{ time(status.started_at) }}</time>
            <template v-else>
              {{ unknown }}
            </template>
          </dd>
          <dt>{{ t('analytics.build') }}</dt>
          <dd class="mono">
            {{ status.build || unknown }}
          </dd>
        </dl>
        <div
          v-if="alerts.length || rebuilding"
          class="alerts"
        >
          <Banner
            v-for="{ key, severity } in alerts"
            :key="key"
            :variant="variant(severity)"
            :data-severity="severity"
            :data-testid="`analytics-reason-${key}`"
          >
            {{ t(`analytics.reasons.${key}`) }}
          </Banner>
          <Banner v-if="rebuilding">
            {{ t('analytics.rebuilding') }}
          </Banner>
        </div>
      </Card>

      <section
        v-if="status.sources.length"
        aria-labelledby="analytics-sources"
      >
        <h2 id="analytics-sources">
          {{ t('analytics.sources') }}
        </h2>
        <div class="source-cards">
          <Card
            v-for="source in status.sources"
            :key="source.group"
            pad="lg"
            :data-testid="`analytics-group-${source.group}`"
          >
            <div class="card-head">
              <h3>{{ t('analytics.group', { group: source.group }) }}</h3>
              <StatusPill
                :status="STATE_PILLS[source.state]"
                :label="t(`analytics.states.${source.state}`)"
                :data-testid="`analytics-state-${source.group}`"
              />
            </div>
            <Banner
              v-if="source.rebuild_target_seq"
              :data-testid="`analytics-rebuild-${source.group}`"
            >
              <strong>{{ t('analytics.rebuildProgress') }}</strong>
              <span class="rebuild-values mono">{{ source.checkpoint_seq || unknown }} / {{ source.rebuild_target_seq }}</span>
              <span class="rebuild-values">{{ t('analytics.rebuildIncarnations', { from: source.incarnation || unknown, to: source.rebuild_target_incarnation || unknown }) }}</span>
            </Banner>
            <p
              v-else-if="source.lag_seq && source.lag_seq !== '0'"
              class="hint"
              :data-testid="`analytics-catching-up-${source.group}`"
            >
              {{ t('analytics.catchingUp') }}
            </p>
            <dl class="details">
              <dt>{{ t('analytics.incarnation') }}</dt>
              <dd class="mono">
                {{ source.incarnation || unknown }}
              </dd>
              <dt>{{ t('analytics.checkpoint') }}</dt>
              <dd class="mono">
                {{ source.checkpoint_seq || unknown }}
              </dd>
              <dt>{{ t('analytics.head') }}</dt>
              <dd class="mono">
                {{ source.ledger_head_seq || unknown }}
              </dd>
              <dt>{{ t('analytics.lagSequence') }}</dt>
              <dd class="mono">
                {{ source.lag_seq || unknown }}
              </dd>
              <dt>{{ t('analytics.lagTime') }}</dt>
              <dd :data-testid="`analytics-lag-seconds-${source.group}`">
                {{ source.lag_seconds ? t('analytics.seconds', { count: source.lag_seconds }) : unknown }}
              </dd>
              <dt>{{ t('analytics.checkpointAt') }}</dt>
              <dd>{{ time(source.checkpoint_event_time) }}</dd>
              <dt>{{ t('analytics.lastBatchAt') }}</dt>
              <dd>{{ time(source.last_batch_at) }}</dd>
              <dt>{{ t('analytics.feeCut') }}</dt>
              <dd>
                <span class="mono">{{ source.fee_cut || unknown }}</span>
                <span
                  v-if="feeCutMissing(source, reasons.includes('fee_cut_missing'))"
                  class="warning"
                  :data-testid="`analytics-fee-cut-missing-${source.group}`"
                >
                  {{ t('analytics.reasons.fee_cut_missing') }}
                </span>
                <span
                  v-else-if="!source.fee_cut"
                  class="hint"
                >
                  {{ t(source.incarnation === '0' ? 'analytics.feeCutNotApplicable' : 'analytics.feeCutUnknown') }}
                </span>
              </dd>
              <dt>{{ t('analytics.coverage') }}</dt>
              <dd>{{ time(source.coverage_from) }}</dd>
              <dt>{{ t('analytics.historyReset') }}</dt>
              <dd v-if="source.history_reset.present">
                {{ time(source.history_reset.at) }}
                <span class="hint">{{ t('analytics.oldOpenSegments', { count: source.history_reset.old_open_segments }) }}</span>
              </dd>
              <dd v-else>
                {{ unknown }}
              </dd>
              <dt>{{ t('analytics.lastError') }}</dt>
              <dd
                v-if="source.last_error.present"
                :data-testid="`analytics-last-error-${source.group}`"
              >
                <span
                  :data-testid="`analytics-status-reason-${reasonKey(source.last_error.reason)}`"
                  :data-severity="source.state === 'healthy' ? 'neutral' : reasonSeverity(reasonKey(source.last_error.reason), source.state)"
                >{{ t(`analytics.reasons.${reasonKey(source.last_error.reason)}`) }}</span>
                <span class="hint">{{ time(source.last_error.at) }}</span>
              </dd>
              <dd v-else>
                {{ unknown }}
              </dd>
            </dl>
          </Card>
        </div>
      </section>

      <Card
        pad="lg"
        data-testid="analytics-tables"
      >
        <h2>{{ t('analytics.tableEstimates') }}</h2>
        <dl class="details estimates">
          <template
            v-for="table in ANALYTICS_TABLES"
            :key="table"
          >
            <dt>{{ t(`analytics.tables.${table}`) }}</dt>
            <dd class="mono">
              {{ status.table_rows[table] || unknown }}
            </dd>
          </template>
        </dl>
      </Card>
    </template>
  </div>
</template>

<style scoped>
.page {
  display: grid;
  gap: var(--sp-6);
}
.page-head,
.card-head {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  justify-content: space-between;
  gap: var(--sp-3);
}
h1 {
  margin: 0;
  font-size: var(--fs-page);
  font-weight: var(--fw-semibold);
  line-height: var(--lh-page);
}
h2 {
  margin: 0 0 var(--sp-3);
  font-size: 18px;
}
h3,
.card-head h2 {
  margin: 0;
  font-size: 16px;
}
.details {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.5fr);
  gap: var(--sp-2) var(--sp-4);
  margin: var(--sp-4) 0 0;
}
.details dt,
.hint {
  color: var(--text-2);
}
.details dd {
  margin: 0;
  overflow-wrap: anywhere;
}
.alerts {
  display: grid;
  gap: var(--sp-2);
  margin-top: var(--sp-4);
}
.source-cards {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 360px), 1fr));
  align-items: start;
  gap: var(--sp-4);
}
.source-cards .card-head {
  margin-bottom: var(--sp-3);
}
.hint,
.warning,
.rebuild-values {
  display: block;
  margin: var(--sp-1) 0 0;
}
.rebuild-values {
  overflow-wrap: anywhere;
}
.warning {
  color: var(--warn);
}
.mono {
  font-family: var(--font-mono);
}
.estimates {
  max-width: 520px;
}
</style>
