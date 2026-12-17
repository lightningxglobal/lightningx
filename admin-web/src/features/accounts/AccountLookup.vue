<script setup lang="ts">
import { useRoute } from 'vue-router'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ApiError } from '../../api/client.ts'
import type { AccountReadResponse } from '../../api/generated/adminApi.ts'
import { useApi } from '../../api/index.ts'
import { cellText } from '../../shared/reads/cell.ts'
import { Banner, Button, Input } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { entityPath } from '../../app/commandTargets.ts'

// 账户查询（GET /accounts/{account}，state.read）：账户→用户、账户→风控组。结果只展示；
// 「填入下方表单」是操作员显式点的，绝不自动填。读口没提供时具名降级，写操作表单照常手选。
const emit = defineEmits<{ fill: [v: { account: string; user: string; group: string }] }>()
const props = defineProps<{ filled: boolean }>()
const { t } = useI18n()
const session = useSessionStore()

type Ui = 'idle' | 'loading' | 'ok' | AccountReadResponse['status'] | 'notFound' | 'error'
const account = ref('')
const status = ref<Ui>('idle')
const data = ref<AccountReadResponse | null>(null)
const inputOk = computed(() => entityPath('account',account.value) !== null)
const named = computed(() => (['not_supported', 'unauthorized', 'unknown', 'unavailable', 'not_configured'] as string[]).includes(status.value))
let seq = 0

async function load(): Promise<void> {
  if (!inputOk.value) return
  const mine = ++seq
  status.value = 'loading'
  try {
    const r = await useApi().getAccount(account.value)
    if (mine !== seq) return
    data.value = r
    status.value = r.status
  } catch (e) {
    if (mine !== seq) return
    data.value = null
    if (e instanceof ApiError) {
      session.handleApiError(e)
      status.value = e.errCode === 1001 ? 'notFound' : 'error'
    } else status.value = 'error'
  }
}
const route = useRoute()
watch(() => route.params['account'], (id, previous) => {
  if (typeof id === 'string') {
    account.value = id
    void load()
  } else if (previous) {
    seq++
    account.value = ''
    data.value = null
    status.value = 'idle'
  }
}, { immediate: true })
// 只有读到了用户与风控组才允许填入
const canFill = computed(() => status.value === 'ok' && !!data.value?.group && !!data.value.user_id)
function fill(): void {
  const d = data.value
  if (d && canFill.value) emit('fill', { account: d.account, user: d.user_id ?? '', group: d.group ?? '' })
}
</script>

<template>
  <div data-testid="account-lookup">
    <div class="lookup">
      <Input
        v-model="account"
        :label="t('accounts.lookup.account')"
        :hint="t('accounts.fields.userHint')"
        autocomplete="off"
        data-testid="acct-account"
      />
      <Button
        :disabled="!inputOk || status === 'loading'"
        data-testid="acct-load"
        @click="load()"
      >
        {{ t('accounts.lookup.load') }}
      </Button>
    </div>
    <p
      v-if="status === 'loading'"
      class="note"
    >
      {{ t('reads.loading') }}
    </p>
    <Banner
      v-else-if="status === 'notFound'"
      variant="warn"
      data-testid="acct-notfound"
    >
      {{ t('accounts.lookup.notFound') }}
    </Banner>
    <Banner
      v-else-if="status === 'error'"
      variant="warn"
      data-testid="acct-error"
    >
      {{ t('reads.error') }}
    </Banner>
    <Banner
      v-else-if="named"
      variant="warn"
      :data-testid="`acct-${status}`"
    >
      {{ t(`reads.account.${status}`, { reason: data?.unavailable ?? '' }) }}
    </Banner>
    <template v-else-if="status === 'ok' && data">
      <dl
        class="kv"
        data-testid="acct-result"
      >
        <dt>{{ t('accounts.lookup.user') }}</dt>
        <dd data-testid="acct-user">
          {{ cellText(data.user_id) }}
        </dd>
        <dt>{{ t('accounts.lookup.group') }}</dt>
        <dd data-testid="acct-group">
          {{ cellText(data.group) }}
        </dd>
        <dt>{{ t('accounts.lookup.kind') }}</dt>
        <dd>{{ cellText(data.kind) }}</dd>
        <dt>{{ t('accounts.lookup.status') }}</dt>
        <dd>{{ data.account_status === 'open' ? t('accounts.lookup.open') : cellText(data.account_status) }}</dd>
      </dl>
      <p class="note">
        {{ t('reads.asOf', { asOf: data.as_of ?? '—', source: data.source ?? '—' }) }}
      </p>
      <Button
        :disabled="!canFill"
        data-testid="acct-fill"
        @click="fill()"
      >
        {{ t('accounts.lookup.fill') }}
      </Button>
      <p
        v-if="props.filled"
        class="note"
        data-testid="acct-filled"
      >
        {{ t('accounts.lookup.filled') }}
      </p>
    </template>
  </div>
</template>

<style scoped>
.lookup {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-3);
  flex-wrap: wrap;
  margin-bottom: var(--sp-3);
}
.note {
  margin: var(--sp-2) 0;
  color: var(--text-2);
  font-size: 13px;
}
.kv {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 4px var(--sp-4);
  margin: 0 0 var(--sp-2);
  font-size: 14px;
}
.kv dt {
  color: var(--text-2);
}
.kv dd {
  margin: 0;
  font-variant-numeric: tabular-nums;
}
</style>
