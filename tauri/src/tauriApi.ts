import { listen } from '@tauri-apps/api/event'
import {
  commands,
  tauriEvents,
  type BootInfo_Serialize,
  type ChooseCaptureRootResult_Serialize,
  type SettingsPatch,
} from './bindings'
import type { ExportImagesResult, FramesVerified, ShioriApi } from '../../app/src/shared/api'
import type { FrameQuality, TrimProgress, TrimVideoResult, VideoApi } from '../../app/src/shared/api.video'
import type {
  AppNotice,
  CaptureData,
  ChooseCaptureRootResult,
  DeleteImageResult,
  ExtensionTimecode,
  ImageListRequest,
  ImageQuery,
  ImageTag,
  LibraryImportMode,
  Settings,
  WhatsNewData,
} from '../../app/src/shared/types'
import { releaseNotesFor } from '../../app/src/shared/releaseNotes'
import { setMediaUrlResolver } from '../../app/src/renderer/src/utils'

function channel<T>(): {
  emit: (data: T) => void
  on: (cb: (data: T) => void) => () => void
} {
  const subscribers = new Set<(data: T) => void>()
  return {
    emit: (data) => subscribers.forEach((cb) => cb(data)),
    on: (cb) => {
      subscribers.add(cb)
      return () => {
        subscribers.delete(cb)
      }
    },
  }
}

/**
 * Buffered channel: events emitted before the first React subscriber mounts are queued and
 * replayed immediately when the first subscriber registers (eliminates cold-boot race drops).
 */
function bufferedChannel<T>(): {
  emit: (data: T) => void
  on: (cb: (data: T) => void) => () => void
} {
  const subscribers = new Set<(data: T) => void>()
  const queue: T[] = []
  return {
    emit: (data) => {
      if (subscribers.size === 0) {
        queue.push(data)
        return
      }
      subscribers.forEach((cb) => cb(data))
    },
    on: (cb) => {
      subscribers.add(cb)
      if (queue.length > 0) {
        const pending = queue.splice(0, queue.length)
        queueMicrotask(() => {
          for (const item of pending) {
            subscribers.forEach((subscriber) => subscriber(item))
          }
        })
      }
      return () => {
        subscribers.delete(cb)
      }
    },
  }
}

async function awaitedEventChannel<T>(
  eventName: string,
  buffered = false,
): Promise<(cb: (data: T) => void) => () => void> {
  const ch = buffered ? bufferedChannel<T>() : channel<T>()
  await listen<T>(eventName, (ev) => {
    ch.emit(ev.payload)
  })
  return ch.on
}

function tauriEventChannel<T>(eventName: string): (cb: (data: T) => void) => () => void {
  const ch = channel<T>()
  void listen<T>(eventName, (ev) => {
    ch.emit(ev.payload)
  })
  return ch.on
}

function toSettingsPatch(patch: Partial<Settings>): SettingsPatch {
  const out: SettingsPatch = {}
  if (patch.thumbnailSize !== undefined) out.thumbnailSize = patch.thumbnailSize
  if (patch.clipMaxSeconds !== undefined) out.clipMaxSeconds = patch.clipMaxSeconds
  if (patch.clipNotify !== undefined) out.clipNotify = patch.clipNotify
  if (patch.captureNotify !== undefined) out.captureNotify = patch.captureNotify
  if (patch.replayEnabled !== undefined) out.replayEnabled = patch.replayEnabled
  if (patch.replaySeconds !== undefined) out.replaySeconds = patch.replaySeconds
  if (patch.lowMemoryMode !== undefined) out.lowMemoryMode = patch.lowMemoryMode
  if (patch.showAiTags !== undefined) out.showAiTags = patch.showAiTags
  if (patch.theme !== undefined) out.theme = patch.theme
  if (patch.language !== undefined) out.language = patch.language
  if (patch.videoExportFormat !== undefined) out.videoExportFormat = patch.videoExportFormat
  if (patch.captureResize !== undefined) out.captureResize = patch.captureResize
  if (patch.videoResize !== undefined) out.videoResize = patch.videoResize
  if (patch.lastRunVersion !== undefined) out.lastRunVersion = patch.lastRunVersion
  return out
}

