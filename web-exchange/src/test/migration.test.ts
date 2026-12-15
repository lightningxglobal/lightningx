import { existsSync, readFileSync } from 'node:fs'
import { expect, it } from 'vitest'
import { BRAND } from '../shared/brand'

it('builds LightningX from the Rust checkout without Go runtime files', () => {
  expect(BRAND.name).toBe('LightningX')
  expect(existsSync('testdata/fixtures/symbols.json')).toBe(true)
  expect(readFileSync('src/features/home/Sections.tsx', 'utf8')).not.toContain('developer-guide/')
  expect(readFileSync('playwright.config.ts', 'utf8')).not.toContain('go build')
})
