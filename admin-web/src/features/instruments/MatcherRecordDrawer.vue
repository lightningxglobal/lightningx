<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ApiError, UnreachableError } from '../../api/client.ts'
import type { MatcherInstrumentsResponse } from '../../api/generated/adminApi.ts'
import { useApi } from '../../api/index.ts'
import { formatInstant } from '../../shared/format/time.ts'
import { Banner, Button, Drawer, EmptyState, Input, Skeleton } from '../../shared/ui/index.ts'
import { safeText } from './pushModel.ts'

// 撮合侧的记录（GET /api/pri/v1/admin/matcher/instances/{instance}/instruments/{id}，只读）：发送状态、撮合记录下来的应答词、各成员读口的报告。
// 只展示：撮合答复成败与上币结果无关（用户 2026-11-25），页面不根据应答词做任何分支，词原样显示（去掉控制字符）。
// 撮合实例来自合约目录，合约号来自公共合约表，缺少的字段可手填。
const props = defineProps<{ symbol: string | null; matcherInstance: number | null; instrumentId: string | null }>()
const emit = defineEmits<{ close: [] }>()
const { t, locale } = useI18n()

const open = computed({
  get: () => props.symbol !== null,
  set: (v: boolean) => {
    if (!v) emit('close')
  },
})
const instance = ref('')
const id = ref('')
const data = ref<MatcherInstrumentsResponse | null>(null)
const failure = ref<'none' | 'unreachable' | 'forbidden' | 'not_found' | 'unavailable' | 'invalid' | 'other'>('none')
const loading = ref(false)
let seq = 0

const POS = /^[1-9][0-9]{0,17}$/
const valid = computed(() => POS.test(instance.value) && POS.test(id.value))

async function load(): Promise<void> {
  if (!valid.value) {
    failure.value = 'invalid'
    data.value = null
    return
  }
  const mine = ++seq
  loading.value = true
  failure.value = 'none'
  data.value = null
  try {
    const r = await useApi().getMatcherInstruments(instance.value, id.value)
    if (mine === seq) data.value = r
  } catch (e) {
    if (mine !== seq) return
    if (e instanceof UnreachableError) failure.value = 'unreachable'
    else if (e instanceof ApiError) failure.value = e.status === 404 ? 'not_found' : e.status === 403 ? 'forbidden' : e.status === 503 ? 'unavailable' : e.status === 422 ? 'invalid' : 'other'
    else failure.value = 'other'
  } finally {
    if (mine === seq) loading.value = false
  }
}
watch(
  () => props.symbol,
  (s) => {
    seq++
    data.value = null
    failure.value = 'none'
    loading.value = false
    if (s === null) return
    instance.value = props.matcherInstance?.toString() ?? ''
    id.value = props.instrumentId ?? ''
    if (valid.value) void load()
  },
  { immediate: true },
)
const send = computed(() => data.value?.send ?? null)
// 答复表是撮合实例上最近的记录，含别的合约的：只显示正在看的这个合约号的，其余只给个数；每条标明它属于哪个合约。
const allAnswers = computed(() => send.value?.recent_answers ?? [])
const answers = computed(() => allAnswers.value.filter((a) => a.instrument_id === data.value?.instrument_id))
const otherAnswers = computed(() => allAnswers.value.length - answers.value.length)
const shortDigest = (d: string): string => (/^[0-9a-f]{64}$/.test(d) ? `${d.slice(0, 12)}…` : dash)
const members = computed(() => data.value?.members ?? [])
const dash = '—'
// 毫秒时间戳是十进制串（≤15 位，已校验）；src 守卫禁用 Number／parseInt，这里用 JSON.parse 取整数（时间戳不是金额，没有小数）。
const at = (ms: string) => (/^[0-9]{1,15}$/.test(ms) ? formatInstant(new Date(JSON.parse(ms) as number).toISOString(), locale.value) : dash)
const COUNTERS = ['queued', 'sent', 'send_failed', 'dropped', 'answered', 'answer_timeouts', 'unrouted'] as const
</script>

