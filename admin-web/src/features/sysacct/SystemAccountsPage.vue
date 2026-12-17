<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { useApi } from '../../api/index.ts'
import { cellText } from '../../shared/reads/cell.ts'
import ReadStatus from '../../shared/reads/ReadStatus.vue'
import { useReadList } from '../../shared/reads/useReadList.ts'
import { Banner, Button, Card, StatusPill, Table, type TableColumn } from '../../shared/ui/index.ts'
import ActionSections, { type ActionSection } from '../danger/ActionSections.vue'
import DangerDialog from '../danger/DangerDialog.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import WriteFields from '../danger/WriteFields.vue'
import { sysFields } from '../danger/actionsWrite.ts'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { writeExtraCheck } from '../danger/writeExtra.ts'
import { sysAcctKey } from '../danger/writeChecks.ts'
import { useStateSource } from '../overview/useStateSource.ts'

// 系统账户（sysacct）：单人开通一个运营方自有账户（POST /api/pri/v1/admin/system-accounts，system.account.open）。
// 幂等键是确定性的：hash(kind, purpose, risk_group, label)＋显式序号（默认 1）。刷新、换浏览器、重发都落在同一个开户操作号，
// 误重发不会多烧一个账户号（账户号约 189 个可用、不复用）；只有明确要「再开一个相同字段的账户」才递增序号。
// 清单来自账户服务读口（GET /system-accounts，state.read）；没提供时明示具名状态。另列本会话里提交过的记录（含状态未知的，
// 一律写「状态未知，用同键重试可收口」，不写「未开通」）；开通有了结果就重读清单。
const { t } = useI18n()
const state = useStateSource()
const action = useDangerousAction({
  // 键只取决于开户字段与序号；改了 ref／reason 不换键（后端同键异体＝6002，见页面提示）
  newKey: () => sysAcctKey(sysFields(action.form)),
  extraCheck: (id, form) => writeExtraCheck(id, form, []),
})
const tier = useFeatureTier('sysacct')
const auditBanner = computed(() => state.data.value?.audit_degraded === true || action.auditDegraded.value)

const SECTIONS: ActionSection[] = [{ key: 'open', feature: 'sysacct', actions: ['openSystemAccount'] }]

interface Entry {
  key: string
  kind: string
  purpose: string
  riskGroup: string
  label: string
  seq: string
  status: 'opened' | 'unknown'
  accountId: string
  accountGroupId: string
}
const entries = ref<Entry[]>([])

const list = useReadList({ perm: 'state.read', fetch: (_p, s) => useApi().listSystemAccounts(s) })
onMounted(() => void list.load())
// 兼容契约字段名：label／name、risk_group／group
const labelOf = (r: Record<string, unknown>): string => cellText(r['label'] ?? r['name'])
const groupOf = (r: Record<string, unknown>): string => cellText(r['risk_group'] ?? r['group'])

watch(action.result, (r) => {
  if (!r || action.spec.value?.id !== 'openSystemAccount') return
  void list.load()
  const f = sysFields(action.form)
  const key = sysAcctKey(f)
  const base = { key, kind: f.kind, purpose: f.purpose.trim(), riskGroup: f.riskGroup, label: f.label.trim(), seq: f.seq }
  let e: Entry | null = null
  if (r.ok && r.response.sysAccount) e = { ...base, status: 'opened', accountId: r.response.sysAccount.account_id, accountGroupId: r.response.sysAccount.account_group_id }
  else if (!r.ok && r.info.effect === 'unknown') e = { ...base, status: 'unknown', accountId: '', accountGroupId: '' }
  if (!e) return
  const i = entries.value.findIndex((x) => x.key === key)
  if (i >= 0) entries.value.splice(i, 1, e)
  else entries.value.unshift(e)
})

const opened = computed(() => {
  const r = action.result.value
  return r?.ok === true ? (r.response.sysAccount ?? null) : null
})
const keyConflict = computed(() => action.info.value?.kind === 'key_conflict')

const columns = computed<TableColumn[]>(() => [
  { key: 'kind', label: t('sysacct.table.kind') },
  { key: 'purpose', label: t('sysacct.table.purpose') },
  { key: 'riskGroup', label: t('sysacct.table.riskGroup'), numeric: true },
  { key: 'label', label: t('sysacct.table.label') },
  { key: 'seq', label: t('sysacct.table.seq'), numeric: true },
  { key: 'status', label: t('sysacct.table.status') },
  { key: 'account', label: t('sysacct.table.account') },
])
const tableRows = computed(() => entries.value as unknown as Record<string, unknown>[])
const asEntry = (r: Record<string, unknown>) => r as unknown as Entry
</script>

