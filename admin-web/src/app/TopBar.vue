<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref, useId, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import AppIcon from '../shared/icons/AppIcon.vue'
import { Breadcrumb, Dialog, IconButton, type Crumb } from '../shared/ui/index.ts'
import { useSessionStore } from '../stores/session.ts'
import GlobalStatus from './GlobalStatus.vue'
import OperatorMenu from './OperatorMenu.vue'
import ThemeToggle from './ThemeToggle.vue'

import { commandActions, entityPath, pageItems, parsePlace, readPlaces, savePlaces, visitPlace } from './commandTargets.ts'
import { ACTIONS } from '../features/danger/actions.ts'
import { useMarketApi } from '../api/index.ts'
import type { SymbolRow } from '../api/types.ts'
import { isRouteHidden } from './router.ts'

defineProps<{ showMenuButton: boolean; menuOpen: boolean }>()
const emit = defineEmits<{ menu: []; logout: [] }>()
const { t } = useI18n()
const route = useRoute()

const crumbs = computed<Crumb[]>(() => {
  const titleKey = route.meta.titleKey
  if (!titleKey) return []
  const out: Crumb[] = []
  const g = route.meta.groupKey
  if (g && g !== 'overview') out.push({ label: t(`nav.groups.${g}`) })
  out.push({ label: t(titleKey) })
  return out
})

const shortcut = /Mac|iPhone|iPad/.test(navigator.userAgent) ? '⌘K' : 'Ctrl K'

const router = useRouter()
const session = useSessionStore()
const open = ref(false)
const query = ref('')
const selected = ref(0)
const listId = useId()
const operator = computed(() => session.whoami?.operator ?? '')
const places = ref(readPlaces(operator.value))
watch(operator, name => { places.value = readPlaces(name) })
watch([() => route.path, operator], ([path, name]) => {
  if (!name || !parsePlace(path) || isRouteHidden(route.meta,session)) return
  visitPlace(places.value,path)
  savePlaces(name,places.value)
}, { immediate:true })
const symbols = ref<SymbolRow[]>([])
watch(open, async (visible, _, onCleanup) => {
  if (!visible || !session.has('state.read')) return
  const abort = new AbortController()
  onCleanup(() => abort.abort())
  try {
    const rows = await useMarketApi().instruments(abort.signal)
    if (!abort.signal.aborted) symbols.value = rows
  } catch { /* Page and account commands remain available when market data is down. */ }
})
function allowedPlace(path: string) {
  const destination = parsePlace(path)
  return destination && !isRouteHidden(router.resolve(path).meta,session) ? destination : null
}
function toggleFavorite() {
  const path = route.path
  if (!allowedPlace(path)) return
  const list = places.value.favorites
  places.value.favorites = list.includes(path) ? list.filter(p => p !== path) : [path,...list]
  savePlaces(operator.value,places.value)
}
function clearPlaces() {
  places.value = { recent: [], favorites: [] }
  savePlaces(operator.value,places.value)
}
interface Command { path: string; title: string; detail: string }
const results = computed(() => {
  const term = query.value.trim().toLowerCase()
  const found = new Map<string,Command>()
  function place(path: string, group = '') {
    const dest = allowedPlace(path)
    if (!dest || found.has(path)) return
    const label = dest.kind ? t('top.targets.'+dest.kind) + ' ' + dest.id : t('pages.'+dest.page.key)
    if (term && !(label+' '+path).toLowerCase().includes(term)) return
    found.set(path,{ path,title:label,detail:group || path })
  }
  for (const path of places.value.favorites) place(path,t('top.favorites'))
  for (const path of places.value.recent) place(path,t('top.recent'))
  if (term.startsWith('/')) place(query.value.trim())
  for (const item of pageItems) place(item.path)
  if (term) {
    for (const kind of ['account','user'] as const) {
      const path = entityPath(kind,term)
      if (path) place(path)
    }
    for (const symbol of symbols.value) {
      if (!symbol.symbol.toLowerCase().includes(term)) continue
      const path = entityPath('symbol',symbol.symbol)
      if (path) place(path)
    }
    for (const [page, ids] of Object.entries(commandActions)) {
      if (!allowedPlace(page)) continue
      for (const id of ids) {
        const action = ACTIONS[id]
        if (session.tierOf(action.feature) !== 'write') continue
        const title = t('danger.actions.'+id+'.entry')
        if (!(title+' '+id).toLowerCase().includes(term)) continue
        const path = page+'?open='+id
        found.set(path,{path,title,detail:t('top.action')})
      }
    }
  }
  return [...found.values()]
})
watch(results, () => { selected.value = 0 })
function show() {
  query.value = ''
  selected.value = 0
  open.value = true
}
function onShortcut(event: KeyboardEvent) {
  if (!(event.metaKey || event.ctrlKey) || event.altKey || event.key.toLowerCase() !== 'k') return
  if (document.querySelector('[aria-modal="true"]') || event.defaultPrevented) return
  event.preventDefault()
  show()
}
onMounted(() => window.addEventListener('keydown', onShortcut))
onBeforeUnmount(() => window.removeEventListener('keydown', onShortcut))
function move(step: number) {
  const count = results.value.length
  if (!count) return
  selected.value = (selected.value + step + count) % count
  document.getElementById(`${listId}-${selected.value}`)?.scrollIntoView?.({ block: 'nearest' })
}
function onQueryKey(event: KeyboardEvent) {
  if (event.isComposing || event.keyCode === 229) return
  switch (event.key) {
    case 'ArrowDown': move(1); break
    case 'ArrowUp': move(-1); break
    case 'Enter': choose(selected.value); break
    default: return
  }
  event.preventDefault()
}
function choose(index: number) {
  const item = results.value[index]
  if (!item) return
  open.value = false
  void router.push(item.path)
}
</script>