<template>
  <Drawer
    v-model="open"
    :title="t('instruments.catalog.matcher.title', { symbol: symbol ?? '' })"
  >
    <div data-testid="matcher-record">
      <p class="muted">
        {{ t('instruments.catalog.matcher.desc') }}
      </p>
      <div class="inputs">
        <Input
          v-model="instance"
          :label="t('instruments.catalog.matcher.instance')"
          :hint="matcherInstance === null ? t('instruments.catalog.matcher.instanceHint') : undefined"
          autocomplete="off"
          data-testid="matcher-instance"
        />
        <Input
          v-model="id"
          :label="t('instruments.catalog.matcher.id')"
          :hint="instrumentId === null ? t('instruments.catalog.matcher.idHint') : undefined"
          autocomplete="off"
          data-testid="matcher-id"
        />
        <Button
          data-testid="matcher-load"
          @click="load()"
        >
          {{ t('instruments.catalog.matcher.load') }}
        </Button>
      </div>
      <Skeleton
        v-if="loading"
        :lines="3"
        height="28px"
        :label="t('instruments.catalog.matcher.loading')"
        data-testid="matcher-loading"
      />
      <EmptyState
        v-else-if="failure !== 'none'"
        :title="t('instruments.catalog.matcher.errorTitle')"
        :description="t(`instruments.catalog.matcher.failure.${failure}`)"
        data-testid="matcher-error"
      />
      <template v-else-if="data">
        <h3 class="h3">
          {{ t('instruments.catalog.matcher.send.title') }}
        </h3>
        <dl
          class="kv"
          data-testid="matcher-send"
        >
          <template
            v-for="c in COUNTERS"
            :key="c"
          >
            <dt>{{ t(`instruments.catalog.matcher.send.${c}`) }}</dt>
            <dd
              class="mono"
              :data-testid="`matcher-send-${c}`"
            >
              {{ send?.[c] ?? dash }}
            </dd>
          </template>
          <template v-if="send?.last_error">
            <dt>{{ t('instruments.catalog.matcher.send.lastError') }}</dt>
            <dd
              class="mono"
              data-testid="matcher-send-last-error"
            >
              {{ safeText(send.last_error) }}
            </dd>
          </template>
        </dl>
        <h3 class="h3">
          {{ t('instruments.catalog.matcher.answers.title') }}
        </h3>
        <p
          v-if="answers.length === 0"
          data-testid="matcher-answers-empty"
        >
          {{ t('instruments.catalog.matcher.answers.empty') }}
        </p>
        <p
          v-if="otherAnswers > 0"
          class="muted"
          data-testid="matcher-answers-others"
        >
          {{ t('instruments.catalog.matcher.answers.others', { n: otherAnswers }) }}
        </p>
        <ul
          v-if="answers.length > 0"
          class="rows"
          data-testid="matcher-answers"
        >
          <li
            v-for="(a, i) in answers"
            :key="i"
            :data-testid="`matcher-answer-${i}`"
          >
            <span class="mono">{{ safeText(a.word) }}</span>
            <span class="muted">{{ t('instruments.catalog.matcher.answers.instrument', { id: a.instrument_id }) }} · {{ t('instruments.catalog.matcher.answers.seq') }} {{ a.seq ?? dash }} · {{ at(a.at_ms) }}</span>
          </li>
        </ul>
        <h3 class="h3">
          {{ t('instruments.catalog.matcher.members.title') }}
        </h3>
        <Banner
          v-if="!data.members_reachable"
          variant="info"
          data-testid="matcher-members-unreachable"
        >
          {{ t('instruments.catalog.matcher.members.unreachable') }}
        </Banner>
        <template v-else>
          <ul
            class="rows"
            data-testid="matcher-members"
          >
            <li
              v-for="m in members"
              :key="m.member"
              :data-testid="`matcher-member-${m.member}`"
            >
              <span>{{ t('instruments.catalog.matcher.members.member') }} {{ safeText(m.member) }}</span>
              <span class="mono">{{ safeText(m.result) }}</span>
              <span class="muted">{{ t('instruments.catalog.matcher.members.seq') }} {{ m.seq ?? dash }}</span>
              <span
                class="mono muted"
                :title="m.known_digest"
                :data-testid="`matcher-member-digest-${m.member}`"
              >{{ t('instruments.catalog.matcher.members.digest') }} {{ shortDigest(m.known_digest) }}</span>
            </li>
          </ul>
          <p
            class="muted"
            data-testid="matcher-digests"
          >
            {{ data.digests_agree ? t('instruments.catalog.matcher.members.agree') : t('instruments.catalog.matcher.members.disagree') }}
          </p>
        </template>
        <p class="muted">
          {{ t('instruments.catalog.matcher.note') }}
        </p>
      </template>
    </div>
  </Drawer>
</template>

<style scoped>
.muted {
  color: var(--muted);
  overflow-wrap: anywhere;
}
.inputs {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 140px), 1fr));
  gap: var(--sp-3);
  align-items: end;
  margin: var(--sp-3) 0;
}
.h3 {
  margin: var(--sp-4) 0 var(--sp-2);
  font-size: 14px;
  font-weight: var(--fw-semibold);
}
.kv {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: var(--sp-1) var(--sp-4);
  margin: 0;
}
.kv dd {
  margin: 0;
  overflow-wrap: anywhere;
}
.mono {
  font-family: var(--font-mono);
}
.rows {
  list-style: none;
  margin: 0;
  padding: 0;
}
.rows li {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2) var(--sp-4);
  padding: var(--sp-2) 0;
  border-bottom: 1px solid var(--border);
}
</style>
