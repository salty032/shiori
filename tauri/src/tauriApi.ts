import { commands, type BootInfo_Serialize } from './bindings'
import type { ShioriApi } from '../../app/src/shared/api'
import type { FrameQuality, VideoApi } from '../../app/src/shared/api.video'
import type {
  AppNotice,
  ImageListRequest,
  ImageQuery,
  ImageTag,
  Settings,
} from '../../app/src/shared/types'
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

export async function installTauriApi(): Promise<BootInfo_Serialize> {
  const boot = await commands.bootInfo()

  setMediaUrlResolver(
    (id, kind) => `http://127.0.0.1:${boot.httpPort}/capfile?id=${id}&kind=${kind}`,
  )

  let settings: Settings = { ...boot.settings }
  const notice = channel<AppNotice>()
  const noop = channel<never>()

  function pendingMilestoneNotice(action: string, milestone: string): void {
    notice.emit({
      level: 'info',
      message: `「${action}」は ${milestone} で実装予定です`,
    })
  }

  const api: ShioriApi & VideoApi = {
    // ── 一覧・検索・読み込み（Rust + SQLite / tauri-specta 型生成） ──
    listImages: (req: ImageListRequest) => commands.listImages(req),
    countImages: (query: ImageQuery) => commands.countImages(query),
    listAllImages: (query: ImageQuery) => commands.listAllImages(query),
    listSites: () => commands.listSites(),
    listAllTags: (includeAi = false) => commands.listAllTags(includeAi),
    getImage: (id: number) => commands.getImage(id),
    getTimesheet: (imageId: number) => commands.getTimesheet(imageId),

    // ── タグ取得 ──
    taggerGetTags: (imageId: number) => commands.getImageTags(imageId),
    taggerGetTagsBulk: async (imageIds: number[]) => {
      const entries = await commands.getImageTagsBulk(imageIds)
      const map: Record<number, ImageTag[]> = {}
      for (const entry of entries) {
        map[entry.imageId] = entry.tags
      }
      return map
    },

    // ── 動画コマ表 ──
    getClipFrames: async (imageId: number) => {
      const res = await commands.getClipFrames(imageId)
      return {
        pts: res.pts,
        dur: res.dur,
        sourceBased: res.sourceBased,
        quality: res.quality as FrameQuality[],
        ...(res.gaps && res.gaps.length > 0 ? { gaps: res.gaps } : {}),
      }
    },
    getTimelineStrip: async () => null,

    // ── OS 連携 ──
    showInFolder: async (imageId: number) => {
      await commands.showInFolder(imageId)
    },
    openUrl: async (url: string) => {
      await commands.openUrl(url)
    },
    startImageDrag: () => {
      pendingMilestoneNotice('外部アプリへのドラッグ', 'M1')
    },

    // ── 設定（M1 で settings.json 永続化を接続） ──
    getSettings: async () => ({ ...settings }),
    setSettings: async (patch) => {
      settings = { ...settings, ...patch }
    },
    setCaptureHotkey: async (hotkey) => {
      settings = { ...settings, captureHotkey: hotkey }
      return true
    },
    setClipHotkey: async (hotkey) => {
      settings = { ...settings, clipHotkey: hotkey }
      return true
    },
    getStartup: async () => false,
    setStartup: async () => pendingMilestoneNotice('自動起動設定', 'M6'),
    getExtensionPath: async () => boot.dataDir,
    getAppVersion: async () => boot.appVersion,
    getWsPort: async () => null,
    getStorageInfo: async () => {
      pendingMilestoneNotice('ストレージ容量計算', 'M1')
      return {
        captureDir: boot.dataDir,
        captureBytes: 0,
        thumbnailBytes: 0,
        dbBytes: 0,
        modelBytes: 0,
        imageCount: boot.totalImages,
        videoCount: 0,
      }
    },

    // ── M1〜M6 で順次実装する書き込み・撮影・録画・AI コマンド ──
    updateImageTitle: async () => pendingMilestoneNotice('タイトル編集', 'M1'),
    updateImageMemo: async () => pendingMilestoneNotice('メモ編集', 'M1'),
    saveTimesheet: async () => pendingMilestoneNotice('タイムシート保存', 'M1'),
    deleteImagesBulk: async (ids) => {
      pendingMilestoneNotice('削除', 'M1')
      return ids.map((id) => ({ ok: false, id, error: 'M1 で実装予定' }))
    },
    taggerAddTag: async () => pendingMilestoneNotice('タグ追加', 'M1'),
    taggerRemoveTag: async () => pendingMilestoneNotice('タグ削除', 'M1'),
    taggerAddTagBulk: async () => pendingMilestoneNotice('タグ一括追加', 'M1'),
    taggerRemoveTagBulk: async () => pendingMilestoneNotice('タグ一括削除', 'M1'),
    taggerRemoveTagFromAll: async () => {
      pendingMilestoneNotice('タグ全削除', 'M1')
      return 0
    },
    exportImages: async () => {
      pendingMilestoneNotice('書き出し', 'M4')
      return { canceled: true }
    },
    imagesExportCancel: async () => {},
    imagesRepairThumbs: async () => {
      pendingMilestoneNotice('サムネ修復', 'M2')
      return { repaired: 0, failed: 0 }
    },
    showExtensionFolder: async () => pendingMilestoneNotice('拡張フォルダ', 'M2'),
    chooseCaptureRoot: async () => {
      pendingMilestoneNotice('保存先変更', 'M4')
      return { ok: false, reason: 'canceled' }
    },
    moveCaptureRoot: async () => ({ ok: false, reason: 'canceled' }),
    cancelCaptureMove: async () => {},
    onCaptureMoveProgress: () => () => {},
    updaterQuitAndInstall: async () => {},
    getDownloadedUpdate: async () => null,
    taggerEnsure: async () => pendingMilestoneNotice('AI タガー', 'M5'),
    taggerCancelDownload: async () => {},
    taggerDelete: async () => ({ removedTags: 0 }),
    taggerIsDownloaded: async () => false,
    taggerRetagAll: async () => pendingMilestoneNotice('AI 再タグ付け', 'M5'),
    taggerRetagCancel: async () => {},
    shareExport: async () => {
      pendingMilestoneNotice('ライブラリ書き出し', 'M4')
      return { canceled: true }
    },
    shareExportCancel: async () => {},
    shareImport: async () => {
      pendingMilestoneNotice('ライブラリ読み込み', 'M4')
      return { canceled: true }
    },
    shareImportCancel: async () => {},
    importFiles: async () => {
      pendingMilestoneNotice('ファイル取り込み', 'M4')
      return { count: 0, errors: [], truncated: false }
    },
    clipboardPaste: async () => {
      pendingMilestoneNotice('貼り付け', 'M4')
      return { ok: false, reason: 'empty' }
    },
    clipboardCopyImage: async () => {
      pendingMilestoneNotice('クリップボードコピー', 'M4')
      return false
    },
    getPathForFile: () => '',
    trimVideo: async () => {
      pendingMilestoneNotice('トリミング', 'M4')
      return { ok: false, error: 'M4 で実装予定' }
    },
    onTrimProgress: () => () => {},

    // ── Push チャンネル ──
    onAppNotice: notice.on,
    onCapture: noop.on,
    onOpenSettings: noop.on,
    onWhatsNew: noop.on,
    onExtensionTimecode: noop.on,
    onExportProgress: noop.on,
    onShareImportProgress: noop.on,
    onImagesDragTruncated: noop.on,
    onTaggerDone: noop.on,
    onTaggerDownloadProgress: noop.on,
    onTaggerError: noop.on,
    onTaggerRetagProgress: noop.on,
    onTaggerRetagDone: noop.on,
    onUpdateDownloaded: noop.on,
    onFramesVerified: noop.on,
  }

  window.api = api

  setTimeout(() => {
    if (boot.isDevIsolated) {
      const cloneNote = boot.clonedFromProd ? '（本番DBから初回スナップショット作成）' : ''
      notice.emit({
        level: 'info',
        message: `開発モード（Shiori-Dev 隔離）— ${boot.totalImages} 件読み込み${cloneNote}`,
      })
    } else if (!boot.dbFound) {
      notice.emit({
        level: 'warning',
        message: `DB が見つかりませんでした: ${boot.dbPath}`,
      })
    }
  }, 600)

  return boot
}
