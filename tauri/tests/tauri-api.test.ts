import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { installTauriApi } from '../src/tauriApi'

const listeners = vi.hoisted(() => new Map<string, (ev: { payload: unknown }) => void>())
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, callback: (ev: { payload: unknown }) => void) => {
    listeners.set(name, callback)
  },
}))
vi.mock('../../app/src/renderer/src/utils', () => ({ setMediaUrlResolver: vi.fn() }))
vi.mock('../src/bindings', () => ({
  commands: {
    bootInfo: async () => ({ settings: { language: 'ja' }, pendingNotices: [], dbFound: true }),
    startImageDrag: async (ids: number[]) => {
      if (ids.length > 1) throw new Error('DoDragDrop returned HRESULT 0x80004005')
      return { requested: 1, copied: 0 }
    },
  },
  tauriEvents: {
    dragEnter: { listen: vi.fn() },
    dragLeave: { listen: vi.fn() },
    dragDrop: { listen: vi.fn() },
  },
}))

beforeEach(async () => {
  vi.stubGlobal('window', { dispatchEvent: vi.fn() })
  vi.stubGlobal('document', { visibilityState: 'visible' })
  vi.stubGlobal('MouseEvent', class {})
  await installTauriApi()
})

afterEach(() => {
  listeners.clear()
  vi.unstubAllGlobals()
})

it('delivers a tray request received before React mounts, including after a StrictMode remount', async () => {
  listeners.get('shiori://open-settings')!({ payload: null })
  const provisional = vi.fn()
  window.api.onOpenSettings(provisional)()
  const open = vi.fn()
  window.api.onOpenSettings(open)
  await Promise.resolve()
  expect(provisional).not.toHaveBeenCalled()
  expect(open).toHaveBeenCalledTimes(1)
})

it('reports a drag when none of the requested files could be staged', async () => {
  const report = vi.fn()
  window.api.onImagesDragTruncated(report)
  window.api.startImageDrag([1])
  await vi.waitFor(() => expect(report).toHaveBeenCalledWith({ requested: 1, copied: 0 }))
})

it('reports a drag that failed to start the same way, without the internal error', async () => {
  const report = vi.fn()
  const notice = vi.fn()
  window.api.onImagesDragTruncated(report)
  window.api.onAppNotice(notice)
  window.api.startImageDrag([1, 2])
  await vi.waitFor(() => expect(report).toHaveBeenCalledWith({ requested: 2, copied: 0 }))
  expect(notice).not.toHaveBeenCalled()
})
