import { loadSetupGuideState, SETUP_GUIDE_STORAGE_KEY } from '../../app/src/renderer/src/setupGuideState'

const migrated = 'shiori-electron-preferences-v1'
const historyKey = 'shiori.searchHistory'

function clean(key: string, value: string): string | null {
  switch (key) {
    case 'shiori-view-mode':
      return value === 'grid' || value === 'timeline' ? value : null
    case 'shiori-sidebar-width':
    case 'shiori-detail-width':
      return Number.isFinite(Number(value)) && Number(value) > 0 ? value : null
    case 'shiori-product-tour-offered-v1':
      return value === '1' ? value : null
    case SETUP_GUIDE_STORAGE_KEY:
      return JSON.stringify(loadSetupGuideState({ getItem: () => value }))
    case historyKey:
      try {
        const history: unknown = JSON.parse(value)
        return Array.isArray(history)
          ? JSON.stringify(history.filter((v) => typeof v === 'string').slice(0, 8))
          : null
      } catch {
        return null
      }
    default:
      return null
  }
}

// Run before importing the stores that read localStorage during module initialization.
export async function migrateElectronPreferences(
  read: () => Promise<[string, string][]>,
): Promise<void> {
  try {
    const state = localStorage.getItem(migrated)
    if (state === '1') return
    const historyOnly = state === 'history-only'
    if (historyOnly && localStorage.getItem(historyKey) !== null) {
      // An empty array also counts: the user cleared their history in Shiori 2.
      localStorage.setItem(migrated, '1')
      return
    }
    // Once the new UI opens, never import old layout or guide state on a later launch.
    if (!historyOnly) localStorage.setItem(migrated, 'history-only')
    for (const [key, raw] of await read()) {
      if (historyOnly && key !== historyKey) continue
      if (localStorage.getItem(key) !== null) continue
      const value = clean(key, raw)
      if (value !== null) localStorage.setItem(key, value)
    }
    localStorage.setItem(migrated, '1')
  } catch {
    // Retry missing history on the next launch. Never log search terms.
    console.warn('Could not migrate Electron preferences')
  }
}
