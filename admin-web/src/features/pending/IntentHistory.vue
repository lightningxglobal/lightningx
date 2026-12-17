<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { useApi } from '../../api/index.ts'
import type { IntentItem, ListIntentsQuery } from '../../api/generated/adminApi.ts'
import { refreshConfig } from '../../app/env.ts'
import { formatInstant, localTimeToIso } from '../../shared/format/time.ts'
import { useDataSource } from '../../shared/refresh/dataSource.ts'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import AdminName from '../../shared/ui/AdminName.vue'
import { Banner, Button, Card, EmptyState, Input, Select, Skeleton, StatusPill, Table, type PillStatus, type TableColumn } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'

// 意图区（GET /intents，要 audit.read）：近期意图含终态，键集游标分页、不显示总数。
// 自动刷新只重读第一页（已翻出的后续页随之清掉）；翻页期间新增的记录不进入续翻。
const props = defineProps<{ refreshTick: number }>()
const { t, locale } = useI18n()
const session = useSessionStore()
const PAGE_SIZE = '25'

const STATES = ['pending', 'applied', 'failed', 'superseded', 'cancelled'] as const
const route = useRoute()
const initialIntent = typeof route.params['intent'] === 'string' ? route.params['intent'] : ''
const filters = reactive({ state: '', resource: '', operator: '', intent_id: initialIntent, from: '', to: '' })
const from = computed(() => localTimeToIso(filters.from))
const to = computed(() => localTimeToIso(filters.to))
const rangeError = computed(() => {
  if (from.value === null || to.value === null) return 'invalidTime'
  return from.value && to.value && from.value > to.value ? 'invalidRange' : ''
})
let pageVersion = 0
const applied = ref<ListIntentsQuery>({ limit: PAGE_SIZE, ...(initialIntent ? {intent_id:initialIntent} : {}) })

const cfg = refreshConfig()
const source = useDataSource({
  key: 'intents-page',
  fetch: (signal) => useApi().intents(applied.value, signal),
  defaultIntervalMs: cfg.defaultMs,
  minIntervalMs: cfg.minMs,
  backoffMaxMs: cfg.backoffMaxMs,
  storageKey: 'admin-web.refresh.intents',
  onAuthFailed: (e) => session.handleApiError(e),
})

const extra = ref<IntentItem[]>([])
const cursor = ref('')
const loadingMore = ref(false)
const moreFailed = ref(false)
watch(
  source.data,
  (d) => {
    pageVersion++
    loadingMore.value = false
    extra.value = []
    cursor.value = d?.next_cursor ?? ''
    moreFailed.value = false
  },
  { immediate: true },
)
watch(
  () => props.refreshTick,
  () => void source.refresh(),
)

const items = computed(() => [...(source.data.value?.items ?? []), ...extra.value])
const forbidden = computed(() => source.lastError.value?.kind === 'forbidden')
const showSkeleton = computed(() => source.data.value === null && source.lastError.value === null)
const showError = computed(() => source.data.value === null && source.lastError.value !== null)
const stale = computed(() => source.data.value !== null && source.lastError.value !== null)
const errorReason = computed(() => (source.lastError.value ? refreshErrorText(t, source.lastError.value) : ''))

function apply(): void {
  if (rangeError.value) return
  const q: ListIntentsQuery = { limit: PAGE_SIZE }
  if (filters.state !== '') q.state = filters.state as ListIntentsQuery['state']
  if (filters.resource.trim() !== '') q.resource = filters.resource.trim()
  if (filters.operator.trim() !== '') q.operator = filters.operator.trim()
  if (filters.intent_id.trim() !== '') q.intent_id = filters.intent_id.trim()
  if (from.value) q.from = from.value
  if (to.value) q.to = to.value
  applied.value = q
  pageVersion++
  void source.refresh('query')
}
watch(() => route.params['intent'], id => {
  filters.intent_id = typeof id === 'string' ? id : ''
  apply()
})
function reset(): void {
  filters.from = ''
  filters.to = ''
  filters.state = ''
  filters.resource = ''
  filters.operator = ''
  filters.intent_id = ''
  apply()
}
async function loadMore(): Promise<void> {
  if (loadingMore.value || cursor.value === '') return
  const version = pageVersion
  loadingMore.value = true
  moreFailed.value = false
  try {
    const r = await useApi().intents({ ...applied.value, cursor: cursor.value })
    if (version !== pageVersion) return
    extra.value = [...extra.value, ...r.items]
    cursor.value = r.next_cursor
  } catch (e) {
    if (version !== pageVersion) return
    session.handleApiError(e)
    moreFailed.value = true
  } finally {
    if (version === pageVersion) loadingMore.value = false
  }
}

