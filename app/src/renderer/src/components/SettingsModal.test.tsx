// @vitest-environment jsdom
import type { ComponentProps } from 'react'
import { act, cleanup, fireEvent, render, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { SETTINGS_DEFAULTS } from '../../../shared/settingsDefaults'
import SettingsModal from './SettingsModal'

vi.mock('../i18n', () => ({
  useT: () => ({ t: (key: string) => key, tp: (key: string, count: number) => `${key}:${count}` }),
}))

function props(): ComponentProps<typeof SettingsModal> {
  return {
    settings: SETTINGS_DEFAULTS, startup: false, taggerReady: false,
    taggerProgress: null, retagProgress: null, extensionStatus: null,
    onClose: vi.fn(), onToggleStartup: vi.fn(), onUpdateCaptureHotkey: vi.fn(async () => true),
    onUpdateClipHotkey: vi.fn(async () => true), onUpdateReplayHotkey: vi.fn(async () => true), onUpdateSetting: vi.fn(),
    onTaggerDownload: vi.fn(), onTaggerCancelDownload: vi.fn(), onTaggerDelete: vi.fn(),
    onTaggerRetagAll: vi.fn(), onShowWhatsNew: vi.fn(),
    onShareExport: vi.fn(async () => ({ canceled: true })),
    onShareImport: vi.fn(async () => ({ canceled: true })),
  }
}

describe('SettingsModal', () => {
  const getStorageInfo = vi.fn(async () => null)
  beforeEach(() => {
    getStorageInfo.mockClear()
    // IPC subscriptions remain active for the lifetime of the settings modal.
    vi.stubGlobal('api', {
      getAppVersion: vi.fn(async () => '1.5.0'), getWsPort: vi.fn(async () => 8765),
      onCaptureMoveProgress: vi.fn(() => () => {}), getStorageInfo,
    })
  })
  afterEach(() => { cleanup(); vi.unstubAllGlobals() })

  it('使用量はデータを開くまで取得せず、タブを往復しても再取得しない', async () => {
    const ui = render(<SettingsModal {...props()} />)
    expect(getStorageInfo).not.toHaveBeenCalled()
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.tag')) })
    expect(getStorageInfo).not.toHaveBeenCalled()
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.data')) })
    expect(getStorageInfo).toHaveBeenCalledTimes(1)
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.tag')) })
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.data')) })
    expect(getStorageInfo).toHaveBeenCalledTimes(1)
  })

  it('最後に変更を押した欄だけがキーを受け取る', async () => {
    const p = props()
    const ui = render(<SettingsModal {...p} />)
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.capture')) })
    const [capture, clip] = ui.getAllByText('action.change')
    fireEvent.click(capture)
    fireEvent.click(clip)
    fireEvent.keyDown(document, { key: 'j', code: 'KeyJ', altKey: true })
    expect(ui.getAllByText('Alt+J')).toHaveLength(1)
    await act(async () => { fireEvent.click(ui.getByText('action.confirm')) })
    expect(p.onUpdateClipHotkey).toHaveBeenCalledWith('Alt+J')
    expect(p.onUpdateCaptureHotkey).not.toHaveBeenCalled()
  })

  it('キー入力待ちでタブを移動しても Escape で閉じられる', async () => {
    const p = props()
    const ui = render(<SettingsModal {...p} />)
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.capture')) })
    fireEvent.click(ui.getAllByText('action.change')[0])
    fireEvent.click(ui.getByText('settings.tab.general'))
    fireEvent.keyDown(document, { key: 'Escape' })
    await vi.waitFor(() => expect(p.onClose).toHaveBeenCalledTimes(1))
  })

  // 設定画面へ渡す保存の口は 1 本（onUpdateSetting）。押した選択肢が、そのキーと値で届くこと。
  it('基本・データのタブで選んだ値が、そのキーで保存に渡る', async () => {
    const p = props()
    const ui = render(<SettingsModal {...p} />)
    fireEvent.click(ui.getByText('settings.theme.dark'))
    expect(p.onUpdateSetting).toHaveBeenLastCalledWith('theme', 'dark')
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.data')) })
    const still = within(ui.getByRole('group', { name: 'settings.resizeStill' }))
    const video = within(ui.getByRole('group', { name: 'settings.resizeVideo' }))
    expect(still.getByText('settings.captureResize.source').getAttribute('aria-pressed')).toBe('true')
    expect(video.getByText('settings.videoResize.fhd').getAttribute('aria-pressed')).toBe('true')
    expect(ui.queryByText('settings.videoResize.warning')).toBeNull()
    fireEvent.click(video.getByText('settings.captureResize.source'))
    expect(p.onUpdateSetting).toHaveBeenLastCalledWith('videoResize', 'source')
    ui.rerender(<SettingsModal {...p} settings={{ ...p.settings, videoResize: 'source' }} />)
    expect(video.getByText('settings.videoResize.warning')).toBeTruthy()
    ui.rerender(<SettingsModal {...p} settings={{ ...p.settings, videoResize: 'hd' }} />)
    expect(ui.queryByText('settings.videoResize.warning')).toBeNull()
    fireEvent.click(still.getByText('settings.captureResize.hd'))
    expect(p.onUpdateSetting).toHaveBeenLastCalledWith('captureResize', 'hd')
    fireEvent.click(ui.getByText('settings.captureResize.fhd'))
    expect(p.onUpdateSetting).toHaveBeenLastCalledWith('captureResize', 'fhd')
    fireEvent.click(ui.getByText('settings.videoExportFormat.h264'))
    expect(p.onUpdateSetting).toHaveBeenLastCalledWith('videoExportFormat', 'h264')
  })

  it('共有書き出し中に別タブへ移っても、処理中の状態と完了結果を保持する', async () => {
    let finish!: (result: { canceled: boolean; count: number }) => void
    const p = props()
    p.onShareExport = vi.fn(() => new Promise<{ canceled: boolean; count: number }>((resolve) => { finish = resolve }))
    const ui = render(<SettingsModal {...p} />)
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.data')) })
    fireEvent.click(ui.getByText('settings.exportLibrary'))
    fireEvent.click(ui.getByText('settings.tab.about'))
    fireEvent.click(ui.getByText('settings.tab.data'))
    expect((ui.getByText('settings.exporting') as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(ui.getByText('settings.tab.about'))
    await act(async () => { finish({ canceled: false, count: 3 }) })
    fireEvent.click(ui.getByText('settings.tab.data'))
    expect(ui.getByText('toast.exported:3')).toBeTruthy()
    expect(p.onShareExport).toHaveBeenCalledTimes(1)
  })

  it('元ファイルの無いものがあれば聞き、書き出すを選んだときだけ残りを書き出す', async () => {
    const p = props()
    p.onShareExport = vi.fn(async (agreedMissing?: number) =>
      agreedMissing ? { canceled: false, count: 120 } : { canceled: false, missing: 3, exportable: 120 })
    const ui = render(<SettingsModal {...p} />)
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.data')) })
    await act(async () => { fireEvent.click(ui.getByText('settings.exportLibrary')) })
    expect(ui.getByText('dialog.exportMissing.libraryMessage')).toBeTruthy()
    expect(p.onShareExport).toHaveBeenCalledTimes(1)
    await act(async () => { fireEvent.click(ui.getByText('action.cancel')) })
    await vi.waitFor(() => expect(ui.queryByText('dialog.exportMissing.libraryMessage')).toBeNull())
    expect(p.onShareExport).toHaveBeenCalledTimes(1)

    await act(async () => { fireEvent.click(ui.getByText('settings.exportLibrary')) })
    await act(async () => { fireEvent.click(ui.getByText('dialog.exportMissing.proceed')) })
    await vi.waitFor(() => expect(ui.getByText('toast.exported:120')).toBeTruthy())
    expect(p.onShareExport).toHaveBeenLastCalledWith(3)
    // 閉じる動きが終わるまで待つ（残すと、片付けた後に状態を変えて落ちる）。
    await vi.waitFor(() => expect(ui.queryByText('dialog.exportMissing.libraryMessage')).toBeNull())
  })

  it('聞いている間にさらに無くなったら、書き出さずに新しい数でもう一度聞く', async () => {
    const p = props()
    p.onShareExport = vi.fn(async (agreedMissing?: number) =>
      agreedMissing === 53 ? { canceled: false, count: 70 }
        : agreedMissing ? { canceled: false, missing: 53, exportable: 70 }
          : { canceled: false, missing: 3, exportable: 120 })
    const ui = render(<SettingsModal {...p} />)
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.data')) })
    await act(async () => { fireEvent.click(ui.getByText('settings.exportLibrary')) })
    await act(async () => { fireEvent.click(ui.getByText('dialog.exportMissing.proceed')) })
    await vi.waitFor(() => expect(p.onShareExport).toHaveBeenLastCalledWith(3))
    // 前の確認が閉じる動きに巻き込まれて消えないこと。
    await act(async () => { await new Promise((r) => setTimeout(r, 600)) })
    expect(ui.getByText('dialog.exportMissing.libraryMessage')).toBeTruthy()
    expect(ui.queryByText(/^toast\.exported/)).toBeNull()
    await act(async () => { fireEvent.click(ui.getByText('dialog.exportMissing.proceed')) })
    await vi.waitFor(() => expect(ui.getByText('toast.exported:70')).toBeTruthy())
    expect(p.onShareExport).toHaveBeenLastCalledWith(53)
    await vi.waitFor(() => expect(ui.queryByText('dialog.exportMissing.libraryMessage')).toBeNull())
  })

  it('書き出せるものが 1 枚も無ければ、聞かずに失敗を出す', async () => {
    const p = props()
    p.onShareExport = vi.fn(async () => ({ canceled: false, missing: 3, exportable: 0 }))
    const ui = render(<SettingsModal {...p} />)
    await act(async () => { fireEvent.click(ui.getByText('settings.tab.data')) })
    await act(async () => { fireEvent.click(ui.getByText('settings.exportLibrary')) })
    expect(ui.getByText('settings.exportFailed')).toBeTruthy()
    expect(ui.queryByText('dialog.exportMissing.libraryMessage')).toBeNull()
  })
})
