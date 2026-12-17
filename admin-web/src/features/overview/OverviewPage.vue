<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { PendingIntent } from '../../api/types.ts'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Button, Card, EmptyState, Skeleton } from '../../shared/ui/index.ts'
import { useInstrumentsSource } from '../market/useMarketSources.ts'
import GroupCard from './GroupCard.vue'
import KpiCards from './KpiCards.vue'
import PendingIntents from './PendingIntents.vue'
import VolumeCard from './VolumeCard.vue'
import SubsystemMatrix from './SubsystemMatrix.vue'
import { summarize, useStateSource } from './useStateSource.ts'

const { t } = useI18n()
const source = useStateSource()
const instruments = useInstrumentsSource()
const contractNames = computed(() => {
  const names = new Map<string, string>()
  if (instruments.lastError.value) return names
  for (const row of instruments.data.value ?? []) {
    if (row.instrument !== undefined) names.set(String(row.instrument), row.symbol)
  }
  return names
})

const state = source.data
const stale = computed(() => state.value !== null && source.lastError.value !== null)
const summary = computed(() => (state.value ? summarize(state.value) : null))
const forbidden = computed(() => source.lastError.value?.kind === 'forbidden')
const errorReason = computed(() => (source.lastError.value ? refreshErrorText(t, source.lastError.value) : ''))
const showSkeleton = computed(() => state.value === null && source.lastError.value === null && (source.status.value === 'loading' || source.refreshing.value))
const showError = computed(() => state.value === null && source.lastError.value !== null)
const showEmptyNoData = computed(() => state.value === null && !showSkeleton.value && !showError.value)
const showContent = computed(() => state.value !== null && summary.value !== null && state.value.groups.length > 0)

const lateIntents = computed<PendingIntent[]>(() => (state.value?.pending ?? []).filter((p) => p.late !== undefined && p.late !== ''))
const waiting = computed(() => (state.value?.pending ?? []).filter((p) => p.state === 'pending').length)
</script>