<template>
  <header
    class="top"
    data-testid="top-bar"
  >
    <IconButton
      v-if="showMenuButton"
      :label="menuOpen ? t('nav.collapseSidebar') : t('nav.openMenu')"
      class="menu-btn"
      data-testid="menu-toggle"
      @click="emit('menu')"
    >
      <AppIcon name="menu" />
    </IconButton>
    <Breadcrumb
      class="crumbs"
      :items="crumbs"
      :label="t('top.breadcrumb')"
    />
    <span class="grow" />
    <GlobalStatus />
    <button
      type="button"
      class="cmdk"
      aria-haspopup="dialog"
      :aria-expanded="open"
      @click="show"
      :aria-label="t('top.commandPalette')"
      :title="t('top.commandPalette')"
      data-testid="command-palette-button"
    >
      <AppIcon name="search" />
      <span class="cmdk-text">{{ t('top.commandPalette') }}</span>
      <kbd>{{ shortcut }}</kbd>
    </button>
    <ThemeToggle />
    <OperatorMenu @logout="emit('logout')" @clear-places="clearPlaces" />
    <Teleport to="body">
      <Dialog v-model="open" :title="t('top.commandPalette')" close-on-overlay>
        <input
          v-model="query"
          class="query"
          role="combobox"
          aria-expanded="true"
          aria-autocomplete="list"
          :aria-controls="listId"
          :aria-activedescendant="results.length ? listId + '-' + selected : undefined"
          :aria-label="t('top.searchPages')"
          :placeholder="t('top.searchPages')"
          @keydown="onQueryKey"
        >
        <ul :id="listId" class="results" role="listbox" :aria-label="t('top.searchPages')">
          <li
            v-for="(item, i) in results"
            :id="listId + '-' + i"
            :key="item.path"
            role="option"
            :aria-selected="i === selected"
            @click="choose(i)"
          >
            {{ item.title }} <small>{{ item.detail }}</small>
          </li>
        </ul>
        <p v-if="!results.length" role="status">{{ t('top.noResults') }}</p>
        <template #footer="{ close }">
          <button v-if="allowedPlace(route.path)" type="button" class="dismiss" data-testid="favorite-place" @click="toggleFavorite">
            {{ places.favorites.includes(route.path) ? t('top.unfavorite') : t('top.favorite') }}
          </button>
          <button type="button" class="dismiss" @click="close">{{ t('top.closeSearch') }}</button>
        </template>
      </Dialog>
    </Teleport>
  </header>
</template>

<style scoped>
.top {
  position: sticky;
  top: 0;
  z-index: 5;
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  min-height: 60px;
  padding: var(--sp-2) var(--page-gutter);
  background: color-mix(in srgb, var(--bg) 88%, transparent);
  backdrop-filter: blur(8px);
  border-bottom: 1px solid var(--hairline);
}
.grow {
  flex: 1;
}
.menu-btn {
  border-color: var(--border-strong);
}
.crumbs {
  min-width: 0;
  white-space: nowrap;
}
.cmdk {
  display: flex;
  align-items: center;
  gap: 10px;
  height: 36px;
  min-width: 190px;
  padding: 0 var(--sp-2) 0 var(--sp-3);
  font: inherit;
  font-size: var(--fs-table);
  color: var(--muted);
  background: var(--surface);
  border: 1px solid var(--border-strong);
  border-radius: 10px;
}
.cmdk, .results li, .dismiss {
  cursor: pointer;
}
.cmdk kbd {
  margin-left: auto;
  padding: 1px 6px;
  font-family: var(--font-sans);
  font-size: var(--fs-caption);
  color: var(--text-2);
  background: var(--surface-2);
  border: 1px solid var(--border);
  border-radius: 6px;
}
@media (max-width: 1279px) {
  .cmdk {
    min-width: 0;
    width: 36px;
    padding: 0;
    justify-content: center;
  }
  .cmdk-text,
  .cmdk kbd {
    display: none;
  }
}
.query, .dismiss {
  box-sizing: border-box;
  font: inherit;
  color: var(--text);
  border: 1px solid var(--border-strong);
  border-radius: 8px;
  background: var(--surface);
  padding: 9px 12px;
}
.query { width: 100%; }
.results {
  max-height: 46vh;
  overflow-y: auto;
  list-style: none;
  margin: 10px 0;
  padding: 0;
}
.results li {
  display: flex;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 12px;
  border-radius: 6px;
}
.results small { color: var(--muted); }
.results [aria-selected="true"], .results li:hover { background: var(--surface-2); }
@media (max-width: 767px) {
  .top {
    gap: var(--sp-2);
  }
  .crumbs :deep(li:not(:last-child)) {
    display: none;
  }
}
</style>