<template>
  <div
    class="page"
    data-testid="sysacct-page"
  >
    <div class="head">
      <h1 class="h1">
        {{ t('pages.systemAccounts') }}
      </h1>
      <RefreshControl :source="state" />
    </div>

    <UnresolvedBanner />

    <Banner
      v-if="auditBanner"
      variant="error"
      data-testid="sysacct-audit-banner"
    >
      <strong>{{ t('danger.audit.title') }}</strong>
      {{ t('danger.audit.body') }}
    </Banner>

    <ReadOnlyNotice v-if="!tier.canWrite.value" />

    <Banner
      variant="info"
      data-testid="sysacct-gap"
    >
      {{ t('sysacct.gap') }}
    </Banner>

    <ActionSections
      ns="sysacct"
      :sections="SECTIONS"
      :any-write="tier.canWrite.value"
      @begin="(id) => action.begin(id, { payload: { seq: '1' } })"
    />

    <Card
      pad="lg"
      data-testid="sysacct-list"
    >
      <h2 class="h2">
        {{ t('sysacct.list.title') }}
      </h2>
      <ReadStatus
        :list="list"
        who="account"
        testid="sysacct-read"
      />
      <p
        v-if="list.status.value === 'ok' && list.rows.value.length === 0"
        class="note"
        data-testid="sysacct-list-empty"
      >
        {{ t('sysacct.list.empty') }}
      </p>
      <div
        v-else-if="list.status.value === 'ok'"
        class="wrap"
      >
        <table class="tbl">
          <thead>
            <tr>
              <th
                v-for="c in ['account', 'kind', 'purpose', 'riskGroup', 'label', 'status']"
                :key="c"
                scope="col"
              >
                {{ t(`sysacct.list.columns.${c}`) }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="r in list.rows.value"
              :key="cellText(r['account'])"
              :data-testid="`sysacct-row-${cellText(r['account'])}`"
            >
              <td class="num">
                {{ cellText(r['account']) }}
              </td>
              <td>{{ cellText(r['kind']) }}</td>
              <td>{{ cellText(r['purpose']) }}</td>
              <td class="num">
                {{ groupOf(r) }}
              </td>
              <td>{{ labelOf(r) }}</td>
              <td>{{ cellText(r['status']) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <Button
        data-testid="sysacct-list-reload"
        @click="list.load()"
      >
        {{ t('sysacct.list.reload') }}
      </Button>
    </Card>

    <Card
      pad="lg"
      data-testid="sysacct-session"
    >
      <h2 class="h2">
        {{ t('sysacct.table.title') }}
      </h2>
      <p
        v-if="entries.length === 0"
        class="note"
        data-testid="sysacct-empty"
      >
        {{ t('sysacct.table.empty') }}
      </p>
      <Table
        v-else
        :columns="columns"
        :rows="tableRows"
        row-key="key"
        :caption="t('sysacct.table.title')"
        data-testid="sysacct-table"
      >
        <template #cell-status="{ row }">
          <StatusPill
            :status="asEntry(row).status === 'opened' ? 'healthy' : 'unhealthy'"
            :label="t(`sysacct.table.statuses.${asEntry(row).status}`)"
          />
        </template>
        <template #cell-account="{ row }">
          <template v-if="asEntry(row).status === 'opened'">
            <code>{{ asEntry(row).accountId }}</code>
            <small> ({{ asEntry(row).accountGroupId }})</small>
          </template>
          <span v-else>{{ t('sysacct.table.unknownHint') }}</span>
        </template>
      </Table>
    </Card>

    <DangerDialog
      :action="action"
      :state="state"
      :instruments="[]"
      :show-status="false"
    >
      <template #fields="{ disabled }">
        <WriteFields
          :action="action"
          :instruments="[]"
          :disabled="disabled"
        />
        <Banner
          v-if="keyConflict"
          variant="warn"
          class="full"
          data-testid="sysacct-key-conflict"
        >
          {{ t('sysacct.keyConflict') }}
        </Banner>
      </template>
      <template #receipt>
        <div
          v-if="opened"
          class="receipt"
          data-testid="sysacct-receipt"
        >
          <strong>{{ t('sysacct.receipt.title') }}</strong>
          {{ t('sysacct.receipt.body', { account: opened.account_id, group: opened.account_group_id, riskGroup: opened.risk_group, kind: opened.kind, label: opened.label }) }}
        </div>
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
.h1 {
  margin: 0;
  font-size: var(--fs-h2);
  line-height: var(--lh-h2);
}
.h2 {
  margin: 0 0 var(--sp-3);
  font-size: 16px;
}
.note {
  margin: 0;
  color: var(--muted);
  font-size: 13px;
}
.wrap {
  overflow-x: auto;
}
.tbl {
  border-collapse: collapse;
  width: 100%;
  font-size: 13px;
  margin-bottom: var(--sp-2);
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
.receipt {
  font-size: 14px;
}
.full {
  grid-column: 1 / -1;
}
</style>
