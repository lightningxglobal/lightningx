<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { ApiError, BadResponseError } from '../../api/client.ts'
import { Button, Card } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { actionsFor, commandFor, type Action, type Snapshot } from './rustCatalog.ts'

const props = defineProps<{ snapshot: Snapshot; writable: boolean }>()
const emit = defineEmits<{ refresh: [] }>()
const { t } = useI18n()
const session = useSessionStore()
const selection = ref('')
const asset = computed(() => props.snapshot.assets.find(a => 'a' + a.asset_id === selection.value))
const instrument = computed(() => props.snapshot.instruments.find(i => 'i' + i.instrument_id === selection.value))
const choices = computed(() => {
  const item = instrument.value
  const actions: Action[] = item ? actionsFor(item.lifecycle, item.trading_mode) : asset.value ? ['editAsset'] : ['newAsset', 'newInstrument']
  return actions.map(a => commandFor(a, item ?? asset.value)).filter(c => session.has(c.permission))
})
type Command = ReturnType<typeof commandFor>
const draft = ref<{ cmd: Command; version: number; key: string }>()
const content = ref('')
const reason = ref('')
const confirm = ref('')
const code = ref('')
const busy = ref(false)
const message = ref('')
const receipt = ref('')
const pending = ref(false)
const submitted = ref(false)
const payload = computed(() => {
  try { return JSON.parse(content.value) } catch { return undefined }
})
const target = computed<string>(() => draft.value?.cmd.target || payload.value?.symbol || payload.value?.code || '')
function begin(cmd: Command) {
  draft.value = { cmd, version: props.snapshot.version, key: crypto.randomUUID() }
  content.value = JSON.stringify(cmd.body, null, 2)
  message.value = receipt.value = reason.value = confirm.value = code.value = ''
  submitted.value = pending.value = false
}
async function submit() {
  const d = draft.value
  if (!d || busy.value) return
  busy.value = true
  const lookup = pending.value
  const proof = code.value
  code.value = ''
  submitted.value = true
  try {
    const result = await (lookup
      ? requestJson('GET', ADMIN_BASE + '/operations/by-key', { 'Idempotency-Key': d.key })
      : requestJson(d.cmd.method, ADMIN_BASE + d.cmd.path, { 'Idempotency-Key': d.key, 'X-Admin-TOTP': proof },
        { version: d.version, reason: reason.value, body: payload.value })) as { operation_id: string; result: string; receipt?: { version: number } }
    receipt.value = result.operation_id
    pending.value = result.result !== 'applied'
    message.value = pending.value ? t('catalogEdit.pending') : t('catalogEdit.applied', { version: result.receipt?.version })
    if (pending.value) emit('refresh')
    if (!pending.value) {
      draft.value = undefined
      emit('refresh')
    }
  } catch (e) {
    if (session.handleApiError(e)) return
    if (e instanceof ApiError && e.status === 403) {
      message.value = t('catalogEdit.denied')
      submitted.value = false
    } else if ((e instanceof ApiError || e instanceof BadResponseError) && e.status >= 400 && e.status < 500) {
      message.value = t('catalogEdit.rejected')
      submitted.value = false
      if (e.status === 409) {
        draft.value = undefined
        emit('refresh')
      }
    } else {
      pending.value = true
      message.value = t('catalogEdit.pending')
    }
  } finally { busy.value = false }
}
async function check(id: string) {
  busy.value = true
  try {
    const r = await requestJson('GET', ADMIN_BASE + '/operations/' + encodeURIComponent(id), {}) as { result: string; receipt?: { version: number } }
    message.value = r.result === 'applied' ? t('catalogEdit.applied', { version: r.receipt?.version }) : t('catalogEdit.pending')
    receipt.value = id
    emit('refresh')
  } catch (e) {
    if (!session.handleApiError(e)) message.value = e instanceof BadResponseError && e.status === 409 ? t('catalogEdit.rejected') : t('catalogEdit.pending')
  } finally { busy.value = false }
}
</script>

