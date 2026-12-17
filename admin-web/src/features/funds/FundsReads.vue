<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { ApiError } from '../../api/client.ts'
import type { AccountReadResponse } from '../../api/generated/adminApi.ts'
import { useApi } from '../../api/index.ts'
import { cellText, scaledText } from '../../shared/reads/cell.ts'
import { useReadList } from '../../shared/reads/useReadList.ts'
import ReadStatus from '../../shared/reads/ReadStatus.vue'
import { Banner, Button, Card, Input } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { validateNumericId } from '../danger/validate.ts'

// 账户服务的两个读口（risk.read）：账户余额与受限资金（按账户号读）、待结案的资金请求（分页）。行原样展示；
// 下游没提供时明示具名状态，不当 0、不当空。结案入口沿用页面已有的「资金请求结案」操作。
defineProps<{ canClose: boolean }>()
const emit = defineEmits<{ close: [row: { requestId: string; account: string; group: string }] }>()
const { t } = useI18n()
const session = useSessionStore()
const canRead = computed(() => session.has('risk.read'))

// ---- 余额 ----
type BalUi = 'idle' | 'loading' | 'ok' | AccountReadResponse['status'] | 'notFound' | 'error'
const account = ref('')
const balStatus = ref<BalUi>('idle')
const bal = ref<AccountReadResponse | null>(null)
const inputOk = computed(() => validateNumericId(account.value) === null)
let seq = 0
async function loadBalances(): Promise<void> {
  if (!inputOk.value) return
  const mine = ++seq
  balStatus.value = 'loading'
  try {
    const r = await useApi().getAccountBalances(account.value)
    if (mine !== seq) return
    bal.value = r
    balStatus.value = r.status
  } catch (e) {
    if (mine !== seq) return
    bal.value = null
    if (e instanceof ApiError) {
      session.handleApiError(e)
      // 422／1001：账户服务没有这个账户（不是「不支持」）
      balStatus.value = e.errCode === 1001 ? 'notFound' : 'error'
    } else balStatus.value = 'error'
  }
}
const balRows = computed(() => (balStatus.value === 'ok' ? (bal.value?.balances ?? []) : []))
const showFrozen = computed(() => balRows.value.some((r) => 'frozen' in r))
const balNamed = computed(() => (['not_supported', 'unauthorized', 'unknown', 'unavailable', 'not_configured'] as string[]).includes(balStatus.value))

// ---- 待结案资金请求 ----
const reqs = useReadList({ perm: 'risk.read', fetch: (p, s) => useApi().listFundRequests(p, s) })
onMounted(() => {
  if (canRead.value) void reqs.load()
})
defineExpose({ reload: () => reqs.load() })
const str = (v: unknown): string => (typeof v === 'string' ? v : '')
</script>

