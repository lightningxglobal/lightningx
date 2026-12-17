<script setup lang="ts">
defineOptions({ name: 'UiTable' })

export interface TableColumn {
  key: string
  label: string
  numeric?: boolean
  sortable?: boolean
}

withDefaults(
  defineProps<{
    columns: TableColumn[]
    rows: Record<string, unknown>[]
    density?: 'default' | 'compact' | 'comfortable'
    caption?: string
    rowKey?: string
    // 返回 'bad' 的行整行淡红底＋左侧红条（颜色之外另有调用方给的文字／图标）；'muted' 的行文字灰显（如暂无数据）
    rowTone?: (row: Record<string, unknown>) => 'bad' | 'muted' | undefined
    // 可排序列：表头渲染成按钮，点击发 sort(列键)；当前排序列带 aria-sort 与方向图标（不只靠颜色）
    sortKey?: string
    sortDir?: 'asc' | 'desc'
    sortLabel?: (column: TableColumn) => string
  }>(),
  { density: 'default', caption: undefined, rowKey: undefined, rowTone: undefined, sortKey: undefined, sortDir: 'asc', sortLabel: undefined },
)
const emit = defineEmits<{ sort: [key: string] }>()
</script>

<template>
  <div class="wrap">
    <table
      class="tbl"
      :class="`d-${density}`"
    >
      <caption
        v-if="caption"
        class="cap"
      >
        {{ caption }}
      </caption>
      <thead>
        <tr>
          <th
            v-for="c in columns"
            :key="c.key"
            scope="col"
            :class="{ num: c.numeric }"
            :aria-sort="c.sortable ? (c.key === sortKey ? (sortDir === 'asc' ? 'ascending' : 'descending') : 'none') : undefined"
          >
            <button
              v-if="c.sortable"
              type="button"
              class="sort"
              :data-testid="`sort-${c.key}`"
              :aria-label="sortLabel ? sortLabel(c) : undefined"
              @click="emit('sort', c.key)"
            >
              {{ c.label }}
              <span
                class="arrow"
                aria-hidden="true"
              >{{ c.key === sortKey ? (sortDir === 'asc' ? '▲' : '▼') : '⇅' }}</span>
            </button>
            <template v-else>
              {{ c.label }}
            </template>
          </th>
        </tr>
      </thead>
      <tbody>
        <tr
          v-for="(r, i) in rows"
          :key="rowKey ? String(r[rowKey]) : i"
          :data-tone="rowTone?.(r)"
        >
          <td
            v-for="c in columns"
            :key="c.key"
            :data-label="c.label"
            :class="{ num: c.numeric }"
          >
            <slot
              :name="`cell-${c.key}`"
              :row="r"
              :value="r[c.key]"
            >
              {{ r[c.key] }}
            </slot>
          </td>
        </tr>
        <tr
          v-if="rows.length === 0"
          class="empty-row"
        >
          <td :colspan="columns.length">
            <slot name="empty" />
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.wrap {
  overflow: auto;
  max-height: inherit;
}
.tbl {
  width: 100%;
  border-collapse: separate;
  border-spacing: 0;
  font-size: 13px;
  line-height: 20px;
  color: var(--text);
}
.cap {
  text-align: left;
  padding: 8px 12px;
  color: var(--text-2);
}
th {
  position: sticky;
  top: 0;
  z-index: 1;
  text-align: left;
  font-weight: 600;
  background: var(--surface-2);
  color: var(--text-2);
  padding: 0 12px;
  height: 40px;
  border-bottom: 1px solid var(--border);
}
td {
  padding: 0 12px;
  height: 40px;
  border-bottom: 1px solid var(--border);
}
.d-comfortable td {
  height: 64px;
  padding-top: 12px;
  padding-bottom: 12px;
}
.d-comfortable th {
  height: 44px;
}
.d-comfortable th:first-child,
.d-comfortable td:first-child {
  padding-left: var(--sp-6);
}
.d-comfortable th:last-child,
.d-comfortable td:last-child {
  padding-right: var(--sp-6);
}
tr[data-tone='muted'] td {
  color: var(--muted);
}
.sort {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 0;
  font: inherit;
  font-weight: inherit;
  color: inherit;
  background: none;
  border: 0;
  cursor: pointer;
  text-align: inherit;
}
.sort:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.arrow {
  font-size: 11px;
}
tr[data-tone='bad'] td {
  background: var(--bad-bg);
}
tr[data-tone='bad'] td:first-child {
  box-shadow: inset 4px 0 0 var(--late-edge);
}
tbody tr:last-child td {
  border-bottom: 0;
}
.d-compact th,
.d-compact td {
  height: 32px;
}
.num {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
@media (max-width: 640px) {
  .tbl,
  .tbl tbody,
  .tbl tr,
  .tbl td {
    display: block;
  }
  .tbl thead {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
  }
  .tbl tr {
    border: 1px solid var(--border);
    border-radius: 12px;
    margin-bottom: 12px;
    padding: 8px 0;
  }
  .tbl td {
    display: flex;
    justify-content: space-between;
    gap: 16px;
    height: auto;
    min-height: 32px;
    align-items: center;
    border-bottom: 0;
  }
  tr[data-tone='bad'] {
    background: var(--bad-bg);
    box-shadow: inset 4px 0 0 var(--late-edge);
  }
  tr[data-tone='bad'] td {
    background: none;
    box-shadow: none;
  }
  .tbl td::before {
    content: attr(data-label);
    color: var(--muted);
  }
  .tbl .empty-row td::before {
    content: none;
  }
}
</style>