const stateOptions = computed(() => [{ value: '', label: t('pendingView.filters.all') }, ...STATES.map((s) => ({ value: s, label: t(`danger.outcome.state.${s}`) }))])
const columns = computed<TableColumn[]>(() => ['intent', 'kindres', 'group', 'opref', 'state', 'time', 'detail'].map((k) => ({ key: k, label: t(`pendingView.intentColumns.${k}`) })))
const rows = computed(() => items.value as unknown as Record<string, unknown>[])
const asItem = (r: Record<string, unknown>) => r as unknown as IntentItem
const PILL: Record<IntentItem['state'], PillStatus> = { applied: 'healthy', pending: 'stale', failed: 'unhealthy', superseded: 'neutral', cancelled: 'neutral' }
const fmt = (v: string) => (v ? formatInstant(v, locale.value) : '')
</script>

<template>
  <section
    class="sec"
    data-testid="intents-section"
  >
    <div class="head">
      <div>
        <h2 class="h2">
          {{ t('pendingView.intentsTitle') }}
        </h2>
        <p class="desc">
          {{ t('pendingView.intentsDesc') }}
        </p>
      </div>
      <RefreshControl :source="source" />
    </div>

    <Banner
      v-if="source.data.value?.audit_degraded"
      variant="warn"
      data-testid="intents-degraded"
    >
      {{ t('pendingView.intentsDegraded') }}
    </Banner>

    <Card pad="lg">
      <form
        class="filters"
        :aria-label="t('pendingView.filters.label')"
        data-testid="intents-filters"
        @submit.prevent="apply"
      >
        <label class="range-field">
          <span>{{ t('audit.filters.from') }}</span>
          <input
            v-model="filters.from"
            type="datetime-local"
            step="0.001"
            data-testid="intents-filter-from"
          >
        </label>
        <label class="range-field">
          <span>{{ t('pendingView.filters.toInclusive') }}</span>
          <input
            v-model="filters.to"
            type="datetime-local"
            step="0.001"
            data-testid="intents-filter-to"
          >
        </label>
        <Select
          v-model="filters.state"
          :label="t('pendingView.filters.state')"
          :options="stateOptions"
          data-testid="intents-filter-state"
        />
        <Input
          v-model="filters.resource"
          :label="t('pendingView.filters.resource')"
          :hint="t('pendingView.filters.resourceHint')"
          autocomplete="off"
          data-testid="intents-filter-resource"
        />
        <Input
          v-model="filters.operator"
          :label="t('pendingView.filters.operator')"
          autocomplete="off"
          data-testid="intents-filter-operator"
        />
        <Input
          v-model="filters.intent_id"
          :label="t('pendingView.filters.intentId')"
          autocomplete="off"
          data-testid="intents-filter-id"
        />
        <div class="btns">
          <Button
            type="submit"
            :disabled="!!rangeError"
            variant="primary"
            data-testid="intents-apply"
          >
            {{ t('pendingView.filters.apply') }}
          </Button>
          <Button
            data-testid="intents-reset"
            @click="reset"
          >
            {{ t('pendingView.filters.reset') }}
          </Button>
        </div>
      </form>
      <p
        v-if="rangeError"
        class="hint"
        role="alert"
      >
        {{ t(`audit.filters.${rangeError}`) }}
      </p>
    </Card>

    <div
      v-if="showSkeleton"
      data-testid="intents-loading"
    >
      <Skeleton
        :lines="4"
        height="36px"
        :label="t('app.loading')"
      />
    </div>
    <Card
      v-else-if="showError"
      data-testid="intents-error"
    >
      <EmptyState
        :title="forbidden ? t('pendingView.intentsForbidden.title') : t('pendingView.intentsError.title')"
        :description="forbidden ? t('pendingView.intentsForbidden.body') : `${t('pendingView.intentsError.body')} ${errorReason}`"
      >
        <template #actions>
          <Button
            v-if="!forbidden"
            variant="primary"
            data-testid="intents-retry"
            @click="source.refresh()"
          >
            {{ t('overview.retry') }}
          </Button>
        </template>
      </EmptyState>
    </Card>
    <template v-else>
      <p
        v-if="stale"
        class="hint"
        data-testid="intents-stale"
      >
        {{ t('pendingView.intentsStale', { reason: errorReason }) }}
      </p>
      <Card
        v-if="items.length === 0"
        data-testid="intents-empty"
      >
        <EmptyState
          :title="t('pendingView.intentsEmpty.title')"
          :description="t('pendingView.intentsEmpty.body')"
        />
      </Card>
      <Card
        v-else
        pad="none"
        :class="{ staleBody: stale }"
      >
        <Table
          :columns="columns"
          :rows="rows"
          row-key="intent_id"
          density="comfortable"
          :caption="t('pendingView.intentsTitle')"
          data-testid="intents-table"
        >
          <template #cell-intent="{ row }">
            <span class="stack">
              <RouterLink class="mono" :to="{ name: 'entity-intent', params: { intent: asItem(row).intent_id } }">
                {{ asItem(row).intent_id }}
              </RouterLink>
              <small class="mono">{{ asItem(row).derived_request_id }}</small>
            </span>
          </template>
          <template #cell-kindres="{ row }">
            <span class="stack">
              {{ asItem(row).kind }}
              <small>{{ asItem(row).resource }}</small>
            </span>
          </template>
          <template #cell-group="{ row }">
            {{ asItem(row).group }}
          </template>
          <template #cell-opref="{ row }">
            <span class="stack">
              <AdminName :value="asItem(row).operator" />
              <small><AdminName :value="asItem(row).ref" /></small>
            </span>
          </template>
          <template #cell-state="{ row }">
            <span class="stack">
              <StatusPill
                :status="PILL[asItem(row).state] ?? 'neutral'"
                :label="t(`danger.outcome.state.${asItem(row).state}`)"
              />
              <small
                v-if="asItem(row).late"
                class="late"
                :data-testid="`intent-late-${asItem(row).intent_id}`"
              ><span aria-hidden="true">✕ </span>{{ asItem(row).late }}</small>
              <small v-if="asItem(row).uncertain">{{ t('pendingView.uncertain') }}</small>
            </span>
          </template>
          <template #cell-time="{ row }">
            <span class="stack">
              {{ fmt(asItem(row).created_at) }}
              <small v-if="asItem(row).final_at">{{ t('pendingView.finalAt', { time: fmt(asItem(row).final_at) }) }}</small>
            </span>
          </template>
          <template #cell-detail="{ row }">
            <span class="stack">
              {{ asItem(row).reason }}
              <small v-if="asItem(row).last_error">{{ asItem(row).last_error }} · {{ t('pendingView.attempts', { n: asItem(row).attempts }) }}</small>
              <small v-if="asItem(row).source">{{ asItem(row).source }}</small>
            </span>
          </template>
        </Table>
      </Card>
      <div
        v-if="items.length > 0"
        class="more"
      >
        <Button
          v-if="cursor !== ''"
          :disabled="loadingMore"
          data-testid="intents-more"
          @click="loadMore"
        >
          {{ loadingMore ? t('audit.loadingMore') : t('audit.more') }}
        </Button>
        <span
          v-else
          class="hint"
          data-testid="intents-end"
        >{{ t('audit.noMore') }}</span>
        <span
          v-if="moreFailed"
          class="err"
          role="alert"
          data-testid="intents-more-failed"
        >{{ t('pendingView.moreFailed') }}</span>
      </div>
    </template>
  </section>
</template>

<style scoped>
.range-field {
  display: grid;
  gap: var(--sp-1);
}
.range-field input {
  color: var(--text);
  background: var(--surface);
  border: 1px solid var(--border-strong);
  border-radius: var(--radius-sm);
  padding: var(--sp-2);
  font: inherit;
}
.sec {
  display: grid;
  gap: var(--sp-3);
}
.head {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: flex-end;
  gap: var(--sp-4);
}
.h2 {
  margin: 0;
  font-size: 16px;
}
.desc {
  margin: 2px 0 0;
  color: var(--text-2);
  font-size: 14px;
}
.filters {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: var(--sp-3);
}
.btns {
  display: flex;
  gap: var(--sp-2);
}
.hint {
  margin: var(--sp-2) 0 0;
  color: var(--muted);
  font-size: 13px;
}
.err {
  color: var(--bad);
  font-size: 13px;
}
.more {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
}
.staleBody {
  opacity: 0.6;
}
:deep(.cap) {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
.stack {
  display: block;
}
.stack small {
  display: block;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--muted);
}
.stack small.late {
  color: var(--bad);
  font-weight: var(--fw-semibold);
}
.mono {
  font-family: var(--font-mono);
}
</style>