<template>
  <Card data-testid="catalog-editor">
    <div class="editor">
      <strong>lightning-data · {{ t('catalogEdit.version') }} {{ snapshot.version }}</strong>
      <span>{{ t('catalogEdit.hint') }}</span>
      <details v-if="snapshot.operations?.length">
        <summary>{{ t('catalogEdit.recent') }}</summary>
        <div
          v-for="row in snapshot.operations"
          :key="row.id"
          class="actions"
        >
          <Button
            :disabled="busy || !!draft"
            @click="check(row.id)"
          >
            {{ t('catalogEdit.lookup') }}
          </Button>
          <output>{{ row.at }} · {{ row.target }} · {{ row.state }} · {{ row.id }}</output>
        </div>
      </details>
      <select
        v-model="selection"
        :disabled="!!draft"
        :aria-label="t('catalogEdit.select')"
      >
        <option value="">
          {{ t('catalogEdit.select') }}
        </option>
        <option
          v-for="a in snapshot.assets"
          :key="a.code"
          :value="'a' + a.asset_id"
        >
          {{ a.code }} · #{{ a.asset_id }}
        </option>
        <option
          v-for="i in snapshot.instruments"
          :key="i.symbol"
          :value="'i' + i.instrument_id"
        >
          {{ i.symbol }} · #{{ i.instrument_id }} · {{ i.lifecycle }} / {{ i.trading_mode }}
        </option>
      </select>
      <details v-if="asset || instrument">
        <summary>{{ t('catalogEdit.current') }}</summary>
        <pre>{{ JSON.stringify(asset ?? instrument, null, 2) }}</pre>
      </details>
      <div
        v-if="!draft"
        class="actions"
      >
        <Button
          v-for="c in choices"
          :key="c.action"
          :disabled="!writable"
          :data-testid="'edit-' + c.action"
          @click="begin(c)"
        >
          {{ t('catalogEdit.' + c.action) }}
        </Button>
      </div>
      <form
        v-else
        class="editor"
        @submit.prevent="submit"
      >
        <strong>{{ t('catalogEdit.' + draft.cmd.action) }} · {{ draft.cmd.path }} · v{{ draft.version }}</strong>
        <label v-if="draft.cmd.body !== null">{{ t('catalogEdit.fields') }}
          <textarea
            v-model="content"
            :disabled="submitted"
            rows="10"
            spellcheck="false"
            data-testid="catalog-json"
          />
        </label>
        <label>{{ t('catalogEdit.reason') }}<input
          v-model.trim="reason"
          :disabled="submitted"
          required
          maxlength="512"
        ></label>
        <label>{{ t('catalogEdit.confirm') }} {{ target }}<input
          v-model.trim="confirm"
          :disabled="submitted"
          required
        ></label>
        <label v-if="!pending">{{ t('login.totp') }}<input
          v-model.trim="code"
          inputmode="numeric"
          autocomplete="one-time-code"
          required
          pattern="[0-9]{6}"
        ></label>
        <div class="actions">
          <Button
            type="submit"
            variant="danger"
            :loading="busy"
            :disabled="!target || confirm !== target || payload === undefined"
          >
            {{ t(pending ? 'catalogEdit.lookup' : 'catalogEdit.submit') }}
          </Button>
          <Button
            :disabled="busy"
            @click="draft = undefined; code = ''"
          >
            {{ t('catalogEdit.close') }}
          </Button>
        </div>
      </form>
      <output v-if="message">{{ message }} {{ receipt }}</output>
    </div>
  </Card>
</template>

<style scoped>
.editor, label { display: grid; gap: 10px; min-width: 0; }
.actions { display: flex; flex-wrap: wrap; gap: 8px; }
pre, output { white-space: pre-wrap; overflow-wrap: anywhere; }
select, textarea, input { min-width: 0; width: 100%; padding: 9px; background: var(--surface); color: var(--text); border: 1px solid var(--border-strong); border-radius: 6px; }
</style>
