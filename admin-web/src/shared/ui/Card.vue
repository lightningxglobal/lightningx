<script setup lang="ts">
defineOptions({ name: 'UiCard' })

withDefaults(defineProps<{ title?: string; pad?: 'md' | 'lg' | 'none' }>(), { title: undefined, pad: 'md' })
</script>

<template>
  <section
    class="card"
    :class="`pad-${pad}`"
  >
    <header
      v-if="title || $slots['header']"
      class="head"
    >
      <slot name="header">
        <h3 class="title">
          {{ title }}
        </h3>
      </slot>
    </header>
    <div class="body">
      <slot />
    </div>
    <footer
      v-if="$slots['footer']"
      class="foot"
    >
      <slot name="footer" />
    </footer>
  </section>
</template>

<style scoped>
.card {
  background: var(--surface);
  border: 1px solid var(--hairline);
  border-radius: var(--radius-lg);
  box-shadow: var(--card-shadow);
  color: var(--text);
}
.pad-md {
  padding: 16px 20px;
}
.pad-lg {
  padding: var(--sp-6);
}
.pad-none {
  padding: 0;
  overflow: hidden;
}
.head {
  margin-bottom: 12px;
}
.title {
  margin: 0;
  font-size: 16px;
  line-height: 24px;
  font-weight: 600;
}
.foot {
  margin-top: 12px;
  color: var(--text-2);
}
</style>
