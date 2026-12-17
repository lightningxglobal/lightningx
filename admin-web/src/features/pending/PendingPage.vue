<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { useI18n } from 'vue-i18n'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Button, Card, EmptyState, Skeleton } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import IntentHistory from './IntentHistory.vue'
import PendingList from './PendingList.vue'

// 待办与意图：①待办＝/state 的 pending[]（只含调用者可见的部分）；②意图＝GET /intents（要 audit.read，含终态）。
// 取消走危险操作骨架（cancelPending）；取消成功后两处都重读，读后核对由对话框自己做。
const { t } = useI18n()
const session = useSessionStore()
const state = useStateSource()
const cancel = useDangerousAction()
const cancelTier = useFeatureTier('pending.cancel')
const canIntents = computed(() => session.has('audit.read'))
const tick = ref(0)

watch(
  () => cancel.result.value,
  (r) => {
    if (r === null) return
    void state.refresh()
    tick.value += 1
  },
)

const checking = ref(false)
const feedback = ref('')
async function checkReceipt(id: string) {
  checking.value = true
  feedback.value = ''
  try {
    const r = await requestJson('GET', ADMIN_BASE + '/operations/' + encodeURIComponent(id), {}) as { result: string }
    feedback.value = r.result === 'applied' ? t('danger.outcome.state.applied') : t('pendingView.uncertain')
    tick.value++
    await state.refresh()
  } catch {
    feedback.value = t('pendingView.checkFailed')
  } finally {
    checking.value = false
  }
}

const data = state.data
const stale = computed(() => data.value !== null && state.lastError.value !== null)
const forbidden = computed(() => state.lastError.value?.kind === 'forbidden')
const errorReason = computed(() => (state.lastError.value ? refreshErrorText(t, state.lastError.value) : ''))
const showSkeleton = computed(() => data.value === null && state.lastError.value === null)
const showError = computed(() => data.value === null && state.lastError.value !== null)
const nowMs = computed(() => state.lastSuccessAt.value ?? Date.now())
const auditBanner = computed(() => data.value?.audit_degraded === true || cancel.auditDegraded.value)
</script>

<template>
  <div
    class="page"
    data-testid="pending-page"
  >
    <div class="head">
      <div>
        <h1 class="h1">
          {{ t('pages.pending') }}
        </h1>
        <p class="sub">
          {{ t('pendingView.subtitle') }}
        </p>
      </div>
    </div>

    <UnresolvedBanner />

    <Banner
      v-if="auditBanner"
      variant="error"
      data-testid="pending-audit-banner"
    >
      <strong>{{ t('danger.audit.title') }}</strong>
      {{ t('danger.audit.body') }}
    </Banner>

    <ReadOnlyNotice v-if="!cancelTier.canWrite.value" />

    <section class="sec">
      <div class="head">
        <div>
          <h2 class="h2">
            {{ t('pendingView.pendingTitle') }}
          </h2>
          <p
            class="desc"
            data-testid="pending-scope-note"
          >
            {{ t('pendingView.scopeNote') }}
          </p>
        </div>
        <RefreshControl :source="state" />
      </div>

      <div
        v-if="showSkeleton"
        data-testid="pending-loading"
      >
        <Skeleton
          :lines="3"
          height="48px"
          :label="t('app.loading')"
        />
      </div>
      <Card
        v-else-if="showError"
        data-testid="pending-error"
      >
        <EmptyState
          :title="forbidden ? t('pendingView.forbidden.title') : t('pendingView.error.title')"
          :description="forbidden ? t('pendingView.forbidden.body') : `${t('pendingView.error.body')} ${errorReason}`"
        >
          <template #actions>
            <Button
              v-if="!forbidden"
              variant="primary"
              data-testid="pending-retry"
              @click="state.refresh()"
            >
              {{ t('overview.retry') }}
            </Button>
          </template>
        </EmptyState>
      </Card>
      <template v-else-if="data">
        <p
          v-if="stale"
          class="hint"
          data-testid="pending-stale"
        >
          {{ t('pendingView.stale', { reason: errorReason }) }}
        </p>
        <div
          :class="{ staleBody: stale }"
          :inert="stale ? true : undefined"
        >
          <p
            v-if="feedback"
            role="status"
          >
            {{ feedback }}
          </p>
          <PendingList
            :can-check="canIntents"
            :checking="checking"
            :rows="data.pending"
            :now-ms="nowMs"
            :can-cancel="cancelTier.canWrite.value"
            @check="checkReceipt"
            @cancel="(intentId) => cancel.begin('cancelPending', { intentId })"
          />
        </div>
      </template>
    </section>

    <IntentHistory
      v-if="canIntents"
      :refresh-tick="tick"
    />
    <p
      v-else
      class="hint"
      data-testid="intents-noperm"
    >
      {{ t('pendingView.intentsNoPermission') }}
    </p>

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
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: flex-end;
  gap: var(--sp-4);
}
.h1 {
  margin: 0;
  font-size: var(--fs-h2);
  line-height: var(--lh-h2);
}
.sub {
  margin: 2px 0 0;
  color: var(--text-2);
}
.sec {
  display: grid;
  gap: var(--sp-3);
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
.hint {
  margin: 0;
  color: var(--muted);
  font-size: 13px;
}
.staleBody {
  opacity: 0.6;
}
</style>
