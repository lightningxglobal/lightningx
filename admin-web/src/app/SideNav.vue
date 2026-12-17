<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { summarize, useStateSource } from '../features/overview/useStateSource.ts'
import AppIcon from '../shared/icons/AppIcon.vue'
import { useSessionStore } from '../stores/session.ts'
import { NAV, accessOf } from './nav.ts'
import { useNavPrefs } from './navPrefs.ts'

const emit = defineEmits<{ navigate: [] }>()
const { t } = useI18n()
const session = useSessionStore()
const prefs = useNavPrefs()

// 总览项上的迟到角标：与全局状态条共用同一个 state 数据源。读不到（失联）时不显示角标——不拿旧数据说话。
const source = session.has('state.read') ? useStateSource() : null
const lateCount = computed(() => {
  if (!source || source.lastError.value !== null || !source.data.value) return 0
  return summarize(source.data.value).late
})

// 只渲染可访问的项；没有任何可访问项的分组整组不渲染（不灰显、不折叠展示）。
const groups = computed(() =>
  NAV.map((g) => ({ key: g.key, items: g.items.filter((i) => accessOf(i, session) !== 'hidden') })).filter((g) => g.items.length > 0),
)
</script>

<template>
  <nav
    :aria-label="t('nav.label')"
    class="nav"
    data-testid="side-nav"
  >
    <div class="brand">
      <span
        class="mark"
        aria-hidden="true"
      >{{ t('app.brandMark') }}</span>
      <span class="name">
        {{ t('app.brand') }}
        <small>{{ t('app.title') }}</small>
      </span>
    </div>
    <section
      v-for="g in groups"
      :key="g.key"
      class="group"
      :data-testid="`nav-group-${g.key}`"
    >
      <h2
        v-if="g.key !== 'overview'"
        class="gh"
      >
        <button
          type="button"
          class="gbtn"
          :aria-expanded="!prefs.isCollapsed(g.key)"
          :aria-label="t('nav.groupToggle', { group: t(`nav.groups.${g.key}`) })"
          @click="prefs.toggle(g.key)"
        >
          {{ t(`nav.groups.${g.key}`) }}
          <AppIcon
            class="chev"
            :name="prefs.isCollapsed(g.key) ? 'chevRight' : 'chevDown'"
            :size="14"
          />
        </button>
      </h2>
      <div v-show="g.key === 'overview' || !prefs.isCollapsed(g.key)">
        <ul class="list">
          <li
            v-for="i in g.items"
            :key="i.key"
          >
            <RouterLink
              :to="i.path"
              class="item"
              @click="emit('navigate')"
            >
              <AppIcon :name="i.icon" />
              <span class="label">{{ t(`pages.${i.key}`) }}</span>
              <span
                v-if="accessOf(i, session) === 'read'"
                class="ro"
                :data-testid="`nav-readonly-${i.key}`"
              >
                <AppIcon
                  name="eye"
                  :size="12"
                />{{ t('nav.readOnlyMark') }}
              </span>
              <span
                v-if="i.key === 'overview' && lateCount > 0"
                class="badge"
                data-testid="nav-late-badge"
              >
                <span aria-hidden="true">{{ lateCount }}</span>
                <span class="sr-only">{{ t('nav.lateBadge', { n: lateCount }) }}</span>
              </span>
            </RouterLink>
          </li>
        </ul>
      </div>
    </section>
  </nav>
</template>

<style scoped>
.nav {
  display: flex;
  flex-direction: column;
  gap: var(--sp-4);
  padding: var(--sp-5) 14px var(--sp-6);
}
.brand {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: var(--sp-1) 10px var(--sp-4);
  font-size: 15px;
  font-weight: var(--fw-semibold);
}
.mark {
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  border-radius: var(--radius-control);
  background: var(--primary);
  color: var(--on-primary);
  font-size: var(--fs-body);
}
.name small {
  display: block;
  font-size: var(--fs-caption);
  line-height: 14px;
  font-weight: var(--fw-regular);
  color: var(--muted);
}
.gh {
  margin: 0 0 var(--sp-1);
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
}
.gbtn {
  display: flex;
  align-items: center;
  gap: var(--sp-1);
  width: 100%;
  padding: var(--sp-1) 10px;
  font: inherit;
  font-weight: var(--fw-medium);
  letter-spacing: 0.04em;
  color: var(--muted);
  background: transparent;
  border: 0;
  border-radius: var(--radius-control);
  cursor: pointer;
}
.gbtn:hover {
  background: var(--surface-2);
}
.chev {
  margin-left: auto;
}
.gbtn:focus-visible,
.item:focus-visible {
  outline: var(--focus-ring-width) solid var(--primary);
  outline-offset: var(--focus-ring-offset);
}
.list {
  margin: 0;
  padding: 0;
  list-style: none;
}
.item {
  position: relative;
  display: flex;
  align-items: center;
  gap: 10px;
  height: 38px;
  padding: 0 10px;
  font-size: var(--fs-body);
  color: var(--text-2);
  text-decoration: none;
  border-radius: 10px;
}
a.item:hover {
  background: var(--surface-2);
  color: var(--text);
}
a.item.router-link-exact-active {
  background: var(--soft);
  color: var(--soft-text);
  font-weight: var(--fw-semibold);
}
a.item.router-link-exact-active::before {
  content: '';
  position: absolute;
  left: -14px;
  top: 9px;
  bottom: 9px;
  width: 3px;
  border-radius: 0 3px 3px 0;
  background: var(--primary);
}
.ro {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  margin-left: auto;
  padding: 0 6px;
  height: 18px;
  font-size: var(--fs-caption);
  border: 1px solid var(--border-strong);
  border-radius: 9px;
  color: var(--text-2);
}
.badge {
  display: grid;
  place-items: center;
  min-width: 20px;
  height: 20px;
  margin-left: auto;
  padding: 0 6px;
  font-size: var(--fs-caption);
  font-weight: var(--fw-semibold);
  border-radius: 10px;
  background: var(--bad-bg);
  color: var(--bad);
}
</style>
