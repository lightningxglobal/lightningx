<script setup lang="ts">
import InstanceTable from './InstanceTable.vue'
import { computed, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useSessionStore } from '../../stores/session.ts'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { ApiError, BadResponseError } from '../../api/client.ts'
import { Button, Card } from '../../shared/ui/index.ts'

const { locale, t } = useI18n()
const cn = computed(() => locale.value.startsWith('zh'))
const session = useSessionStore()
const owners = ['admission', 'admission.account'].filter(k => session.has(k + '.read'))
const owner = ref(owners[0] ?? '')
const endpoint = computed(() => ADMIN_BASE + '/' + owner.value.replace('.', '/'))
const writable = computed(() => session.has(owner.value + '.write'))
interface Snapshot { version: number; sent: boolean; body: Record<string, unknown> }
const snapshot = ref<Snapshot>()
const edit = ref('')
const reason = ref('')
const code = ref('')
const key = ref('')
const busy = ref(false)
const refreshId = ref(0)
const message = ref('')
const current = computed(() => JSON.stringify(snapshot.value?.body, null, 2))
const changes = computed(() => {
  try {
    const next = JSON.parse(edit.value, (_k, v: unknown) => {
      if (typeof v === 'number' && !Number.isSafeInteger(v)) throw new RangeError()
      return v
    }) as Record<string, unknown>
    if (!next || Array.isArray(next) || typeof next !== 'object') return null
    const before = snapshot.value?.body ?? {}
    if (Object.keys(before).some(k => !(k in next))) return null
    return Object.entries(next).filter(([k, v]) => JSON.stringify(v) !== JSON.stringify(before[k]))
  } catch { return null }
})
async function load(id: string) {
  if (busy.value || key.value) return
  owner.value = id
  snapshot.value = undefined
  edit.value = reason.value = code.value = message.value = ''
  busy.value = true
  try {
    snapshot.value = await requestJson('GET', endpoint.value, {}, undefined) as Snapshot
    edit.value = current.value
  } catch (e) {
    if (!session.handleApiError(e)) message.value = cn.value ? '策略不可用' : 'Policy unavailable'
  } finally { busy.value = false }
}
async function submit() {
  if (!snapshot.value || busy.value) return
  const lookup = !!key.value
  if (!lookup && (!changes.value?.length || !reason.value || !/^\d{6}$/.test(code.value))) return
  if (!lookup) key.value = crypto.randomUUID()
  const proof = code.value
  code.value = ''
  busy.value = true
  message.value = t('catalogEdit.pending')
  try {
    const headers = { 'Idempotency-Key': key.value }
    const result = await (lookup ? requestJson('GET', ADMIN_BASE + '/operations/by-key', headers, undefined)
      : requestJson('POST', endpoint.value + '/changes', { ...headers, 'X-Admin-TOTP': proof },
        { version: snapshot.value.version, reason: reason.value, body: Object.fromEntries(changes.value ?? []) })) as { result: string; receipt?: { version: number } }
    if (result.result === 'applied' && result.receipt) {
      refreshId.value++
      message.value = (cn.value ? '已保存版本 ' : 'Saved version ') + result.receipt.version
      key.value = ''
      snapshot.value = undefined
    }
  } catch (e) {
    if (session.handleApiError(e)) return
    if ((e instanceof ApiError || e instanceof BadResponseError) && e.status >= 400 && e.status < 500) {
      key.value = ''
      message.value = t('catalogEdit.rejected')
    }
  } finally { busy.value = false }
}
onMounted(() => load(owner.value))
</script>

<template>
  <Card :title="t('pages.admission')">
    <Button
      v-for="id in owners"
      :key="id"
      :disabled="busy || !!key"
      @click="load(id)"
    >
      {{ id === 'admission' ? 'Admin' : 'Account' }} · {{ cn ? '读取' : 'Load' }}
    </Button>
    <p role="status">
      {{ message }}
    </p>
    <InstanceTable :key="refreshId" />
    <template v-if="snapshot">
      <h3>{{ owner }} · v{{ snapshot.version }} · {{ snapshot.sent ? (cn ? '已通知' : 'Notification sent') : (cn ? '尚未通知' : 'Not notified') }}</h3>
      <p>{{ owner === 'admission' ? 'deny · trusted_proxies · connections · order_rate_limit · cancel_rate_limit · cancel_all_rate_limit' : 'users · keys (SHA-256) · user_tiers' }}</p>
      <p>{{ cn ? '按字段整体替换。空白名单会拒绝全部来源，解除限制需从映射中删除该用户或密钥。' : 'Each changed field replaces its previous value. An empty allowlist blocks all sources. Remove the user or key entry to lift its restriction.' }}</p>
      <div class="policies">
        <pre>{{ current }}</pre>
        <textarea
          v-if="writable"
          v-model="edit"
          :disabled="busy || !!key"
          aria-label="Policy JSON"
          spellcheck="false"
        />
      </div>
      <template v-if="writable">
        <p v-if="!changes">
          {{ cn ? '请检查 JSON 并保留所有原有顶层字段。' : 'Check JSON and keep all original top-level fields.' }}
        </p>
        <p v-else>
          {{ cn ? '将替换' : 'Replace' }} · {{ changes.map(([k]) => k).join(', ') || '—' }}
        </p>
        <label>{{ cn ? '变更原因' : 'Reason' }} <input
          v-model.trim="reason"
          :disabled="busy || !!key"
          maxlength="512"
        ></label>
        <label v-if="!key">{{ t('login.totp') }} <input
          v-model="code"
          type="password"
          maxlength="6"
        ></label>
        <Button
          :disabled="busy || (!key && (!changes?.length || !reason || !/^\d{6}$/.test(code)))"
          @click="submit"
        >
          {{ key ? t('catalogEdit.lookup') : t('catalogEdit.submit') }}
        </Button>
      </template>
    </template>
  </Card>
</template>

<style scoped>
.policies { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(300px, 100%), 1fr)); gap: 12px; }
pre, textarea, input { background: var(--surface); color: var(--text); padding: 10px; border: 1px solid var(--border-strong); border-radius: 6px; }
pre, textarea { min-height: 240px; max-height: 480px; margin: 0 0 16px; overflow: auto; }
p { overflow-wrap: anywhere; }
</style>
