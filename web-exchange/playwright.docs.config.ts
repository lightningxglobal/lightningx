import { defineConfig } from '@playwright/test';

export default defineConfig({
  testDir: './docs-e2e',
  use: { browserName: 'chromium', channel: 'msedge' },
});
