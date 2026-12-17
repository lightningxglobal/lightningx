<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import WriteOnly from '../../shared/access/WriteOnly.vue'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { Banner, Button, Card } from '../../shared/ui/index.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import StatusPanel from '../danger/StatusPanel.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import { commandActions } from '../../app/commandTargets.ts'
import { ACTIONS, type ActionId } from '../danger/actions.ts'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { useQueryPrefill } from '../danger/useQueryPrefill.ts'
import { useInstrumentsSource } from '../market/useMarketSources.ts'
import { useStateSource } from '../overview/useStateSource.ts'

// 交易控制（trade.stop／trade.resume）：暂停、恢复、只许平仓、风控受理开关。每个入口开一个危险操作对话框。
// 档位只决定入口显隐；权威在后端（被拒＝2014）。
const { t } = useI18n()
const state = useStateSource()
const instruments = useInstrumentsSource()
const action = useDangerousAction()
const cancel = useDangerousAction()
const stop = useFeatureTier('trade.stop')
const resume = useFeatureTier('trade.resume')

const anyWrite = computed(() => stop.canWrite.value || resume.canWrite.value)
// 下币引导的链接：?open=closeOnly&instrument=<合约> 只打开「只许平仓」表单并预填合约，不提交。
useQueryPrefill((open, instrument) => {
  const id = commandActions['/trading'].find(id => id === open)
  if (!id || !(ACTIONS[id].feature === 'trade.stop' ? stop.canWrite.value : resume.canWrite.value)) return false
  action.begin(id, { instrument })
  return true
})
const auditBanner = computed(() => state.data.value?.audit_degraded === true || action.auditDegraded.value || cancel.auditDegraded.value)

interface Section {
  key: string
  feature: 'trade.stop' | 'trade.resume'
  actions: ActionId[]
}
const SECTIONS: Section[] = [
  { key: 'halt', feature: 'trade.stop', actions: ['haltAll', 'haltInstrument'] },
  { key: 'resume', feature: 'trade.resume', actions: ['resumeAll', 'resumeInstrument', 'loosenToCloseOnly'] },
  { key: 'closeOnly', feature: 'trade.stop', actions: ['closeOnly'] },
  { key: 'service', feature: 'trade.stop', actions: ['serviceClose'] },
  { key: 'serviceOpen', feature: 'trade.resume', actions: ['serviceOpen'] },
]
const tierOf = (f: 'trade.stop' | 'trade.resume') => (f === 'trade.stop' ? stop.tier.value : resume.tier.value)
</script>

<template>
  <div
    class="page"
    data-testid="trading-control-page"
  >
    <div class="head">
      <h1 class="h1">
        {{ t('pages.tradingControl') }}
      </h1>
      <RefreshControl :source="state" />
    </div>

    <UnresolvedBanner />

    <Banner
      v-if="auditBanner"
      variant="error"
      data-testid="control-audit-banner"
    >
      <strong>{{ t('danger.audit.title') }}</strong>
      {{ t('danger.audit.body') }}
    </Banner>

    <ReadOnlyNotice v-if="!anyWrite" />

    <Card pad="lg">
      <StatusPanel :source="state" />
    </Card>

    <Card
      v-for="s in SECTIONS"
      :key="s.key"
      pad="lg"
      :data-testid="`section-${s.key}`"
    >
      <h2 class="h2">
        {{ t(`tradeControl.sections.${s.key}.title`) }}
      </h2>
      <p class="desc">
        {{ t(`tradeControl.sections.${s.key}.desc`) }}
      </p>
      <WriteOnly
        :feature="s.feature"
        :notice="false"
      >
        <div class="btns">
          <Button
            v-for="id in s.actions"
            :key="id"
            :variant="id === 'haltAll' || id === 'serviceClose' ? 'danger' : 'secondary'"
            :data-testid="`open-${id}`"
            @click="action.begin(id)"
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
        {{ t('tradeControl.noAccess') }}
      </p>
    </Card>

    <DangerDialog
      :action="action"
      :state="state"
      :instruments="instruments.data.value ?? []"
      @cancel-intent="(intentId) => cancel.begin('cancelPending', { intentId })"
    />
    <DangerDialog
      :action="cancel"
      :state="state"
      :instruments="[]"
    />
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
</style>
