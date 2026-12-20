import { afterEach, expect, it, vi } from 'vitest'
import { migrateElectronPreferences } from '../src/electronPreferences'

afterEach(() => { vi.unstubAllGlobals() })

it('preserves WebView choices, limits fields and never restores deleted history twice', async () => {
  const data = new Map([['shiori-view-mode', 'grid']])
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => data.set(k, v),
  })
  const read = vi.fn(async (): Promise<[string, string][]> => [
    ['shiori-view-mode', 'timeline'],
    ['shiori.searchHistory', '["テスト",20]'],
    ['shiori-sidebar-width', '260'],
    ['shiori-detail-width', 'NaN'],
    ['shiori-product-tour-offered-v1', '1'],
    ['shiori-setup-guide-v1', '{"tutorialSeen":true}'],
    ['unknown', 'extra'],
  ])
  await migrateElectronPreferences(read)
  expect(data.get('shiori-view-mode')).toBe('grid')
  expect(data.get('shiori.searchHistory')).toBe('["テスト"]')
  expect(data.get('shiori-sidebar-width')).toBe('260')
  expect(data.has('shiori-detail-width')).toBe(false)
  expect(data.get('shiori-product-tour-offered-v1')).toBe('1')
  expect(JSON.parse(data.get('shiori-setup-guide-v1')!).tutorialSeen).toBe(true)
  expect(data.has('unknown')).toBe(false)
  data.delete('shiori.searchHistory')
  await migrateElectronPreferences(read)
  expect(read).toHaveBeenCalledTimes(1)
  expect(data.has('shiori.searchHistory')).toBe(false)
})
