<script setup lang="ts">
import { localTimeToIso } from '../../shared/format/time.ts'
import { computed, onMounted, onScopeDispose, reactive, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute } from 'vue-router'
import { ApiError, ERR_FORBIDDEN } from '../../api/client.ts'
import { AUDIT_BUSINESSES, useIamApi, type AuditItem, type AuditQuery } from '../../api/iam.ts'
import { formatInstant } from '../../shared/format/time.ts'
import { Banner, Button, Card, EmptyState, Input, Select, Skeleton, StatusPill, Table, type PillStatus, type TableColumn } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'

// 审计记录：「我的操作记录」（所有管理员，只含本人）与「全部审计记录」（仅持 audit.read）。
// 只读：没有任何删除或编辑入口。游标分页：不显示总数，只告知还有没有更多。契约待后端 H 定稿后对齐（mock 先行）。
// 与 /state 的待办视图无关。
const { t, locale } = useI18n()
const session = useSessionStore()
const route = useRoute()
const PAGE_SIZE = '25'

const view = computed<'mine' | 'all'>(() => (route.name === 'audit' ? 'all' : 'mine'))
const canAll = computed(() => session.has('audit.read'))
const allowed = computed(() => view.value === 'mine' || canAll.value)

const filters = reactive({ from: '', to: '', business: '', operator: '' })
const items = ref<AuditItem[]>([])
const nextCursor = ref('')
const hasMore = ref(false)
const degraded = ref(false)
const status = ref<'loading' | 'ok' | 'error' | 'forbidden'>('loading')
const moreFailed = ref(false)
const loadingMore = ref(false)
const filterError = ref<'' | 'invalidRange' | 'invalidTime'>('')
let applied: AuditQuery = {}
let ctrl: AbortController | null = null
let seq = 0

function buildQuery(): AuditQuery | null {
  const from = localTimeToIso(filters.from)
  const to = localTimeToIso(filters.to)
  if (from === null || to === null) {
    filterError.value = 'invalidTime'
    return null
  }
  if (from !== undefined && to !== undefined && from > to) {
    filterError.value = 'invalidRange'
    return null
  }
  filterError.value = ''
  return {
    ...(from !== undefined ? { from } : {}),
    ...(to !== undefined ? { to } : {}),
    ...(filters.business !== '' ? { business: filters.business } : {}),
    ...(view.value === 'all' && filters.operator.trim() !== '' ? { operator: filters.operator.trim() } : {}),
    limit: PAGE_SIZE,
  }
}

function fetchPage(q: AuditQuery, signal: AbortSignal) {
  return view.value === 'all' ? useIamApi().auditRecords(q, signal) : useIamApi().myHistory(q, signal)
}
function fail(e: unknown): 'error' | 'forbidden' {
  if (e instanceof ApiError) {
    session.handleApiError(e)
    if (e.errCode === ERR_FORBIDDEN) return 'forbidden'
  }
  return 'error'
}

async function load(q: AuditQuery): Promise<void> {
  ctrl?.abort()
  ctrl = new AbortController()
  const mine = ++seq
  applied = q
  status.value = 'loading'
  moreFailed.value = false
  try {
    const r = await fetchPage(q, ctrl.signal)
    if (mine !== seq) return
    items.value = r.items
    nextCursor.value = r.next_cursor
    hasMore.value = r.has_more
    degraded.value = r.audit_degraded
    status.value = 'ok'
  } catch (e) {
    if (mine !== seq) return
    items.value = []
    hasMore.value = false
    status.value = fail(e)
  }
}

async function loadMore(): Promise<void> {
  if (loadingMore.value || !hasMore.value) return
  loadingMore.value = true
  moreFailed.value = false
  const mine = seq
  try {
    const r = await fetchPage({ ...applied, cursor: nextCursor.value }, (ctrl ??= new AbortController()).signal)
    if (mine !== seq) return
    items.value = [...items.value, ...r.items]
    nextCursor.value = r.next_cursor
    hasMore.value = r.has_more
    degraded.value = r.audit_degraded
  } catch (e) {
    if (mine !== seq) return
    fail(e)
    moreFailed.value = true
  } finally {
    loadingMore.value = false
  }
}