<template>
  <div
    class="page"
    data-testid="overview-page"
  >
    <div class="head">
      <div class="title">
        <span class="brand">Matching / Operations</span>
        <h1 class="h1">
          {{ t('pages.overview') }}
        </h1>
        <!-- 副标题的「全平台未停止新委托」等结论来自 state：数据陈旧时与正文一起灰显并对读屏隐藏。 -->
        <p
          v-if="summary && state && state.groups.length > 0"
          class="sub"
          :class="{ 'stale-text': stale }"
          :aria-hidden="stale ? 'true' : undefined"
          data-testid="platform-status"
        >
          {{ t('overview.subtitle') }} ·
          {{ t('overview.summaryOk', { ready: summary.ready, total: summary.total }) }}
          <template v-if="summary.unreachable > 0">
            ；{{ t('overview.summaryUnreachable', { n: summary.unreachable }) }}
          </template>
          <template v-if="summary.platformHalt">
            ；{{ t('overview.haltPlatform') }}
          </template>
          <template v-else-if="summary.haltUnknown > 0">
            ；<span data-testid="halt-unknown">{{ t('overview.haltUnknown', { n: summary.haltUnknown }) }}</span>
          </template>
          <template v-else>
            ；<span data-testid="halt-none">{{ t('overview.haltNone') }}</span>
          </template>
        </p>
        <p
          v-else
          class="sub"
        >
          {{ t('overview.subtitle') }}
        </p>
      </div>
      <RefreshControl :source="source" />
    </div>

    <Banner
      v-if="state?.audit_degraded"
      variant="error"
      :class="{ 'stale-text': stale }"
      :aria-hidden="stale ? 'true' : undefined"
      data-testid="audit-degraded-banner"
    >
      <strong>{{ t('overview.auditBannerTitle') }}</strong>
      {{ t('overview.auditBannerBody') }}
    </Banner>

    <!-- 24 小时成交额来自公共行情，有自己的数据源与加载／失败／旧数据状态：放在 state 分支之外，
         state 加载中、失败、数据变旧灰显时它都照常显示，反过来也一样。 -->
    <VolumeCard />

    <div
      v-if="showSkeleton"
      data-testid="overview-loading"
    >
      <Skeleton
        :lines="4"
        height="64px"
        :label="t('app.loading')"
      />
    </div>

    <Card
      v-else-if="showError"
      data-testid="overview-error"
    >
      <EmptyState
        :title="t('overview.errorTitle')"
        :description="forbidden ? t('overview.forbiddenBody') : errorReason"
      >
        <template #actions>
          <Button
            variant="primary"
            @click="source.refresh()"
          >
            {{ t('overview.retry') }}
          </Button>
        </template>
      </EmptyState>
    </Card>

    <Card
      v-else-if="showEmptyNoData || (state && state.groups.length === 0)"
      data-testid="overview-empty"
    >
      <EmptyState
        :title="t('overview.emptyTitle')"
        :description="t('overview.emptyBody')"
      >
        <template #actions>
          <Button @click="source.refresh()">
            {{ t('overview.retry') }}
          </Button>
        </template>
      </EmptyState>
    </Card>

    <div
      v-else-if="showContent && state && summary"
      class="body"
      :class="{ stale }"
      :data-stale="stale ? 'true' : 'false'"
      data-testid="overview-content"
    >
      <p
        v-if="stale"
        class="stale-note"
        data-testid="stale-note"
      >
        {{ t('overview.staleNote') }}
      </p>
      <div
        class="inner"
        :aria-hidden="stale ? 'true' : undefined"
        :inert="stale ? true : undefined"
        data-testid="overview-inner"
      >
        <Banner
          v-if="lateIntents.length > 0"
          variant="error"
          data-testid="late-alert"
        >
          <strong>{{ t('overview.lateTitle', { n: lateIntents.length }) }}</strong>
          <ul class="late-list">
            <li
              v-for="p in lateIntents"
              :key="p.intent_id"
            >
              <span class="mono">{{ t('overview.lateLine', { id: p.intent_id, late: p.late }) }}</span>
            </li>
          </ul>
        </Banner>

        <KpiCards
          :ready="summary.ready"
          :total="summary.total"
          :unreachable="summary.unreachable"
          :pending="state.pending.length"
          :waiting="waiting"
          :late="summary.late"
        />

        <section class="sec">
          <h2 class="h2">
            {{ t('overview.groupsTitle') }}
          </h2>
          <div class="cards">
            <GroupCard
              v-for="g in state.groups"
              :key="g.group"
              :group="g"
              :contract-names="contractNames"
              :data-testid="`group-card-${g.group}`"
            />
          </div>
        </section>

        <section class="sec">
          <h2 class="h2">
            {{ t('overview.pendingTitle') }}
          </h2>
          <PendingIntents :rows="state.pending" />
        </section>
      </div>
    </div>

    <SubsystemMatrix />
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
.head {
  border: 1px solid var(--border);
  border-radius: 18px;
  padding: clamp(20px, 3.2vw, 46px);
  background: linear-gradient(112deg, var(--surface), color-mix(in srgb, var(--primary) 12%, var(--surface)));
}
.brand {
  display: block;
  margin-bottom: 14px;
  font-size: var(--fs-caption);
  letter-spacing: 0.12em;
  font-weight: var(--fw-semibold);
  color: var(--text-2);
  text-transform: uppercase;
}
.h1 {
  margin: 0;
  font-size: clamp(28px, 3.2vw, 46px);
  line-height: 1.2;
  font-weight: var(--fw-semibold);
  letter-spacing: -0.01em;
}
.sub {
  margin: 2px 0 0;
  color: var(--text-2);
}
.stale-text {
  opacity: 0.55;
  filter: grayscale(1);
}
.h2 {
  margin: 0 0 var(--sp-4);
  font-size: 18px;
  line-height: 26px;
  font-weight: var(--fw-semibold);
}
.body,
.inner {
  display: flex;
  flex-direction: column;
  gap: var(--sp-6);
}
.sec {
  margin-top: var(--sp-2);
}
.stale .inner {
  opacity: 0.55;
  filter: grayscale(1);
}
.stale-note {
  margin: 0;
  color: var(--muted);
}
.cards {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(min(100%, 420px), 1fr));
  gap: var(--card-gap);
}
.mono {
  font-family: var(--font-mono);
}
.late-list {
  margin: var(--sp-1) 0 0;
  padding-left: var(--sp-4);
}
</style>
