<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { formatUtcInstant } from '../../shared/format/time.ts'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Card, StatusPill } from '../../shared/ui/index.ts'
import { HEALTH_PILL, itemHealth } from '../subsystems/health.ts'
import { useSubsystemsSource } from '../subsystems/useSubsystemsSource.ts'

// Both views use the same health snapshot. Site assignments come from the probe inventory.
const { t } = useI18n()
// 下面另有一块「子系统健康」：数据是 adminapid 对已配置子系统的探测（GET /api/pri/v1/admin/subsystems），与子系统页同一个数据源。
const subs = useSubsystemsSource()
const list = computed(() => subs.data.value?.subsystems ?? [])
const rows = computed(() => list.value.filter((x) => x.configured).map((x) => ({ item: x, h: itemHealth(x) })))
const err = subs.lastError
const errText = computed(() => (err.value ? (err.value.kind === 'forbidden' ? t('overview.healthMatrixForbidden') : t('overview.healthMatrixError', { reason: refreshErrorText(t, err.value) })) : ''))
// 读失败时即使还留着旧数据也不显示状态：旧的「正常」不能当现在的正常。
const showRows = computed(() => subs.data.value !== null && err.value === null)
const fetched = computed(() => formatUtcInstant(subs.lastSuccessAt.value))
const siteRows = computed(() => rows.value.map(({ item, h }) => ({
  item,
  probes: h?.members.length ? h.members : h ? [h] : [],
})))
const sites = computed(() => [...new Set(siteRows.value.flatMap(r => r.probes.map(p => p.site ?? '')))].sort())
</script>

<template>
  <section
    class="sec"
    data-testid="health-matrix"
  >
    <div class="sec-h">
      <h2>{{ t('overview.healthMatrixTitle') }}</h2>
      <small>{{ t('overview.healthMatrixHint') }}</small>
      <small data-testid="health-last-fetch">{{ fetched ? t('subsystems.hl.lastFetch', { time: fetched }) : t('refresh.neverSucceeded') }}</small>
    </div>
    <Card pad="none">
      <p
        v-if="err"
        class="msg"
        data-testid="health-matrix-error"
      >
        {{ errText }}
      </p>
      <p
        v-else-if="subs.data.value === null"
        class="msg"
        data-testid="health-matrix-loading"
      >
        {{ t('overview.healthMatrixLoading') }}
      </p>
      <p
        v-else-if="rows.length === 0"
        class="msg"
        data-testid="health-matrix-empty"
      >
        {{ t('overview.healthMatrixEmpty') }}
      </p>
      <template v-if="showRows">
        <div
          v-for="r in rows"
          :key="r.item.id"
          class="hrow"
          :data-testid="`health-row-${r.item.id}`"
          :data-status="r.h?.status ?? 'none'"
        >
          <div class="rname">
            <b>{{ r.item.name }}</b>
            <small v-if="r.item.readonly">{{ t('overview.healthMatrixReadonly') }}</small>
            <small v-if="r.h && r.h.members.length > 0">{{ t('overview.healthMatrixMembers', { n: r.h.members.length }) }}</small>
          </div>
          <div
            v-if="r.h"
            class="hcell"
          >
            <StatusPill
              :status="HEALTH_PILL[r.h.status]"
              :label="t(`subsystems.hl.status.${r.h.status}`)"
            />
            <span
              v-if="r.h.probeError"
              class="dep"
            >{{ t(`subsystems.hl.probeError.${r.h.probeError}`) }}</span>
            <span class="dep">
              {{ t('subsystems.hl.checkedAt') }}
              <time v-if="formatUtcInstant(r.h.checkedAt)" :datetime="r.h.checkedAt">{{ formatUtcInstant(r.h.checkedAt) }}</time>
              <template v-else>—</template>
            </span>
          </div>
        </div>
      </template>
    </Card>
  </section>
  <section v-if="showRows && sites.length" class="sec" data-testid="site-matrix">
    <div class="sec-h"><h2>{{ t('overview.subsystemsTitle') }}</h2></div>
    <Card pad="none" class="matrix">
      <table>
        <thead><tr>
          <th scope="col">{{ t('overview.subsystemColumn') }}</th>
          <th v-for="site in sites" :key="site" scope="col">{{ site || t('overview.siteUnknown') }}</th>
        </tr></thead>
        <tbody>
          <tr v-for="row in siteRows" :key="row.item.id">
            <th scope="row">{{ row.item.name }}</th>
            <td v-for="site in sites" :key="site">
              <div v-for="(probe, index) in row.probes.filter(p => (p.site ?? '') === site)" :key="index" class="probe">
                <b v-if="probe.source">{{ probe.source }}</b>
                <StatusPill :status="HEALTH_PILL[probe.status]" :label="t(`subsystems.hl.status.${probe.status}`)" />
                <small v-if="probe.probeError">{{ t(`subsystems.hl.probeError.${probe.probeError}`) }}</small>
                <time v-if="formatUtcInstant(probe.checkedAt)" :datetime="probe.checkedAt">{{ formatUtcInstant(probe.checkedAt) }}</time>
              </div>
              <small v-if="!row.probes.some(p => (p.site ?? '') === site)">{{ t('overview.noSiteMember') }}</small>
            </td>
          </tr>
        </tbody>
      </table>
    </Card>
  </section>
</template>

<style scoped>
.sec-h {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: var(--sp-1) var(--sp-3);
  margin: 0 0 var(--sp-4);
}
.sec-h h2 {
  margin: 0;
  font-size: 18px;
  line-height: 26px;
  font-weight: var(--fw-semibold);
}
.sec-h small {
  color: var(--muted);
  font-size: var(--fs-table);
}
.matrix { overflow-x: auto; }
.matrix table { border-collapse: collapse; width: 100%; }
.matrix th, .matrix td { padding: 12px 18px; text-align: start; vertical-align: top; border-bottom: 1px solid var(--hairline); }
.matrix thead { background: var(--surface-2); }
.probe { display: grid; gap: 5px; justify-items: start; margin: 4px 0; }
.probe time, .matrix small { font-size: var(--fs-caption); color: var(--muted); }
.rname b {
  display: block;
  font-size: 15px;
  line-height: 22px;
  font-weight: var(--fw-semibold);
}
.rname small {
  font-size: var(--fs-caption);
  color: var(--muted);
}
.msg {
  margin: 0;
  padding: var(--sp-4) var(--sp-6);
  color: var(--muted);
}
.hrow {
  display: grid;
  grid-template-columns: 1.4fr 2fr;
  align-items: center;
  min-height: 56px;
  padding: 0 var(--sp-6);
  border-top: 1px solid var(--hairline);
}
.hrow:first-child {
  border-top: 0;
}
.hcell {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--sp-1) var(--sp-3);
  padding: var(--sp-3) 0;
}
.rname small {
  display: block;
}
.dep {
  font-size: var(--fs-caption);
  color: var(--muted);
}
@media (max-width: 767px) {
  .hrow { grid-template-columns: 1fr; padding: var(--sp-4); }
}
</style>