function apply(): void {
  const q = buildQuery()
  if (q) void load(q)
}
function reset(): void {
  filters.from = ''
  filters.to = ''
  filters.business = ''
  filters.operator = ''
  filterError.value = ''
  void load({ limit: PAGE_SIZE })
}
onMounted(() => {
  if (allowed.value) void load({ limit: PAGE_SIZE })
})
// 两个视图共用同一个组件实例：切换视图就重置筛选并重读。
watch(view, () => {
  if (allowed.value) reset()
})
onScopeDispose(() => ctrl?.abort())

const businessOptions = computed(() => [{ value: '', label: t('audit.filters.all') }, ...AUDIT_BUSINESSES.map((b) => ({ value: b, label: t(`audit.businesses.${b}`) }))])
const PILL: Record<AuditItem['result'], PillStatus> = { applied: 'healthy', failed: 'unhealthy', unknown: 'parse_error', sent_unconfirmed: 'stale' }
const columns = computed<TableColumn[]>(() => ['at', ...(view.value === 'all' ? ['operator'] : []), 'business', 'action', 'target', 'ref', 'result', 'requestId'].map((k) => ({ key: k, label: t(`audit.columns.${k}`) })))
const rows = computed(() => items.value as unknown as Record<string, unknown>[])
const asItem = (r: Record<string, unknown>): AuditItem => r as unknown as AuditItem
const time = (iso: string) => formatInstant(iso, locale.value)
</script>

