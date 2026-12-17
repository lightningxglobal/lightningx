<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useSessionStore } from '../../stores/session.ts'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { ApiError, BadResponseError } from '../../api/client.ts'
import { Button, Card, Table } from '../../shared/ui/index.ts'

interface NodeStatus { primary?: boolean; accepting?: boolean; seq?: string; epoch?: string; durable?: string; snapshot?: string; version?: string; ready?: boolean }
type Slot = 'a' | 'b'
interface Pair { id: string; checked_at: string; data?: { nodes: Record<string, Record<Slot, NodeStatus>>; versions: string[] } }
interface Snapshot { items: Pair[]; recent: { id: string; target: string; state: string; at: string; receipt?: { phase: string; reconciliation: string; counts?: { missed: number } } }[] }
const session = useSessionStore()
const { locale,t } = useI18n()
const cn = computed(() => locale.value.startsWith('zh'))
const snapshot = ref<Snapshot>()
const task = ref<{ id: string; slot: Slot; epoch: string; version: string }>()
const secret = ref('')
const reason = ref('')
const message = ref('')
const busy = ref(false)
const key = ref('')
const endpoint = ADMIN_BASE + '/matchers'
async function refresh() {
  try { snapshot.value = await requestJson('GET',endpoint,{}) as Snapshot }
  catch (e) { snapshot.value = undefined; session.handleApiError(e) }
}
onMounted(refresh)
function rows(p: Pair) {
  return Object.entries(p.data?.nodes ?? {}).flatMap(([symbol,slots]) => (['a','b'] as const).map(slot => {
    const n = slots[slot]
    const seq = n.seq
    const active = slots.a.primary ? slots.a : slots.b
    const lag = active.seq && seq ? BigInt(active.seq)-BigInt(seq) : undefined
    return { symbol,slot,primary:n.primary,accepting:n.accepting,epoch:n.epoch,version:n.version,seq,lag:lag?.toString(),durable:n.durable,snapshot:n.snapshot }
  }))
}
const columns = ['symbol','slot','primary','accepting','epoch','version','seq','lag','durable','snapshot'].map(key => ({key,label:key}))
function target(p:Pair) {
  const nodes = Object.values(p.data?.nodes ?? {})
  const slot:Slot = nodes[0]?.a.primary ? 'b' : 'a'
  const primary = slot==='a'?'b':'a'
  const epoch = nodes[0]?.[primary].epoch
  if(!epoch || !/^[0-9]+$/.test(epoch) || !nodes.every(pair=>pair[primary].primary && pair[primary].accepting && pair[primary].epoch===epoch && pair[slot].primary===false && pair[slot].accepting===false)) return
  return {id:p.id,slot,epoch}
}
function prepare(p:Pair, version='') {
  const next = target(p)
  if (!next || key.value) return
  task.value = {...next,version}
  reason.value = secret.value = message.value = ''
}
async function submit() {
  const op = task.value
  if(!op || busy.value) return
  busy.value=true
  const lookup = !!key.value
  key.value ||= crypto.randomUUID()
  const headers={'Idempotency-Key':key.value}
  const proof=secret.value
  secret.value=''
  try {
    const reply=await (lookup ? requestJson('GET', ADMIN_BASE+'/operations/by-key',headers) :
      requestJson('POST',endpoint+'/'+op.id+(op.version?'/upgrade':'/role'),{...headers,'X-Admin-TOTP':proof},
        {version:op.epoch,reason:reason.value,body:{slot:op.slot,version:op.version}})) as {result:string}
    message.value=reply.result
    if(reply.result==='applied'){key.value='';task.value=undefined}
  } catch(e){
    session.handleApiError(e)
    if((e instanceof ApiError || e instanceof BadResponseError) && e.status>=400 && e.status<500) {
      message.value=cn.value?'请求被拒绝':'Request rejected'
      key.value=''
    } else message.value=cn.value?'结果未知，请核对原操作':'Unknown result. Check the original operation.'
  } finally {await refresh();busy.value=false}
}
</script>

<template>
  <section>
    <h1>{{ t('pages.matchers') }}</h1>
    <Button @click="refresh">
      {{ cn ? '刷新状态' : 'Refresh status' }}
    </Button>
    <p v-if="!snapshot?.items.length">
      {{ cn ? '尚未接入撮合控制器或暂不可用' : 'No matcher controller available' }}
    </p>
    <Card
      v-for="pair in snapshot?.items"
      :key="pair.id"
    >
      <h2>{{ pair.id }} · {{ pair.checked_at ? new Date(pair.checked_at).toLocaleString() : '—' }}</h2>
      <p v-if="!pair.data">
        {{ cn ? '无法连接' : 'Unreachable' }}
      </p>
      <template v-else>
        <Table
          :columns="columns"
          :rows="rows(pair)"
          :caption="pair.id"
        />
        <div
          v-if="session.has('matcher.write')"
          class="actions"
        >
          <Button
            :disabled="!target(pair) || !!task"
            @click="prepare(pair)"
          >
            {{ cn?'切换主备':'Switch primary' }}
          </Button>
          <Button
            v-for="v in pair.data.versions"
            :key="v"
            :disabled="!target(pair) || !!task"
            @click="prepare(pair,v)"
          >
            {{ cn?'滚动升级':'Roll out' }} {{ v }}
          </Button>
        </div>
      </template>
    </Card>
    <form
      v-if="task"
      class="actions"
      @submit.prevent="submit"
    >
      <strong>{{ task.id }} → {{ task.slot }} · epoch {{ task.epoch }} · {{ task.version || (cn?'切换':'Switch') }}</strong>
      <template v-if="!key">
        <label>{{ cn?'原因':'Reason' }} <input
          v-model.trim="reason"
          maxlength="512"
          required
        ></label>
        <label>TOTP <input
          v-model="secret"
          inputmode="numeric"
          pattern="[0-9]{6}"
          required
        ></label>
      </template>
      <Button
        type="submit"
        :disabled="busy"
      >
        {{ key?(cn?'核对回执':'Check receipt'):(cn?'确认执行':'Confirm') }}
      </Button>
      <Button
        type="button"
        :disabled="busy"
        @click="task=undefined;key='';secret=''"
      >
        {{ cn?'关闭':'Close' }}
      </Button>
    </form>
    <p role="status">
      {{ message }}
    </p>
    <h2>{{ cn?'最近操作与核对结果':'Recent operations & verification' }}</h2>
    <p
      v-for="op in snapshot?.recent"
      :key="op.id"
    >
      {{ new Date(op.at).toLocaleString() }} · {{ op.target }} · {{ op.state }} · {{ op.receipt?.phase }} · {{ op.receipt?.reconciliation }}
      · {{ cn?'错失':'Missed' }} {{ op.receipt?.counts?.missed ?? '—' }} · {{ op.id }}
    </p>
  </section>
</template>

<style scoped>
section { display: grid; gap: 16px; overflow-wrap: anywhere; }
.actions { display: flex; gap: 12px; flex-wrap: wrap; align-items: center; margin-top: 12px; }
input { padding: 8px; border: 1px solid currentColor; background: transparent; color: inherit; }
</style>