function toChooseCaptureRootResult(r: ChooseCaptureRootResult_Serialize): ChooseCaptureRootResult {
  if (r.ok) {
    return {
      ok: true,
      path: r.path ?? '',
      moved: r.moved ?? 0,
      missing: r.missing ?? 0,
    }
  }
  if (r.reason === 'needs-confirm') {
    return {
      ok: false,
      reason: 'needs-confirm',
      path: r.path ?? '',
      count: r.count ?? 0,
      bytes: r.bytes ?? 0,
    }
  }
  if (r.reason === 'move-conflict') {
    return {
      ok: false,
      reason: 'move-conflict',
      conflictPath: r.conflictPath ?? '',
    }
  }
  const reason =
    r.reason === 'invalid' ||
    r.reason === 'unwritable' ||
    r.reason === 'move-canceled' ||
    r.reason === 'move-failed'
      ? r.reason
      : 'canceled'
  return { ok: false, reason }
}

const filePathMap = new WeakMap<File, string>()

function dispatchSyntheticFileDrag(type: 'dragenter' | 'dragleave' | 'drop', paths: string[]): void {
  const target = document.querySelector('#root > div') ?? document.getElementById('root')
  if (!target) return
  const files: File[] = paths.map((p) => {
    const name = p.split(/[\\/]/).pop() || 'file'
    const f = new File([], name)
    filePathMap.set(f, p)
    return f
  })
  const ev = new Event(type, { bubbles: true, cancelable: true })
  Object.defineProperty(ev, 'dataTransfer', {
    value: {
      types: ['Files'],
      files,
      dropEffect: 'copy',
    },
  })
  target.dispatchEvent(ev)
}

