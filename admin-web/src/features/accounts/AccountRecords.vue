<script setup lang="ts">
import { ApiError, BadResponseError } from '../../api/client.ts'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { useSessionStore } from '../../stores/session.ts'
import { Button, Card } from '../../shared/ui/index.ts'

const props = defineProps<{ funds?: boolean }>()
const session = useSessionStore()
const { locale, t } = useI18n()
const cn = computed(() => locale.value.startsWith('zh'))
const user = ref('')
const source = ref(props.funds ? 'insurance-ledger' : 'status')
const level = ref(0)
const reason = ref('')
const proof = ref('')
const busy = ref(false)
const message = ref('')
const data = ref<Record<string, unknown>>({})
const pending = ref('')
const valid = computed(() => /^[1-9]\d*$/.test(user.value))
const sources = computed(() => props.funds ? {
  'insurance-ledger': cn.value ? '保险基金流水' : 'Insurance ledger',
  'commission-balances': cn.value ? '已记录净手续费（非账户余额）' : 'Recorded net fees (not balance)',
  'fund-requests?kind=transfer': cn.value ? '划转' : 'Transfers',
  'fund-requests?kind=withdrawal': cn.value ? '提现' : 'Withdrawals',
  'fund-requests?kind=deposit': cn.value ? '充值' : 'Deposits',
} : { status: cn.value ? '用户状态' : 'User status', accounts: cn.value ? '名下账户' : 'Accounts', mail: cn.value ? '邮件投递' : 'Delivery attempts' })
watch([user, source], () => { data.value = {}; message.value = ''; proof.value = ''; reason.value = '' })

async function run(action: 'query' | 'apply' | 'lookup') {
  if (busy.value) return
  busy.value = true
  message.value = ''
  const write = action === 'apply'
  const code = proof.value
  proof.value = ''
  const path = props.funds ? source.value : 'users/' + user.value + '/' + (write ? 'kyc' : source.value)
  if (write) pending.value = crypto.randomUUID()
  const headers: Record<string, string> = {}
  if (action !== 'query') headers['Idempotency-Key'] = pending.value
  if (write) headers['X-Admin-TOTP'] = code
  try {
    const response = await requestJson(write ? 'POST' : 'GET', ADMIN_BASE + '/' + (action === 'lookup' ? 'operations/by-key' : path),
      headers, write ? { reason: reason.value, level: level.value } : undefined) as Record<string, unknown>
    data.value = response
    if (response['result'] === 'applied' || response['result'] === 'failed') pending.value = ''
  } catch (error) {
    data.value = {}
    if (session.handleApiError(error)) return
    if ((error instanceof ApiError || error instanceof BadResponseError) && error.status >= 400 && error.status < 500) pending.value = ''
    message.value = cn.value ? '请求未完成，请检查权限、动态码和服务状态。' : 'Request incomplete. Check permission, code and service availability.'
  } finally { busy.value = false }
}
</script>

<template>
  <Card :title="funds ? (cn ? '资金记录' : 'Fund records') : (cn ? '用户查询与 KYC' : 'User lookup and KYC')">
    <fieldset :disabled="busy || !!pending">
      <label v-if="!funds">User ID <input
        v-model.trim="user"
        inputmode="numeric"
        data-testid="account-user-id"
      ></label>
      <select
        v-model="source"
        aria-label="Source"
      >
        <option
          v-for="(label, key) in sources"
          :key="key"
          :value="key"
        >
          {{ label }}
        </option>
      </select>
      <Button
        :disabled="!funds && !valid"
        data-testid="account-query"
        @click="run('query')"
      >
        {{ cn ? '查询' : 'Query' }}
      </Button>
    </fieldset>
    <p
      v-if="message"
      role="alert"
    >
      {{ message }}
    </p>
    <dl>
      <template
        v-for="(value, field) in data"
        :key="field"
      >
        <dt>{{ field }}</dt>
        <dd v-if="Array.isArray(value)">
          <div
            v-for="(row, i) in value"
            :key="i"
          >
            <span
              v-for="(cell, column) in row"
              :key="column"
            >{{ column }} · {{ cell ?? '—' }} </span>
          </div>
          <span v-if="!value.length">—</span>
        </dd>
        <dd v-else>
          {{ value ?? '—' }}
        </dd>
      </template>
    </dl>
    <fieldset
      data-testid="kyc-write"
      v-if="!funds && data['user_id'] === user && data['kyc_level'] != null && session.hasAny(['user.kyc'])"
      :disabled="busy || !!pending"
    >
      <label>KYC · {{ cn ? '0 拒绝，1–9 批准' : '0 reject, 1–9 approve' }}
        <select v-model="level"><option
          v-for="n in 10"
          :key="n"
          :value="n-1"
        >{{ n-1 }}</option></select>
      </label>
      <label>{{ cn ? '原因' : 'Reason' }} <input
        v-model.trim="reason"
        maxlength="512"
      ></label>
      <label>{{ t('login.totp') }} <input
        v-model="proof"
        inputmode="numeric"
        maxlength="6"
        type="password"
      ></label>
      <Button
        :disabled="!reason || !/^\d{6}$/.test(proof)"
        @click="run('apply')"
      >
        {{ cn ? '提交 KYC' : 'Apply KYC' }}
      </Button>
    </fieldset>
    <Button
      v-if="pending"
      :disabled="busy"
      @click="run('lookup')"
    >
      {{ cn ? '核对原操作' : 'Check original request' }} · {{ pending }}
    </Button>
  </Card>
</template>

<style scoped>
fieldset { display: flex; flex-wrap: wrap; align-items: end; gap: 12px; border: none; padding: 0; }
select, input { display: block; padding: 9px; background: var(--surface); color: var(--text); border: 1px solid var(--border-strong); border-radius: 6px; }
dl { display: grid; grid-template-columns: auto 1fr; gap: 8px; overflow: auto; }
dd { margin: 0; }
dd div { border-bottom: 1px solid var(--border-strong); padding: 8px 0; }
dd span { display: inline-block; margin-right: 12px; }
</style>