<template>
  <div
    class="page"
    :data-testid="`audit-page-${view}`"
  >
    <div class="head">
      <div>
        <h1
          class="h1"
          data-testid="audit-title"
        >
          {{ view === 'all' ? t('audit.titleAll') : t('audit.titleMine') }}
        </h1>
        <p class="sub">
          {{ view === 'all' ? t('audit.subtitleAll') : t('audit.subtitleMine') }}
        </p>
      </div>
      <RouterLink
        v-if="view === 'mine' && canAll"
        to="/audit"
        data-testid="audit-switch"
      >
        {{ t('audit.switchToAll') }}
      </RouterLink>
      <RouterLink
        v-else-if="view === 'all'"
        to="/history"
        data-testid="audit-switch"
      >
        {{ t('audit.switchToMine') }}
      </RouterLink>
    </div>

    <Banner
      variant="info"
      data-testid="audit-immutable"
    >
      <strong>{{ t('audit.immutable') }}</strong>
    </Banner>

    <Card
      v-if="!allowed"
      data-testid="audit-forbidden"
    >
      <EmptyState
        :title="t('audit.noPermission.title')"
        :description="t('audit.noPermission.body')"
      />
    </Card>

    <template v-else>
      <Banner
        v-if="degraded"
        variant="warn"
        data-testid="audit-degraded"
      >
        {{ t('audit.degraded') }}
      </Banner>

      <Card pad="lg">
        <form
          class="filters"
          :aria-label="t('audit.filters.label')"
          data-testid="audit-filters"
          @submit.prevent="apply"
        >
          <label class="f">
            <span>{{ t('audit.filters.from') }}</span>
            <input
              v-model="filters.from"
              type="datetime-local"
              data-testid="filter-from"
            >
          </label>
          <label class="f">
            <span>{{ t('audit.filters.to') }}</span>
            <input
              v-model="filters.to"
              type="datetime-local"
              data-testid="filter-to"
            >
          </label>
          <Select
            v-model="filters.business"
            :label="t('audit.filters.business')"
            :options="businessOptions"
            data-testid="filter-business"
          />
          <Input
            v-if="view === 'all'"
            v-model="filters.operator"
            :label="t('audit.filters.operator')"
            :hint="t('audit.filters.operatorHint')"
            autocomplete="off"
            data-testid="filter-operator"
          />
          <div class="btns">
            <Button
              type="submit"
              variant="primary"
              data-testid="filter-apply"
            >
              {{ t('audit.filters.apply') }}
            </Button>
            <Button
              data-testid="filter-reset"
              @click="reset"
            >
              {{ t('audit.filters.reset') }}
            </Button>
          </div>
        </form>
        <p
          v-if="filterError"
          class="err"
          role="alert"
          data-testid="filter-error"
        >
          {{ t(`audit.filters.${filterError}`) }}
        </p>
      </Card>

      <div
        v-if="status === 'loading'"
        data-testid="audit-loading"
      >
        <Skeleton
          :lines="6"
          height="36px"
          :label="t('app.loading')"
        />
      </div>
      <Card
        v-else-if="status === 'forbidden'"
        data-testid="audit-forbidden"
      >
        <EmptyState
          :title="t('audit.noPermission.title')"
          :description="t('audit.noPermission.body')"
        />
      </Card>
      <Card
        v-else-if="status === 'error'"
        data-testid="audit-error"
      >
        <EmptyState
          :title="t('audit.error.title')"
          :description="t('audit.error.body')"
        >
          <template #actions>
            <Button
              variant="primary"
              data-testid="audit-retry"
              @click="apply"
            >
              {{ t('audit.retry') }}
            </Button>
          </template>
        </EmptyState>
      </Card>
      <Card
        v-else-if="items.length === 0"
        data-testid="audit-empty"
      >
        <EmptyState
          :title="t('audit.empty.title')"
          :description="t('audit.empty.body')"
        />
      </Card>
      <Card
        v-else
        pad="none"
      >
        <Table
          :columns="columns"
          :rows="rows"
          row-key="request_id"
          :caption="view === 'all' ? t('audit.titleAll') : t('audit.titleMine')"
          data-testid="audit-table"
        >
          <template #cell-at="{ row }">
            {{ time(asItem(row).at) }}
          </template>
          <template #cell-business="{ row }">
            {{ t(`audit.businesses.${asItem(row).business}`) }}
            <small
              v-if="asItem(row).high_risk"
              class="risk"
            >{{ t('audit.highRisk') }}</small>
          </template>
          <template #cell-result="{ row }">
            <StatusPill
              :status="PILL[asItem(row).result]"
              :label="t(`audit.results.${asItem(row).result}`)"
            />
          </template>
          <template #cell-requestId="{ row }">
            <code>{{ asItem(row).request_id }}</code>
          </template>
        </Table>
        <div
          class="pager"
          data-testid="audit-pager"
        >
          <template v-if="hasMore">
            <span data-testid="audit-has-more">{{ t('audit.hasMore') }}</span>
            <Button
              :loading="loadingMore"
              data-testid="audit-load-more"
              @click="loadMore"
            >
              {{ loadingMore ? t('audit.loadingMore') : t('audit.more') }}
            </Button>
            <span
              v-if="moreFailed"
              class="err"
              role="alert"
              data-testid="audit-more-failed"
            >{{ t('audit.error.title') }}</span>
          </template>
          <span
            v-else
            data-testid="audit-no-more"
          >{{ t('audit.noMore') }}</span>
        </div>
      </Card>
    </template>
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
.sub {
  margin: 4px 0 0;
  color: var(--text-2);
  font-size: 14px;
}
.filters {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: var(--sp-3);
}
.f {
  display: grid;
  gap: 4px;
  font-size: 13px;
  color: var(--text-2);
}
.f input {
  min-height: 36px;
  padding: 0 8px;
  border: 1px solid var(--border-strong);
  border-radius: 8px;
  background: var(--surface);
  color: var(--text);
}
.btns {
  display: flex;
  gap: var(--sp-2);
}
.err {
  margin: var(--sp-2) 0 0;
  color: var(--bad);
  font-size: 13px;
}
.risk {
  margin-left: var(--sp-2);
  color: var(--bad);
}
.pager {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  padding: var(--sp-3) var(--sp-4);
  color: var(--text-2);
  font-size: 13px;
}
</style>
