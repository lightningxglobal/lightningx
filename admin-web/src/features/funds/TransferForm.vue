<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { ApiError, BadResponseError } from '../../api/client.ts'
import { useSessionStore } from '../../stores/session.ts'
import { Button, Card } from '../../shared/ui/index.ts'

const session = useSessionStore()
const { locale } = useI18n()
const cn = computed(() => locale.value.startsWith('zh'))
const account = ref('')
const direction = ref('to_funding')
const amount = ref('')
const reason = ref('')
const code = ref('')
const busy = ref(false)
const key = ref('')
const message = ref('')
const atoms = computed(() => {
  if (!/^[0-9]{1,11}(?:\.[0-9]{1,8})?$/.test(amount.value)) return ''
  const [whole, part = ''] = amount.value.split('.')
  const n = BigInt(whole + part.padEnd(8, '0'))
  return n > 0n && n <= 9223372036854775807n ? String(n) : ''
})
async function submit() {
  const check = !!key.value
  if (busy.value || (!check && (!atoms.value || !reason.value.trim() || !/^[1-9]\d{0,18}$/.test(account.value) || !/^\d{6}$/.test(code.value)))) return
  busy.value = true
  key.value ||= crypto.randomUUID()
  const headers = { 'Idempotency-Key': key.value }
  const proof = code.value
  code.value = ''
  try {
    const result = await (check ? requestJson('GET', ADMIN_BASE + '/operations/by-key', headers) :
      requestJson('POST', ADMIN_BASE + '/funds/transfers', { ...headers, 'X-Admin-TOTP': proof },
        { version: 0, reason: reason.value, body: { account: account.value, direction: direction.value, atoms: atoms.value } })) as { result: string; operation_id: string }
    message.value = result.result + ' ' + result.operation_id
    if (result.result === 'applied') {
      key.value = amount.value = reason.value = ''
    }
  } catch (error) {
    session.handleApiError(error)
    if ((error instanceof ApiError || error instanceof BadResponseError) && [400,403,409].includes(error.status)) {
      message.value = cn.value ? '请求被拒绝，请检查操作记录' : 'Rejected. Check operation history.'
      key.value = ''
    } else message.value = cn.value ? '结果未知，请核对原操作' : 'Unknown result. Check the original operation.'
  } finally { busy.value = false }
}
</script>

<template>
  <Card>
    <h2>{{ cn ? '账户内划转 · USDT' : 'Internal transfer · USDT' }}</h2>
    <form @submit.prevent="submit">
      <fieldset :disabled="busy || !!key">
        <label>{{ cn ? '交易账户 ID' : 'Trading account ID' }}<input
          v-model="account"
          required
          pattern="[1-9][0-9]{0,18}"
        ></label>
        <label>{{ cn ? '方向' : 'Direction' }}
          <select v-model="direction">
            <option value="to_funding">{{ cn ? '交易 → 资金' : 'Trading → Funding' }}</option>
            <option value="to_trading">{{ cn ? '资金 → 交易' : 'Funding → Trading' }}</option>
          </select>
        </label>
        <label>USDT<input
          v-model="amount"
          required
          inputmode="decimal"
          placeholder="0.00000001"
        ></label>
        <label>{{ cn ? '原因' : 'Reason' }}<input
          v-model="reason"
          required
          maxlength="512"
        ></label>
        <label>TOTP<input
          v-model="code"
          required
          inputmode="numeric"
          autocomplete="one-time-code"
          pattern="[0-9]{6}"
        ></label>
      </fieldset>
      <Button
        type="submit"
        :disabled="busy || (!key && !atoms)"
      >
        {{ key ? (cn ? '核对原操作' : 'Check receipt') : (cn ? '确认划转' : 'Confirm transfer') }}
      </Button>
      <output>{{ message }}</output>
    </form>
  </Card>
</template>

<style scoped>
fieldset { display: flex; flex-wrap: wrap; gap: 12px; border: none; padding: 12px 0; }
label { display: grid; gap: 4px; }
output { overflow-wrap: anywhere; }
</style>
