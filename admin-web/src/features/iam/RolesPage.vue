<script setup lang="ts">
import { computed, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { RoleRow } from '../../api/iam.ts'
import { permissionsOf } from '../../api/iamRules.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Button, Card, EmptyState, Input, Skeleton, StatusPill, Table, type TableColumn } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import DangerDialog from '../danger/DangerDialog.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import RoleMatrix from './RoleMatrix.vue'
import { describeConflicts, iamChecks, type CheckCtx } from './iamChecks.ts'
import { useCatalogSource, useRolesSource } from './useIamSources.ts'

// 角色：内置角色只读；自定义角色对每个功能项选档位（矩阵）。
// 契约待后端 ②③H 定稿后对齐（mock 先行）。写操作全部走危险操作骨架。
const { t } = useI18n()
const session = useSessionStore()
const tier = useFeatureTier('iam')
const roles = useRolesSource()
const catalog = useCatalogSource()
const state = useStateSource()
const ctx = computed<CheckCtx>(() => ({ operator: session.whoami?.operator ?? '', roles: roles.data.value?.items ?? [], pairs: catalog.data.value?.conflict_pairs ?? [] }))
const action = useDangerousAction({ extraCheck: (id, form) => iamChecks(id, form.payload, ctx.value) })

watch(
  () => action.result.value,
  (r) => {
    if (r?.ok) void roles.refresh()
  },
)

const all = computed(() => roles.data.value?.items ?? [])
const builtin = computed(() => all.value.filter((r) => r.kind === 'builtin'))
const custom = computed(() => all.value.filter((r) => r.kind === 'custom'))
const showSkeleton = computed(() => roles.data.value === null && roles.lastError.value === null)
const showError = computed(() => roles.data.value === null && roles.lastError.value !== null)
const errorReason = computed(() => (roles.lastError.value ? refreshErrorText(t, roles.lastError.value) : ''))

const columns = computed<TableColumn[]>(() => ['name', 'status', 'users', 'features', 'actions'].map((k) => ({ key: k, label: t(`iam.roles.columns.${k}`) })))
const rows = (l: RoleRow[]) => l as unknown as Record<string, unknown>[]
const asRole = (r: Record<string, unknown>): RoleRow => r as unknown as RoleRow

function openRole(r?: RoleRow): void {
  if (r) action.begin('updateRole', { payload: { name: r.name, features: r.features.map((f) => ({ id: f.id, tier: f.tier })) } })
  else action.begin('createRole', { payload: { name: '', features: [] } })
}

const pstr = (form: { payload: Record<string, unknown> }, k: string): string => (typeof form.payload[k] === 'string' ? (form.payload[k] as string) : '')
const featuresOf = (form: { payload: Record<string, unknown> }) => (Array.isArray(form.payload['features']) ? (form.payload['features'] as { id: string; tier: 'none' | 'read' | 'write' }[]) : [])
const messages = computed(() =>
  action.extra.value
    .filter((c) => c !== 'name_required')
    .map((c) => ({ code: c, text: t(`iam.errors.${c}`, { pairs: c === 'features_conflict' ? describeConflicts(permissionsOf(featuresOf(action.form)), ctx.value.pairs) : '' }) })),
)
</script>

<template>
  <div
    class="page"
    data-testid="roles-page"
  >
    <div class="head">
      <div>
        <h1 class="h1">
          {{ t('pages.roles') }}
        </h1>
        <p class="sub">
          {{ t('iam.roles.subtitle') }}
        </p>
      </div>
      <div class="tools">
        <RefreshControl :source="roles" />
        <Button
          v-if="tier.canWrite.value"
          variant="primary"
          data-testid="role-create"
          @click="openRole()"
        >
          {{ t('iam.roles.create') }}
        </Button>
      </div>
    </div>

    <UnresolvedBanner />
    <ReadOnlyNotice v-if="!tier.canWrite.value" />

    <div
      v-if="showSkeleton"
      data-testid="roles-loading"
    >
      <Skeleton
        :lines="5"
        height="40px"
        :label="t('app.loading')"
      />
    </div>
    <Card
      v-else-if="showError"
      data-testid="roles-error"
    >
      <EmptyState
        :title="t('audit.error.title')"
        :description="errorReason"
      >
        <template #actions>
          <Button
            variant="primary"
            @click="roles.refresh()"
          >
            {{ t('audit.retry') }}
          </Button>
        </template>
      </EmptyState>
    </Card>
    <template v-else>
      <Card pad="none">
        <h2 class="h2">
          {{ t('iam.roles.custom') }}
        </h2>
        <Table
          :columns="columns"
          :rows="rows(custom)"
          row-key="name"
          :caption="t('iam.roles.custom')"
          data-testid="custom-roles-table"
        >
          <template #cell-name="{ row }">
            <strong>{{ asRole(row).name }}</strong>
          </template>
          <template #cell-status="{ row }">
            <StatusPill
              :status="asRole(row).status === 'active' ? 'healthy' : 'neutral'"
              :label="t(`iam.roles.status.${asRole(row).status}`)"
            />
          </template>
          <template #cell-users="{ row }">
            {{ asRole(row).user_count }}
          </template>
          <template #cell-features="{ row }">
            <span
              v-if="asRole(row).features.length === 0"
              class="note"
            >{{ t('iam.roles.noFeatures') }}</span>
            <code
              v-for="f in asRole(row).features"
              :key="f.id"
              class="chip"
            >{{ f.id }}：{{ t(`iam.tiers.${f.tier}`) }}</code>
          </template>
          <template #cell-actions="{ row }">
            <div
              v-if="tier.canWrite.value && asRole(row).status === 'active'"
              class="btns"
            >
              <Button
                :data-testid="`role-edit-${asRole(row).name}`"
                @click="openRole(asRole(row))"
              >
                {{ t('iam.roles.edit') }}
              </Button>
            </div>
          </template>
          <template #empty>
            <EmptyState
              :title="t('iam.roles.customEmpty.title')"
              :description="t('iam.roles.customEmpty.body')"
            />
          </template>
        </Table>
      </Card>

      <Card pad="none">
        <h2 class="h2">
          {{ t('iam.roles.builtin') }}
        </h2>
        <Table
          :columns="columns.filter((c) => c.key !== 'actions')"
          :rows="rows(builtin)"
          row-key="name"
          :caption="t('iam.roles.builtin')"
          data-testid="builtin-roles-table"
        >
          <template #cell-name="{ row }">
            <strong>{{ asRole(row).name }}</strong>
          </template>
          <template #cell-status="{ row }">
            <StatusPill
              status="healthy"
              :label="t(`iam.roles.status.${asRole(row).status}`)"
            />
          </template>
          <template #cell-users="{ row }">
            {{ asRole(row).user_count }}
          </template>
          <template #cell-features="{ row }">
            <code
              v-for="f in asRole(row).features"
              :key="f.id"
              class="chip"
            >{{ f.id }}：{{ t(`iam.tiers.${f.tier}`) }}</code>
          </template>
        </Table>
      </Card>
    </template>

    <DangerDialog
      :action="action"
      :state="state"
      :instruments="[]"
      :show-status="false"
    >
      <template #fields="{ form, disabled }">
        <template v-if="action.spec.value?.id === 'createRole' || action.spec.value?.id === 'updateRole'">
          <Input
            :model-value="pstr(form, 'name')"
            :label="t('iam.roles.form.name')"
            :hint="t('iam.roles.form.nameHint')"
            :disabled="disabled || action.spec.value?.id === 'updateRole'"
            autocomplete="off"
            data-testid="field-role-name"
            @update:model-value="(v: string) => (form.payload['name'] = v)"
          />
          <div class="full">
            <RoleMatrix
              :model-value="featuresOf(form)"
              :disabled="disabled"
              @update:model-value="(v) => (form.payload['features'] = v)"
            />
          </div>
        </template>
        <Banner
          v-for="m in messages"
          :key="m.code"
          variant="error"
          class="full"
          :data-testid="`iam-check-${m.code}`"
        >
          {{ m.text }}
        </Banner>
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
.h2 {
  margin: 0;
  padding: var(--sp-3) var(--sp-4) 0;
  font-size: 16px;
}
.sub {
  margin: 4px 0 0;
  color: var(--text-2);
  font-size: 14px;
}
.note {
  color: var(--muted);
  font-size: 13px;
}
.chip {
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
  align-items: center;
  flex-wrap: wrap;
}
.full {
  grid-column: 1 / -1;
}
</style>
