<script setup lang="ts">
defineOptions({ name: 'UiBreadcrumb' })

export interface Crumb {
  label: string
  href?: string
}
defineProps<{ items: Crumb[]; label: string }>()
const emit = defineEmits<{ navigate: [item: Crumb] }>()
</script>

<template>
  <nav
    :aria-label="label"
    class="bc"
  >
    <ol class="list">
      <li
        v-for="(c, i) in items"
        :key="i"
        class="item"
      >
        <span
          v-if="i === items.length - 1 || !c.href"
          class="cur"
          :aria-current="i === items.length - 1 ? 'page' : undefined"
        >{{ c.label }}</span>
        <a
          v-else
          :href="c.href"
          class="link"
          @click="emit('navigate', c)"
        >{{ c.label }}</a>
        <span
          v-if="i < items.length - 1"
          class="sep"
          aria-hidden="true"
        >/</span>
      </li>
    </ol>
  </nav>
</template>

<style scoped>
.list {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin: 0;
  padding: 0;
  list-style: none;
  font-size: 13px;
  line-height: 20px;
}
.item {
  display: flex;
  gap: 8px;
}
.link {
  color: var(--primary);
  border-radius: 4px;
}
.link:focus-visible {
  outline: 2px solid var(--primary);
  outline-offset: 2px;
}
.cur {
  color: var(--text);
}
.sep {
  color: var(--muted);
}
</style>