<template>
  <Card
    pad="lg"
    data-testid="funds-balances"
  >
    <h2 class="h2">
      {{ t('funds.balances.title') }}
    </h2>
    <p class="note">
      {{ t('funds.balances.desc') }}
    </p>
    <p
      v-if="!canRead"
      class="note"
      data-testid="bal-noperm"
    >
      {{ t('funds.balances.noPerm') }}
    </p>
    <template v-else>
      <div class="lookup">
        <Input
          v-model="account"
          :label="t('funds.balances.account')"
          autocomplete="off"
          data-testid="bal-account"
        />
        <Button
          :disabled="!inputOk || balStatus === 'loading'"
          data-testid="bal-load"
          @click="loadBalances()"
        >
          {{ t('funds.balances.load') }}
        </Button>
      </div>
      <p
        v-if="balStatus === 'idle'"
        class="note"
        data-testid="bal-idle"
      >
        {{ t('funds.balances.needInput') }}
      </p>
      <p
        v-else-if="balStatus === 'loading'"
        class="note"
      >
        {{ t('reads.loading') }}
      </p>
      <Banner
        v-else-if="balStatus === 'notFound'"
        variant="warn"
        data-testid="bal-notfound"
      >
        {{ t('funds.balances.notFound') }}
      </Banner>
      <Banner
        v-else-if="balStatus === 'error'"
        variant="warn"
        data-testid="bal-error"
      >
        {{ t('reads.error') }}
      </Banner>
      <Banner
        v-else-if="balNamed"
        variant="warn"
        :data-testid="`bal-${balStatus}`"
      >
        {{ t(`reads.account.${balStatus}`, { reason: bal?.unavailable ?? '' }) }}
      </Banner>
      <template v-else>
        <p
          class="note"
          data-testid="bal-asof"
        >
          {{ t('reads.asOf', { asOf: bal?.as_of ?? '—', source: bal?.source ?? '—' }) }}
        </p>
        <p
          v-if="balRows.length === 0"
          class="note"
          data-testid="bal-empty"
        >
          {{ t('funds.balances.empty') }}
        </p>
        <div
          v-else
          class="wrap"
        >
          <table class="tbl">
            <thead>
              <tr>
                <th scope="col">
                  {{ t('funds.balances.columns.asset') }}
                </th>
                <th scope="col">
                  {{ t('funds.balances.columns.available') }}
                </th>
                <th
                  v-if="showFrozen"
                  scope="col"
                >
                  {{ t('funds.balances.columns.frozen') }}
                </th>
                <th scope="col">
                  {{ t('funds.balances.columns.restricted') }}
                </th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="r in balRows"
                :key="cellText(r['asset'])"
                :data-testid="`bal-row-${cellText(r['asset'])}`"
              >
                <td>{{ cellText(r['asset']) }}</td>
                <td class="num">
                  {{ scaledText(r['available'], r['scale']) }}
                </td>
                <td
                  v-if="showFrozen"
                  class="num"
                >
                  {{ scaledText(r['frozen'], r['scale']) }}
                </td>
                <td class="num">
                  {{ scaledText(r['restricted'], r['scale']) }}
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </template>
    </template>
  </Card>

  <Card
    pad="lg"
    data-testid="funds-requests"
  >
    <h2 class="h2">
      {{ t('funds.requests.title') }}
    </h2>
    <p
      v-if="!canRead"
      class="note"
      data-testid="req-noperm"
    >
      {{ t('funds.requests.noPerm') }}
    </p>
    <template v-else>
      <ReadStatus
        :list="reqs"
        who="account"
        testid="req"
      />
      <p
        v-if="reqs.status.value === 'ok' && reqs.rows.value.length === 0"
        class="note"
        data-testid="req-empty"
      >
        {{ t('funds.requests.empty') }}
      </p>
      <div
        v-else-if="reqs.status.value === 'ok'"
        class="wrap"
      >
        <table class="tbl">
          <thead>
            <tr>
              <th
                v-for="c in ['requestId', 'kind', 'account', 'asset', 'amount', 'state', 'createdAt', 'ref']"
                :key="c"
                scope="col"
              >
                {{ t(`funds.requests.columns.${c}`) }}
              </th>
              <th
                v-if="canClose"
                scope="col"
              >
                {{ t('funds.requests.columns.action') }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="r in reqs.rows.value"
              :key="`${cellText(r['group'])}/${cellText(r['account'])}/${cellText(r['request_id'])}`"
              :data-testid="`req-row-${cellText(r['request_id'])}`"
            >
              <td>{{ cellText(r['request_id']) }}</td>
              <td>{{ cellText(r['kind']) }}</td>
              <td class="num">
                {{ cellText(r['account']) }}
              </td>
              <td>{{ cellText(r['asset']) }}</td>
              <td class="num">
                {{ scaledText(r['amount'], r['scale']) }}
              </td>
              <td>
                {{ cellText(r['state']) }}
                <span v-if="r['alarm'] === 'duplicate_ledger_entries'">{{ t('funds.requests.duplicate') }}</span>
                <span v-else-if="r['alarm'] === 'ledger_contradiction'">{{ t('funds.requests.contradiction') }}</span>
                <span v-else-if="r['alarm'] === 'unknown_risk_group'">{{ t('funds.requests.unknownGroup') }}</span>
              </td>
              <td>{{ cellText(r['created_at']) }}</td>
              <td>{{ cellText(r['ref']) }}</td>
              <td v-if="canClose">
                <Button
                  :disabled="r['block_close'] === true"
                  :data-testid="`req-close-${cellText(r['request_id'])}`"
                  @click="emit('close', { requestId: str(r['request_id']), account: str(r['account']), group: str(r['group']) || str(r['risk_group']) })"
                >
                  {{ t('funds.requests.close') }}
                </Button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <Button
        v-if="reqs.nextCursor.value !== ''"
        :disabled="reqs.moreBusy.value"
        data-testid="req-more"
        @click="reqs.more()"
      >
        {{ t('funds.requests.more') }}
      </Button>
    </template>
  </Card>
</template>

<style scoped>
.h2 {
  margin: 0 0 var(--sp-3);
  font-size: 16px;
}
.note {
  margin: 0 0 var(--sp-2);
  color: var(--muted);
  font-size: 13px;
}
.lookup {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-3);
  flex-wrap: wrap;
  margin-bottom: var(--sp-3);
}
.wrap {
  overflow-x: auto;
}
.tbl {
  border-collapse: collapse;
  width: 100%;
  font-size: 13px;
}
.tbl th,
.tbl td {
  text-align: left;
  padding: 6px 10px;
  border-bottom: 1px solid var(--border);
  white-space: nowrap;
}
.tbl .num {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
</style>
