<script setup lang="ts">
import { computed, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { AdminRow } from '../../api/iam.ts'
import { conflictsOf, parseSourcesText } from '../../api/iamRules.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import { formatInstant } from '../../shared/format/time.ts'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Button, Card, EmptyState, Input, Skeleton, StatusPill, Table, Textarea, type TableColumn } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import type { ActionId } from '../danger/actions.ts'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import IamTokenPanel from './IamTokenPanel.vue'
import { describeConflicts, iamChecks, permsOfRoleNames, type CheckCtx } from './iamChecks.ts'
import { useAdminsSource, useCatalogSource, useRolesSource } from './useIamSources.ts'

// 管理员（访问控制）：超管创建管理员、改角色、停用／启用。契约待后端 ②③H 定稿后对齐（mock 先行）。
// 写操作全部走危险操作骨架；创建后的一次性令牌只在成功回执里显示。
const { t, locale } = useI18n()
const session = useSessionStore()
const tier = useFeatureTier('iam')
const admins = useAdminsSource()
const roles = useRolesSource()
const catalog = useCatalogSource()
const state = useStateSource()

const me = computed(() => session.whoami?.operator ?? '')
const ctx = computed<CheckCtx>(() => ({ operator: me.value, roles: roles.data.value?.items ?? [], pairs: catalog.data.value?.conflict_pairs ?? [] }))
const action = useDangerousAction({ extraCheck: (id, form) => iamChecks(id, form.payload, ctx.value) })

// 写成功后重读列表（写请求本身不进刷新框架）。
watch(
  () => action.result.value,
  (r) => {
    if (r?.ok) void admins.refresh()
  },
)

const rows = computed(() => admins.data.value?.items ?? [])
const showSkeleton = computed(() => admins.data.value === null && admins.lastError.value === null)
const showError = computed(() => admins.data.value === null && admins.lastError.value !== null)
const errorReason = computed(() => (admins.lastError.value ? refreshErrorText(t, admins.lastError.value) : ''))

const columns = computed<TableColumn[]>(() => ['name', 'roles', 'sources', 'status', 'createdAt', 'lastActive', 'actions'].map((k) => ({ key: k, label: t(`iam.admins.columns.${k}`) })))
const tableRows = computed(() => rows.value as unknown as Record<string, unknown>[])
const asAdmin = (r: Record<string, unknown>): AdminRow => r as unknown as AdminRow
const time = (iso: string) => (iso === '' ? t('iam.admins.never') : formatInstant(iso, locale.value))
const isSelf = (a: AdminRow) => a.name === me.value

function open(id: ActionId, a?: AdminRow): void {
  action.begin(id, { payload: a ? { name: a.name, roles: [...a.roles], origRoles: [...a.roles], sourcesText: a.allowed_sources.join('\n') } : { name: '', roles: [], note: '', sourcesText: '' } })
}

// 可选角色：有效的；互斥的组合在表单里直接提示并阻止提交。
const pickable = computed(() => (roles.data.value?.items ?? []).filter((r) => r.status === 'active'))
function selectedRoles(form: { payload: Record<string, unknown> }): string[] {
  const v = form.payload['roles']
  return Array.isArray(v) ? (v as string[]) : []
}
function toggleRole(form: { payload: Record<string, unknown> }, name: string, on: boolean): void {
  const cur = selectedRoles(form)
  form.payload['roles'] = on ? [...cur.filter((x) => x !== name), name] : cur.filter((x) => x !== name)
}
const pstr = (form: { payload: Record<string, unknown> }, k: string): string => (typeof form.payload[k] === 'string' ? (form.payload[k] as string) : '')

const sourceCount = (form: { payload: Record<string, unknown> }): number => parseSourcesText(pstr(form, 'sourcesText')).length
const messages = computed(() =>
  action.extra.value
    .filter((c) => c !== 'name_required' && c !== 'roles_required')
    .map((c) => {
      const form = action.form
      const pairs = c === 'roles_conflict' ? describeConflicts(permsOfRoleNames(selectedRoles(form), ctx.value.roles), ctx.value.pairs) : ''
      return { code: c, text: t(`iam.errors.${c}`, { pairs }) }
    }),
)
// 互斥提示：所选角色里命中的互斥对（选择时就显示，不等提交）。
const conflictNow = computed(() => conflictsOf(permsOfRoleNames(selectedRoles(action.form), ctx.value.roles), ctx.value.pairs).length > 0)

function onSaved(): void {
  action.scrubSecrets()
  action.close()
}
</script>

<template>
  <div
    class="page"
    data-testid="admins-page"
  >
    <div class="head">
      <div>
        <h1 class="h1">
          {{ t('pages.admins') }}
        </h1>
        <p class="sub">
          {{ t('iam.admins.subtitle') }}
        </p>
      </div>
      <div class="tools">
        <RefreshControl :source="admins" />
        <Button
          v-if="tier.canWrite.value"
          variant="primary"
          data-testid="admin-create"
          @click="open('createAdmin')"
        >
          {{ t('iam.admins.create') }}
        </Button>
      </div>
    </div>

    <UnresolvedBanner />
    <ReadOnlyNotice v-if="!tier.canWrite.value" />

    <div
      v-if="showSkeleton"
      data-testid="admins-loading"
    >
      <Skeleton
        :lines="5"
        height="40px"
        :label="t('app.loading')"
      />
    </div>
    <Card
      v-else-if="showError"
      data-testid="admins-error"
    >
      <EmptyState
        :title="t('audit.error.title')"
        :description="errorReason"
      >
        <template #actions>
          <Button
            variant="primary"
            @click="admins.refresh()"
          >
            {{ t('audit.retry') }}
          </Button>
        </template>
      </EmptyState>
    </Card>
    <Card
      v-else
      pad="none"
    >
      <Table
        :columns="columns"
        :rows="tableRows"
        row-key="name"
        :caption="t('pages.admins')"
        data-testid="admins-table"
      >
        <template #cell-name="{ row }">
          <strong>{{ asAdmin(row).name }}</strong>
          <small class="tag">{{ t(`iam.admins.source.${asAdmin(row).source}`) }}</small>
          <div
            v-if="asAdmin(row).note"
            class="note"
          >
            {{ asAdmin(row).note }}
          </div>
        </template>
        <template #cell-roles="{ row }">
          <code
            v-for="r in asAdmin(row).roles"
            :key="r"
            class="role"
          >{{ r }}</code>
        </template>
        <template #cell-sources="{ row }">
          <code
            v-for="s in asAdmin(row).allowed_sources"
            :key="s"
            class="role"
          >{{ s }}</code>
        </template>
        <template #cell-status="{ row }">
          <StatusPill
            :status="asAdmin(row).status === 'enabled' ? 'healthy' : 'neutral'"
            :label="t(`iam.admins.status.${asAdmin(row).status}`)"
          />
        </template>
        <template #cell-createdAt="{ row }">
          {{ time(asAdmin(row).created_at) }}
        </template>
        <template #cell-lastActive="{ row }">
          {{ time(asAdmin(row).last_active_at) }}
        </template>
        <template #cell-actions="{ row }">
          <template v-if="tier.canWrite.value">
            <div
              v-if="isSelf(asAdmin(row)) && asAdmin(row).source === 'iam' && !session.whoami?.step_up"
              class="btns"
            >
              <p
                class="note"
                :data-testid="`admin-self-${asAdmin(row).name}`"
              >
                {{ t('iam.admins.selfNote') }}
              </p>
              <Button
                :data-testid="`admin-roles-${asAdmin(row).name}`"
                @click="open('setAdminRoles', asAdmin(row))"
              >
                {{ t('iam.admins.changeSources') }}
              </Button>
            </div>
            <p
              v-else-if="isSelf(asAdmin(row))"
              class="note"
              :data-testid="`admin-self-${asAdmin(row).name}`"
            >
              {{ t('iam.admins.selfNote') }}
            </p>
            <p
              v-else-if="asAdmin(row).source === 'file'"
              class="note"
            >
              {{ t('iam.admins.fileNote') }}
            </p>
            <div
              v-else
              class="btns"
            >
              <Button
                :data-testid="`admin-roles-${asAdmin(row).name}`"
                @click="open('setAdminRoles', asAdmin(row))"
              >
                {{ t('iam.admins.changeRoles') }}
              </Button>
              <Button
                v-if="asAdmin(row).status === 'enabled'"
                variant="danger"
                :data-testid="`admin-disable-${asAdmin(row).name}`"
                @click="open('disableAdmin', asAdmin(row))"
              >
                {{ t('iam.admins.disable') }}
              </Button>
              <Button
                v-else
                :data-testid="`admin-enable-${asAdmin(row).name}`"
                @click="open('enableAdmin', asAdmin(row))"
              >
                {{ t('iam.admins.enable') }}
              </Button>
            </div>
          </template>
        </template>
        <template #empty>
          <EmptyState
            :title="t('iam.admins.empty.title')"
            :description="t('iam.admins.empty.body')"
          />
        </template>
      </Table>
    </Card>

    <DangerDialog
      :action="action"
      :state="state"
      :instruments="[]"
      :show-status="false"
    >
      <template #fields="{ form, disabled }">
        <template v-if="action.spec.value?.id === 'createAdmin' || action.spec.value?.id === 'setAdminRoles'">
          <Input
            :model-value="pstr(form, 'name')"
            :label="t('iam.admins.form.name')"
            :hint="t('iam.admins.form.nameHint')"
            :disabled="disabled || action.spec.value?.id === 'setAdminRoles'"
            autocomplete="off"
            data-testid="field-admin-name"
            @update:model-value="(v: string) => (form.payload['name'] = v)"
          />
          <fieldset
            class="full roles"
            :disabled="disabled"
            data-testid="field-admin-roles"
          >
            <legend>{{ t('iam.admins.form.roles') }}</legend>
            <label
              v-for="r in pickable"
              :key="r.name"
              class="chk"
            >
              <input
                type="checkbox"
                :checked="selectedRoles(form).includes(r.name)"
                :data-testid="`role-pick-${r.name}`"
                @change="toggleRole(form, r.name, ($event.target as HTMLInputElement).checked)"
              >
              <span><code>{{ r.name }}</code><small v-if="r.kind === 'custom'"> {{ t('iam.admins.form.customTag') }}</small></span>
            </label>
            <small>{{ t('iam.admins.form.rolesHint') }}</small>
          </fieldset>
          <div class="full">
            <Textarea
              :model-value="pstr(form, 'sourcesText')"
              :label="t('iam.admins.form.sources')"
              :hint="t('iam.admins.form.sourcesHint', { max: 20 })"
              :rows="3"
              :disabled="disabled"
              data-testid="field-admin-sources"
              @update:model-value="(v: string) => (form.payload['sourcesText'] = v)"
            />
            <small data-testid="sources-count">{{ t('iam.admins.form.sourcesCount', { n: sourceCount(form) }) }}</small>
            <small
              v-if="action.spec.value?.id === 'setAdminRoles' && isSelf({ name: pstr(form, 'name') } as AdminRow)"
              data-testid="sources-self-hint"
            > {{ t('iam.admins.form.sourcesSelf') }}</small>
          </div>
          <div
            v-if="action.spec.value?.id === 'createAdmin'"
            class="full"
          >
            <Textarea
              :model-value="pstr(form, 'note')"
              :label="t('iam.admins.form.note')"
              :rows="2"
              :disabled="disabled"
              data-testid="field-admin-note"
              @update:model-value="(v: string) => (form.payload['note'] = v)"
            />
          </div>
          <label v-if="action.spec.value?.id === 'setAdminRoles' && pstr(form, 'name') !== me">
            <input v-model="form.payload['resetPassword']" type="checkbox" :disabled="disabled">
            {{ t('iam.resetPassword') }}
          </label>
          <Banner
            v-if="conflictNow"
            variant="error"
            class="full"
            data-testid="roles-conflict"
          >
            <strong>{{ t('iam.admins.conflictTitle') }}</strong>
            {{ t('iam.admins.conflictBody') }}
            {{ describeConflicts(permsOfRoleNames(selectedRoles(form), ctx.roles), ctx.pairs) }}
          </Banner>
        </template>
        <Banner
          v-for="m in messages.filter((x) => x.code !== 'roles_conflict')"
          :key="m.code"
          variant="error"
          class="full"
          :data-testid="`iam-check-${m.code}`"
        >
          {{ m.text }}
        </Banner>
      </template>
      <template #success="{ result }">
        <IamTokenPanel
          :iam="result.ok ? result.response.iam : undefined"
          @saved="onSaved"
        />
      </template>
    </DangerDialog>
  </div>
</template>

<style scoped>
.page {
  display: grid;
  gap: var(--sp-4);
}
.head {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: var(--sp-4);
  flex-wrap: wrap;
}
.tools {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  flex-wrap: wrap;
}
.h1 {
  margin: 0;
  font-size: var(--fs-h2);
  line-height: var(--lh-h2);
}
.sub {
  margin: 4px 0 0;
  color: var(--text-2);
  font-size: 14px;
}
.tag {
  margin-left: var(--sp-2);
  color: var(--muted);
}
.note {
  margin: 0;
  color: var(--muted);
  font-size: 13px;
}
.role {
  display: inline-block;
  margin: 0 var(--sp-2) 2px 0;
  padding: 1px 6px;
  border: 1px solid var(--border-strong);
  border-radius: 6px;
  font-size: 12px;
}
.btns {
  display: flex;
  gap: var(--sp-2);
  flex-wrap: wrap;
}
.roles {
  display: grid;
  gap: var(--sp-2);
  border: 1px solid var(--border-strong);
  border-radius: 8px;
  padding: var(--sp-3);
}
.chk {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
}
.full {
  grid-column: 1 / -1;
}
</style>
