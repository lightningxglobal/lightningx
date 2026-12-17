<script setup lang="ts">
import { computed, reactive } from 'vue'
import { useI18n } from 'vue-i18n'
import { ApiError } from '../../api/client.ts'
import { useApi } from '../../api/index.ts'
import { formatInstant } from '../../shared/format/time.ts'
import { Banner, Button } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { execute, stillOpen, type ActionResult } from './execute.ts'
import OutcomeList from './OutcomeList.vue'
import { recordIntact, sameOperator, useUnresolved, type UnresolvedRecord } from './unresolved.ts'

// 待办视图顶部：有未决请求（结果未知／待生效／部分生效）时提示「是否重放核对」。
// 重放只在 whoami 返回的操作员名与记录一致时允许：请求号由「操作员＋方法＋路径＋键」派生，换人重放对后端是全新命令。
const { t, locale } = useI18n()
const session = useSessionStore()
const store = useUnresolved()
const list = computed(() => store.list.value)
const busy = reactive(new Set<string>())
const results = reactive(new Map<string, ActionResult>())
const me = computed(() => session.whoami?.operator ?? '')

const mine = (r: UnresolvedRecord) => sameOperator(r.operator, me.value)
const time = (r: UnresolvedRecord) => formatInstant(new Date(r.at).toISOString(), locale.value)

async function replay(r: UnresolvedRecord): Promise<void> {
  if (r.check !== 'replay' || !mine(r) || !recordIntact(r) || busy.has(r.key)) return
  busy.add(r.key)
  try {
    const res = await execute(useApi(), { operationId: r.operationId, method: r.method, path: r.path, pathArgs: r.pathArgs, body: r.body }, r.key, true)
    if (!res.ok && res.error instanceof ApiError) session.handleApiError(res.error)
    results.set(r.key, res)
    // 终态（全部 applied／确定性失败／确定没发出）才清除这一条。
    if (!stillOpen(res)) store.remove(r.key)
  } finally {
    busy.delete(r.key)
  }
}
const okOf = (k: string) => {
  const r = results.get(k)
  return r?.ok ? r : undefined
}
const failOf = (k: string) => {
  const r = results.get(k)
  return r && !r.ok ? r : undefined
}
function dismiss(r: UnresolvedRecord): void {
  store.remove(r.key)
  results.delete(r.key)
}
</script>

<template>
  <Banner
    v-if="list.length > 0"
    variant="warn"
    data-testid="unresolved-banner"
  >
    <strong data-testid="unresolved-count">{{ t('danger.unresolved.title', { n: list.length }) }}</strong>
    <p class="why">
      {{ t('danger.unresolved.why') }}
    </p>
    <ul class="list">
      <li
        v-for="r in list"
        :key="r.key"
        :data-testid="`unresolved-${r.key}`"
      >
        <div class="line">
          <code>{{ r.method }} {{ r.path }}</code>
          <span>{{ t('danger.unresolved.meta', { time: time(r), operator: r.operator }) }}</span>
          <span>{{ r.check === 'replay' ? t('danger.unresolved.checkReplay') : t('danger.unresolved.checkReadback') }}</span>
        </div>
        <div class="acts">
          <span
            v-if="r.check === 'replay' && !recordIntact(r)"
            data-testid="unresolved-tampered"
          >{{ t('danger.unresolved.tampered') }}</span>
          <Button
            v-else-if="r.check === 'replay' && mine(r)"
            variant="primary"
            :loading="busy.has(r.key)"
            :data-testid="`unresolved-replay-${r.key}`"
            @click="replay(r)"
          >
            {{ t('danger.buttons.replay') }}
          </Button>
          <span
            v-else-if="r.check === 'replay'"
            data-testid="unresolved-other-operator"
          >{{ t('danger.unresolved.otherOperator', { operator: r.operator, me }) }}</span>
          <Button
            v-if="r.check === 'readback'"
            :data-testid="`unresolved-dismiss-${r.key}`"
            @click="dismiss(r)"
          >
            {{ t('danger.unresolved.dismiss') }}
          </Button>
        </div>
        <template v-if="results.get(r.key)">
          <OutcomeList
            v-if="okOf(r.key)"
            :rows="okOf(r.key)?.rows ?? []"
          />
          <p
            v-else
            data-testid="unresolved-result"
          >
            {{ t(failOf(r.key)?.info.i18nKey ?? 'adminErrors.unexpected') }}
          </p>
        </template>
      </li>
    </ul>
  </Banner>
</template>

<style scoped>
.why {
  margin: 4px 0;
  font-size: 13px;
}
.list {
  margin: 0;
  padding: 0;
  list-style: none;
  display: grid;
  gap: 10px;
}
.line {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 12px;
  align-items: center;
  font-size: 13px;
}
.acts {
  margin-top: 4px;
}
</style>