export async function installTauriApi(): Promise<BootInfo_Serialize> {
  // Subscribe to backend push notices BEFORE calling bootInfo() (which sets RENDERER_READY=true)
  // using a buffered channel so notices arriving before App.tsx mounts are replayed instead of dropped.
  const notice = bufferedChannel<AppNotice>()
  await listen<AppNotice>('shiori://app-notice', (ev) => {
    notice.emit(ev.payload)
  })

  const [onCapture, onExtensionTimecode, onOpenSettingsRaw, onUpdateDownloaded] = await Promise.all([
    awaitedEventChannel<CaptureData>('shiori://capture'),
    awaitedEventChannel<ExtensionTimecode>('shiori://extension-timecode'),
    awaitedEventChannel<unknown>('shiori://open-settings', true),
    awaitedEventChannel<string>('shiori://updater-downloaded', true),
  ])

  const boot = await commands.bootInfo()

  setMediaUrlResolver(
    (id, kind) => `http://127.0.0.1:${boot.httpPort}/capfile?id=${id}&kind=${kind}`,
  )

  const dragTruncated = channel<{ requested: number; copied: number }>()
  const whatsNew = bufferedChannel<WhatsNewData>()

  const onFramesVerified = tauriEventChannel<FramesVerified>('shiori://frames-verified')
  const onTrimProgress = tauriEventChannel<TrimProgress>('shiori://trim-progress')
  const onExportProgress = tauriEventChannel<{ current: number; total: number }>('shiori://export-progress')
  const onShareImportProgress = tauriEventChannel<{ current: number; total: number }>('shiori://share-import-progress')
  const onCaptureMoveProgress = tauriEventChannel<{ current: number; total: number }>('shiori://capture-move-progress')
  const onTaggerDone = tauriEventChannel<{ imageId: number }>('shiori://tagger-done')
  const onTaggerDownloadProgress = tauriEventChannel<number>('shiori://tagger-download-progress')
  const onTaggerError = tauriEventChannel<string>('shiori://tagger-error')
  const onTaggerRetagProgress = tauriEventChannel<{ current: number; total: number }>('shiori://tagger-retag-progress')
  const onTaggerRetagDone = tauriEventChannel<{ tagged: number; canceled: boolean }>('shiori://tagger-retag-done')
  let pendingOpenSettings = boot.openSettingsOnBoot

  // Bridge Tauri v2 native OS file drag-drop events into App.tsx's React useFileDrop handlers
  void tauriEvents.dragEnter.listen((ev) => {
    dispatchSyntheticFileDrag('dragenter', ev.payload.paths ?? [])
  })
  void tauriEvents.dragLeave.listen(() => {
    dispatchSyntheticFileDrag('dragleave', [])
  })
  void tauriEvents.dragDrop.listen((ev) => {
    dispatchSyntheticFileDrag('drop', ev.payload.paths ?? [])
  })

  const api: ShioriApi & VideoApi = {
    // ── 一覧・検索・読み込み（Rust + SQLite + FTS5） ──
    listImages: (req: ImageListRequest) => commands.listImages(req),
    countImages: (query: ImageQuery) => commands.countImages(query),
    listAllImages: (query: ImageQuery) => commands.listAllImages(query),
    listSites: () => commands.listSites(),
    listAllTags: (includeAi = false) => commands.listAllTags(includeAi),
    getImage: (id: number) => commands.getImage(id),

    // ── タイトル・メモ・タイムシート・一括削除（Rust + SQLite） ──
    updateImageTitle: async (id: number, title: string) => {
      await commands.updateImageTitle(id, title)
    },
    updateImageMemo: async (id: number, memo: string) => {
      await commands.updateImageMemo(id, memo)
    },
    getTimesheet: (imageId: number) => commands.getTimesheet(imageId),
    saveTimesheet: async (imageId: number, data: string, rowKey?: string) => {
      await commands.saveTimesheet(imageId, data, rowKey ?? '')
    },
    deleteImagesBulk: async (ids: number[]): Promise<DeleteImageResult[]> => {
      const outcomes = await commands.deleteImagesBulk(ids)
      return outcomes.map((r) =>
        r.ok ? { ok: true, id: r.id } : { ok: false, id: r.id, error: r.error ?? 'delete failed' },
      )
    },

    // ── タグ（取得・追加・削除・一括・全削除） ──
    taggerGetTags: (imageId: number) => commands.getImageTags(imageId),
    taggerGetTagsBulk: async (imageIds: number[]) => {
      const entries = await commands.getImageTagsBulk(imageIds)
      const map: Record<number, ImageTag[]> = {}
      for (const entry of entries) {
        map[entry.imageId] = entry.tags
      }
      return map
    },
    taggerAddTag: async (imageId: number, tagName: string, source?: 'manual' | 'ai') => {
      await commands.addTag(imageId, tagName, source ?? null)
    },
    taggerRemoveTag: async (imageId: number, tagName: string) => {
      await commands.removeTag(imageId, tagName)
    },
    taggerAddTagBulk: async (imageIds: number[], tagName: string, source?: 'manual' | 'ai') => {
      await commands.addTagBulk(imageIds, tagName, source ?? null)
    },
    taggerRemoveTagBulk: async (imageIds: number[], tagName: string) => {
      await commands.removeTagBulk(imageIds, tagName)
    },
    taggerRemoveTagFromAll: (tagName: string) => commands.removeTagFromAll(tagName),

    // ── 動画コマ表 ──
    getClipFrames: async (imageId: number) => {
      const res = await commands.getClipFrames(imageId)
      return {
        ...(res.interrupted ? { interrupted: true } : {}),
        filePtsRange: res.filePtsRange ?? undefined,
        pts: res.pts,
        dur: res.dur,
        sourceBased: res.sourceBased,
        rowKey: res.rowKey,
        quality: res.quality as FrameQuality[],
        ...(res.gaps && res.gaps.length > 0 ? { gaps: res.gaps } : {}),
        ...(res.unconfirmed ? { unconfirmed: true } : {}),
      }
    },
    getTimelineStrip: (imageId: number, count: number) => commands.getTimelineStrip(imageId, count),

    // ── 設定・拡張・サムネ修復・ストレージ ──
    getSettings: () => commands.getSettings(),
    setSettings: async (patch: Partial<Settings>) => {
      await commands.setSettings(toSettingsPatch(patch))
    },
    setCaptureHotkey: (hotkey: string) => commands.setCaptureHotkey(hotkey),
    setClipHotkey: (hotkey: string) => commands.setClipHotkey(hotkey),
    setReplayHotkey: (hotkey: string) => commands.setReplayHotkey(hotkey),
    getStorageInfo: () => commands.getStorageInfo(),
    getAppVersion: async () => boot.appVersion,
    getExtensionPath: () => commands.getExtensionPath(),
    showExtensionFolder: async () => {
      await commands.showExtensionFolder()
    },
    getWsPort: () => commands.getWsPort(),
    imagesRepairThumbs: () => commands.repairThumbs(),
    getStartup: () => commands.getStartup(),
    setStartup: async (enabled: boolean) => {
      await commands.setStartup(enabled)
    },

    // ── OS 連携（フォルダ表示・URL・Win32 ネイティブ DoDragDrop） ──
    showInFolder: async (imageId: number) => {
      await commands.showInFolder(imageId)
    },
    openUrl: async (url: string) => {
      await commands.openUrl(url)
    },
    startImageDrag: (ids: number[]) => {
      void commands
        .startImageDrag(ids)
        .then((res) => {
          if (res.copied < res.requested) {
            dragTruncated.emit({ requested: res.requested, copied: res.copied })
          }
        })
        .catch(() => {
          // Nothing was handed over: App.tsx shows toast.dragFailed in the user's language.
          // The backend logs the reason.
          dragTruncated.emit({ requested: ids.length, copied: 0 })
        })
        .finally(() => {
          // Clear useSelection's selfDragRef even if the user dropped outside Shiori and immediately
          // drags an external file back in without hovering Shiori first.
          window.dispatchEvent(new MouseEvent('mousemove', { buttons: 0 }))
        })
    },

    // ── M4: 動画編集・書き出し・ライブラリ共有・取り込み・クリップボード・保存先変更 ──
    exportImages: async (
      imageIds: number[],
      options?: { agreedMissing?: number },
    ): Promise<ExportImagesResult> => {
      const res = await commands.exportImages(imageIds, options?.agreedMissing ?? 0)
      if (res.canceled) {
        return res.count !== undefined ? { canceled: true, count: res.count } : { canceled: true }
      }
      if (res.writeFailed) {
        return { canceled: false, writeFailed: true }
      }
      if (res.missing !== undefined) {
        return {
          canceled: false,
          missing: res.missing,
          exportable: res.exportable ?? 0,
        }
      }
      return {
        canceled: false,
        count: res.count ?? 0,
        truncated: res.truncated ?? false,
        notConverted: res.notConverted ?? 0,
      }
    },
    imagesExportCancel: async () => {
      await commands.imagesExportCancel()
    },
    chooseCaptureRoot: async () => toChooseCaptureRootResult(await commands.chooseCaptureRoot()),
    moveCaptureRoot: async (path: string) =>
      toChooseCaptureRootResult(await commands.moveCaptureRoot(path)),
    cancelCaptureMove: async () => {
      await commands.cancelCaptureMove()
    },
    onCaptureMoveProgress,
    shareExport: async (options?: { agreedMissing?: number }) => {
      const res = await commands.shareExport(options?.agreedMissing ?? 0)
      return {
        canceled: res.canceled,
        ...(res.missing !== undefined ? { missing: res.missing, exportable: res.exportable ?? 0 } : {}),
        ...(res.count !== undefined ? { count: res.count } : {}),
        ...(res.path !== undefined ? { path: res.path } : {}),
      }
    },
    shareExportCancel: async () => {
      await commands.shareExportCancel()
    },
    shareImport: async (mode: LibraryImportMode) => {
      const res = await commands.shareImport(mode)
      return {
        canceled: res.canceled,
        ...(res.count !== undefined ? { count: res.count } : {}),
        ...(res.errors !== undefined ? { errors: res.errors } : {}),
      }
    },
    shareImportCancel: async () => {
      await commands.shareImportCancel()
    },
    importFiles: (paths: string[]) => commands.importFiles(paths),
    clipboardPaste: async () => {
      const res = await commands.clipboardPaste()
      if (res.ok && res.id !== undefined) {
        return { ok: true, id: res.id }
      }
      return { ok: false, reason: res.reason === 'empty' ? 'empty' : 'error' }
    },
    clipboardCopyImage: (id: number) => commands.clipboardCopyImage(id),
    getPathForFile: (file: File) => filePathMap.get(file) ?? '',
    saveClipStill: (id, seconds, row) => commands.saveClipStill(id, seconds, row),
    trimVideo: async (
      imageId: number,
      inSec: number,
      outSec: number,
      removeAudio: boolean,
      wholeClip?: boolean,
    ): Promise<TrimVideoResult> => {
      const res = await commands.trimVideo(
        imageId,
        Number.isFinite(inSec) ? inSec : null,
        Number.isFinite(outSec) ? outSec : null,
        removeAudio,
        wholeClip ?? null,
      )
      if (res.ok && res.newId !== undefined) {
        return { ok: true, newId: res.newId }
      }
      return { ok: false, error: res.error ?? 'trim failed' }
    },
    onTrimProgress,

    // ── M5: AI 自動タグ付け（WD ViT Tagger v3 / ONNX Runtime） ──
    taggerEnsure: async () => {
      await commands.taggerEnsure()
    },
    taggerCancelDownload: async () => {
      await commands.taggerCancelDownload()
    },
    taggerDelete: () => commands.taggerDelete(),
    taggerIsDownloaded: () => commands.taggerIsDownloaded(),
    taggerRetagAll: async () => {
      await commands.taggerRetagAll()
    },
    taggerRetagCancel: async () => {
      await commands.taggerRetagCancel()
    },

    // ── M6: 自動アップデート ──
    updaterQuitAndInstall: async () => {
      await commands.updaterQuitAndInstall()
    },
    getDownloadedUpdate: () => commands.getDownloadedUpdate(),

    // ── Push チャンネル ──
    onAppNotice: notice.on,
    onImagesDragTruncated: dragTruncated.on,
    onCapture,
    onImportOcrIndexed: tauriEventChannel<void>('shiori://import-ocr-indexed'),
    onOpenSettings: (cb) => {
      const unsub = onOpenSettingsRaw(() => cb())
      if (pendingOpenSettings) {
        pendingOpenSettings = false
        queueMicrotask(() => cb())
      }
      return unsub
    },
    onExtensionTimecode,
    onWhatsNew: whatsNew.on,
    onExportProgress,
    onShareImportProgress,
    onTaggerDone,
    onTaggerDownloadProgress,
    onTaggerError,
    onTaggerRetagProgress,
    onTaggerRetagDone,
    onUpdateDownloaded,
    onFramesVerified,
  }

  window.api = api

  // Enqueue sticky startup notices immediately into the buffered channel (delivered as soon as
  // App.tsx subscribes, regardless of mount duration). Defer non-sticky toasts & What's New
  // until the window is actually visible so --hidden login startup never auto-dismisses them
  // inside an invisible window.
  const isEn = boot.settings.language === 'en'
  if (boot.settingsLoadProblem === 'corrupt') {
    notice.emit({
      level: 'error',
      message: isEn
        ? 'Your settings file was damaged, so Shiori started with default settings.'
        : '設定ファイルが破損していたため、デフォルト設定で起動しました。',
      sticky: true,
    })
  } else if (boot.settingsLoadProblem === 'unreadable') {
    notice.emit({
      level: 'error',
      message: isEn
        ? 'Shiori could not read your settings file, so it started with default settings.\nTo protect the original file, settings changed during this session will not be saved. Restart Shiori.'
        : '設定ファイルを読み込めなかったため、デフォルト設定で起動しました。\n元の設定ファイルを守るため、この起動中に変更した設定はファイルへ保存されません。Shiori を再起動してください。',
      sticky: true,
    })
  }
  const deferredNonSticky: Array<() => void> = []
  for (const p of boot.pendingNotices) {
    const level = p.level === 'error' || p.level === 'warning' ? p.level : 'info'
    if (p.sticky) {
      notice.emit({ level, message: p.message, sticky: true })
    } else {
      deferredNonSticky.push(() => notice.emit({ level, message: p.message, sticky: false }))
    }
  }
  if (boot.dbBackupFailed) {
    deferredNonSticky.push(() =>
      notice.emit({
        level: 'warning',
        message: isEn
          ? 'Shiori could not back up your database. If something goes wrong, changes made since the last successful backup may not be recoverable. Check your free disk space.'
          : 'データベースをバックアップできませんでした。次に問題が発生した場合、最後に成功したバックアップ以降の変更を復元できない可能性があります。ディスクの空き容量を確認してください。',
      }),
    )
  }
  if (boot.updatedToVersion) {
    const updatedVer = boot.updatedToVersion
    const notes = releaseNotesFor(updatedVer, boot.settings.language)
    deferredNonSticky.push(() => {
      if (notes && notes.length > 0) {
        whatsNew.emit({ version: updatedVer, notes })
      } else {
        notice.emit({
          level: 'info',
          message: isEn
            ? `Shiori updated to v${updatedVer}`
            : `Shiori を v${updatedVer} に更新しました`,
        })
      }
    })
  }
  if (boot.isDevIsolated) {
    const cloneNote = boot.clonedFromProd ? '（本番DBから初回スナップショット作成）' : ''
    deferredNonSticky.push(() =>
      notice.emit({
        level: 'info',
        message: `開発モード（Shiori-Dev 隔離）— ${boot.totalImages} 件読み込み${cloneNote}`,
      }),
    )
  } else if (!boot.dbFound) {
    deferredNonSticky.push(() =>
      notice.emit({
        level: 'warning',
        message: `DB が見つかりませんでした: ${boot.dbPath}`,
      }),
    )
  }

  const flushDeferred = () => {
    for (const fn of deferredNonSticky.splice(0, deferredNonSticky.length)) {
      fn()
    }
  }
  if (document.visibilityState === 'visible') {
    flushDeferred()
  } else {
    const onVisible = () => {
      if (document.visibilityState === 'visible') {
        document.removeEventListener('visibilitychange', onVisible)
        flushDeferred()
      }
    }
    document.addEventListener('visibilitychange', onVisible)
  }

  return boot
}
