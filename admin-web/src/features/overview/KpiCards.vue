<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import AppIcon from '../../shared/icons/AppIcon.vue'
import { Card, StatusPill } from '../../shared/ui/index.ts'

// 关键指标：三项都来自 state。24 小时成交额来自公共行情，由 OverviewPage 单独放在 state 分支之外（VolumeCard）。
defineProps<{ ready: number; total: number; unreachable: number; pending: number; waiting: number; late: number }>()
const { t } = useI18n()
</script>

<template>
  <div
    class="kpis"
    data-testid="kpi-row"
  >
    <Card
      class="kpi hero"
      pad="lg"
      data-testid="kpi-ready"
    >
      <div class="lab">
        {{ t('overview.kpiReady') }}
      </div>
      <div class="big">
        {{ ready }}<small>/ {{ total }}</small>
      </div>
      <div class="sub">
        <StatusPill
          :status="ready === total ? 'healthy' : 'unhealthy'"
          :label="ready === total ? t('overview.kpiAllReady') : t('overview.kpiSomeNotReady')"
        />
        <span v-if="unreachable > 0">{{ t('overview.summaryUnreachable', { n: unreachable }) }}</span>
      </div>
    </Card>
    <Card
      class="kpi"
      pad="lg"
      data-testid="kpi-pending"
    >
      <div class="lab">
        {{ t('overview.kpiPending') }}
      </div>
      <div class="big">
        {{ pending }}
      </div>
      <div class="sub">
        {{ waiting > 0 ? t('overview.kpiPendingWaiting', { n: waiting }) : t('overview.kpiPendingNone') }}
      </div>
      <div
        class="scope"
        data-testid="scope-pending"
      >
        {{ t('visibility.onlyVisible') }}
      </div>
    </Card>
    <Card
      class="kpi"
      :class="{ bad: late > 0 }"
      pad="lg"
      data-testid="kpi-late"
      :data-bad="late > 0 ? 'true' : 'false'"
    >
      <div class="lab">
        <AppIcon
          v-if="late > 0"
          name="alert"
        />
        {{ t('overview.kpiLate') }}
      </div>
      <div class="big">
        {{ late }}
      </div>
      <div class="sub">
        <template v-if="late > 0">
          <span aria-hidden="true">✕</span>
          {{ t('overview.kpiLateBody') }}
        </template>
        <template v-else>
          {{ t('overview.kpiLateNone') }}
        </template>
      </div>
      <div
        class="scope"
        data-testid="scope-late"
      >
        {{ t('visibility.onlyVisible') }}
      </div>
    </Card>
  </div>
</template>

<style scoped>
.scope {
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--muted);
}
.kpis {
  display: grid;
  grid-template-columns: 1.4fr 1fr 1fr;
  gap: var(--card-gap);
}
.kpi {
  display: flex;
  flex-direction: column;
  gap: var(--sp-1);
  min-height: 164px;
}
.hero {
  background: var(--hero);
}
.lab {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  font-size: var(--fs-table);
  color: var(--text-2);
}
.big {
  margin-top: 6px;
  font-size: var(--fs-hero);
  line-height: var(--lh-hero);
  font-weight: var(--fw-semibold);
  letter-spacing: -0.02em;
  font-variant-numeric: tabular-nums;
}
.big small {
  margin-left: 2px;
  font-size: 20px;
  font-weight: var(--fw-medium);
  letter-spacing: 0;
  color: var(--muted);
}
.sub {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  margin-top: auto;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--muted);
}
.bad {
  background: var(--bad-bg);
  border-color: color-mix(in srgb, var(--bad) 40%, transparent);
}
.bad .lab,
.bad .big,
.bad .sub {
  color: var(--bad);
}
@media (max-width: 767px) {
  .kpis {
    grid-template-columns: 1fr 1fr;
  }
  .hero {
    grid-column: 1 / -1;
  }
  .kpi {
    min-height: 0;
  }
}
</style>
