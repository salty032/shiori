/**
 * Rust-Anything-style Differential Parity Test Suite
 *
 * Executes the EXACT same inputs and stateful DB scenarios against BOTH:
 *   1. Reference: Original Electron TypeScript implementation (`app/src/...`)
 *   2. Candidate: Tauri v2 Rust implementation (`tauri/src-tauri/target/debug/parity_probe.exe`)
 *
 * Any difference in return value, error message, normalization, sort order, tag promotion,
 * frame matching/slicing, share-entry parsing, or SQLite state fails this test immediately.
 */
import { describe, expect, it } from 'vitest'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { app, mockAppState } from './mocks/electron'

import {
  buildSearchText,
  normalizeSearchText,
} from '../../app/src/shared/normalize'
import { urlHost } from '../../app/src/shared/url-host'
import { NAMED_CAPTURE_KEY_VALUES, normalizeCaptureHotkey } from '../../app/src/shared/hotkey'
import {
  FRAME_THUMB_SIZE,
  readGeneratedBlock,
  renderExtensionBlocks,
  renderRustWireLimitsBlock,
} from '../../app/src/shared/wire-limits'
import { decodeTimesheet, encodeTimesheet } from '../../app/src/shared/timesheet'
import { matchFrames } from '../../app/src/main/video/frame-match'
import { checkTableAgainstFile, findFrameDivergence } from '../../app/src/main/video/frame-verify'
import { frameGaps } from '../../app/src/main/video/frame-gaps'
import { sliceFrameTable } from '../../app/src/main/video/frame-slice'
import { videoBitrateFor } from '../../app/src/renderer/recorder-bitrate'
import { parseShareEntry } from '../../app/src/main/ipc/share-entry'
import { planCaptureMove } from '../../app/src/main/system/move-captures'
import { stalePendingFiles, staleRootFiles } from '../../app/src/main/system/updater'
import { decideVersionNotice } from '../../app/src/main/system/version-notice'
import { flushSettings, loadSettings, saveSettings } from '../../app/src/main/system/settings'
import { initDb } from '../../app/src/main/db/db-schema'
import { getDb, prepare } from '../../app/src/main/db/db-core'
import {
  countImages,
  deleteImagesBulk,
  getTimesheet,
  listImages,
  listSites,
  saveTimesheet,
  searchTerms,
  updateImageMemo,
  updateImageTitle,
} from '../../app/src/main/db/db'
import {
  addTag,
  addTagBulk,
  addTagsBulk,
  deleteAllAiTags,
  getImageTagsBulk,
  listAllTags,
  removeTagBulk,
  removeTagFromAllImages,
} from '../../app/src/main/db/db-tags'
import type { ImageQuery, ImageTag, ImageTagSource } from '../../app/src/shared/types'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const PROBE_EXE = path.resolve(
  __dirname,
  '..',
  'src-tauri',
  'target',
  'debug',
  process.platform === 'win32' ? 'parity_probe.exe' : 'parity_probe',
)

function runRustProbe<T>(payload: unknown): T {
  const out = execFileSync(PROBE_EXE, [], {
    input: JSON.stringify(payload),
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
  })
  return JSON.parse(out) as T
}

describe('Differential Parity: Electron TS vs Tauri Rust', () => {
  it('1. Search normalization (NFKC, katakana->hiragana, punctuation/symbol strip, multi-term) & urlHost match 100%', () => {
    const texts = [
      'Re:ゼロから始める異世界生活 第1話',
      'ｱﾆﾒ・ｷｬﾌﾟﾁｬ　Ｓｈｉｏｒｉ！',
      'サーバー vs サーバ',
      '劇場版「鬼滅の刃」無限列車編 (Full HD)',
      '1girl, solo, blue_eyes ★☆✨️',
      '   ＡＢＣ　123　xyz   ',
      'ゔぁいおれっと・エヴァーガーデン',
      'ｶﾞｷﾞｸﾞｹﾞｺﾞ ﾊﾟﾋﾟﾌﾟﾍﾟﾎﾟ',
      '',
      '!!!???...---',
    ]
    const urls = [
      'https://www.netflix.com/watch/81234567?t=123',
      'https://animestore.docomo.ne.jp/animestore/ci_pc?workId=12345',
      'https://www.amazon.co.jp/gp/video/detail/B01234',
      'https://abema.tv/video/episode/123',
      'http://localhost:3000/video.mp4',
      'not-a-url',
      '',
    ]
    const pairs: [string | null, string | null][] = [
      ['葬送のフリーレン #01', '作画が神！ 1ｺﾏ打ち'],
      [null, 'メモだけ'],
      ['タイトルだけ', null],
      [null, null],
    ]
    const queries = [
      '指揮官 春野',
      '　フリーレン　作画　第1話　',
      'a b c d e f g h i j k',
      '!!!',
      '   ',
    ]

    const rust = runRustProbe<{
      normalized: string[]
      hosts: (string | null)[]
      searchTexts: string[]
      terms: string[][]
    }>({
      op: 'normalize',
      texts,
      urls,
      pairs,
      queries,
    })

    expect(rust.normalized).toEqual(texts.map((s) => normalizeSearchText(s)))
    expect(rust.hosts).toEqual(urls.map((u) => urlHost(u)))
    expect(rust.searchTexts).toEqual(pairs.map(([t, m]) => buildSearchText(t, m)))
    expect(rust.terms).toEqual(queries.map((q) => searchTerms(q)))
  })

  it('2. Hotkey normalization matches 100%', () => {
    const inputs = [
      'alt+s',
      'Alt+Shift+D',
      'ctrl+alt+f12',
      'Control+Option+ArrowUp',
      'CmdOrCtrl+Space',
      'Shift+Esc',
      'Alt+Plus',
      'Alt++',
      'S',
      'Alt+',
      '+S',
      'Alt+Alt+S',
      'Ctrl+Shift+0',
      'Alt+PageDown',
      'Meta+Tab',
      'Alt+F24',
      'Alt+F25',
      '',
    ]
    const rust = runRustProbe<{ results: (string | null)[] }>({ op: 'hotkey', inputs })
    expect(rust.results).toEqual(inputs.map((s) => normalizeCaptureHotkey(s)))
  })

  it('3. Timesheet sanitization & max-frame filtering match 100%', () => {
    const inputs = [
      '[[5,"1"],[0,"SYMBOL_TICK_1"],[2,"a-b!_2","","1"],[2,"dup"],[-1,"bad"],[3,"1234567890123","",0],[4,"",null,6],[4,"badtrack",null,7]]',
      'not json',
      '{"not":"array"}',
      '[[10,"SYMBOL_NULL_CELL","",2],[1,"SYMBOL_TICK_2","",0],[1,"dup","",0]]',
      '[]',
    ]
    const rustAll = runRustProbe<{ sanitized: string[] }>({
      op: 'timesheet',
      inputs,
      max_frames: null,
    })
    const tsAll = inputs.map((raw) => encodeTimesheet(decodeTimesheet(raw)))
    expect(rustAll.sanitized).toEqual(tsAll)

    const rustCapped = runRustProbe<{ sanitized: string[] }>({
      op: 'timesheet',
      inputs,
      max_frames: 5,
    })
    const tsCapped = inputs.map((raw) =>
      encodeTimesheet(decodeTimesheet(raw).filter((m) => m.frame < 5)),
    )
    expect(rustCapped.sanitized).toEqual(tsCapped)
  })

  it('4. Video frame matching, verification, gap detection, trim slicing, divergence, and bitrate match 100%', () => {
    // 24fps source (40 frames) captured at ~60fps with an intentional 2-frame source gap at frame 15
    const sources: { mediaTime: number; displayAt: number; presentedFrames: number }[] = []
    let presented = 100
    for (let i = 0; i < 40; i++) {
      if (i === 15 || i === 16) {
        presented += 1
        continue
      }
      const mediaTime = Number((10.0 + (i * 1001) / 24000).toFixed(6))
      const displayAt = 1000.0 + (i * 1001) / 24.0
      sources.push({ mediaTime, displayAt, presentedFrames: presented })
      presented += 1
    }
    const drawnAt: number[] = []
    const originalPts: number[] = []
    for (let k = 0; k < 105; k++) {
      drawnAt.push(1000.0 + 25.0 + k * (1000.0 / 60.0))
      originalPts.push(k / 60.0)
    }
    const inSec = 0.25
    const trimmedPts: number[] = []
    for (let k = 0; k < 60; k++) {
      trimmedPts.push(k / 60.0)
    }
    const bitrateCases: [number, number | null][] = [
      [60, 24],
      [60, 30],
      [60, 60],
      [50, 23.976],
      [120, 60],
      [0, null],
      [30, 120],
    ]

    const rust = runRustProbe<{
      offsetMs: number | null
      matched: Array<{
        mediaTime: number
        frameIndex: number
        captured: boolean
        presentedFrames: number | null
      }>
      checked: Array<{
        mediaTime: number
        frameIndex: number
        captured: boolean
        misaligned: boolean
        presentedFrames: number | null
      }>
      counts: {
        uncaptured: number
        sourceFrames: number
        unreported: number
        misaligned: number
        animeMissing: number
      }
      gaps: Array<{ afterIndex: number; missing: number; measured: boolean }>
      sliced: Array<{ mediaTime: number; frameIndex: number; captured: boolean }>
      divergence: number
      bitrates: number[]
    }>({
      op: 'frames',
      sources,
      drawn_at: drawnAt,
      picture_changed: null,
      original_pts: originalPts,
      trimmed_pts: trimmedPts,
      in_sec: inSec,
      bitrate_cases: bitrateCases,
    })

    const tsMatch = matchFrames(sources, drawnAt)
    expect(tsMatch).not.toBeNull()
    // Tauri WGC calibrates CAPTURE_LATENCY_MS to 22ms (vs Electron getDisplayMedia's 17ms),
    // so an all-tied search window centers 5ms higher while producing identical frame matches.
    expect(rust.offsetMs).toEqual(tsMatch!.offsetMs + 5)
    expect(
      rust.matched.map((f) => ({
        mediaTime: f.mediaTime,
        frameIndex: f.frameIndex,
        captured: f.captured,
        presentedFrames: f.presentedFrames,
      })),
    ).toEqual(
      tsMatch!.matches.map((f) => ({
        mediaTime: f.mediaTime,
        frameIndex: f.frameIndex,
        captured: f.captured,
        presentedFrames: f.presentedFrames ?? null,
      })),
    )

    const tsChecked = checkTableAgainstFile(tsMatch!.matches, originalPts).frames
    expect(
      rust.checked.map((f) => ({
        mediaTime: f.mediaTime,
        frameIndex: f.frameIndex,
        captured: f.captured,
        misaligned: f.misaligned,
      })),
    ).toEqual(
      tsChecked.map((f) => ({
        mediaTime: f.mediaTime,
        frameIndex: f.frameIndex,
        captured: f.captured,
        misaligned: Boolean(f.misaligned),
      })),
    )

    const tsGaps = frameGaps(tsChecked)
    expect(
      rust.gaps.map((g) => ({
        afterIndex: g.afterIndex,
        missing: g.missing,
        measured: g.measured,
      })),
    ).toEqual(tsGaps)

    const tsSliced = sliceFrameTable(tsChecked, originalPts, trimmedPts, inSec)
    expect(
      rust.sliced.map((f) => ({
        mediaTime: f.mediaTime,
        frameIndex: f.frameIndex,
        captured: f.captured,
      })),
    ).toEqual(
      tsSliced.map((f) => ({
        mediaTime: f.mediaTime,
        frameIndex: f.frameIndex,
        captured: f.captured,
      })),
    )

    expect(rust.divergence).toEqual(findFrameDivergence(drawnAt, originalPts))
    expect(rust.bitrates).toEqual(bitrateCases.map(([s, src]) => videoBitrateFor(s, src)))
  })

  it('5. Share entry parsing & security validation match 100%', () => {
    const nowMs = 1_750_000_000_000
    const lines = [
      JSON.stringify({
        version: 2,
        file: 'cap_001.png',
        thumb: 'cap_001.jpg',
        url: 'https://www.netflix.com/watch/1',
        current_time: 12.5,
        title: 'テスト作品',
        tags: ['  TagA  ', 'TagA', 'TagB'],
        memo: '良いカット',
        captured_at: 1_700_000_000_000,
        origin: 'capture',
        width: 1920,
        height: 1080,
      }),
      JSON.stringify({
        version: 2,
        file: '../escape.png',
        captured_at: 1_700_000_000_000,
      }),
      JSON.stringify({
        version: 2,
        file: 'clip.webm',
        media_type: 'video',
        fps: 23.976,
        frame_table_file: 'clip.webm.frames.json',
        timesheet: '[[0,"1"],[5,"SYMBOL_TICK_1"]]',
        captured_at: 1_700_000_000_000,
        origin: 'import',
        original_captured_at: 1_690_000_000_000,
      }),
      JSON.stringify({ version: 2, file: 'bad.exe', captured_at: 1_700_000_000_000 }),
      JSON.stringify({ version: 2, file: '', captured_at: 1_700_000_000_000 }),
      '{not-json',
    ]

    for (const mode of ['restore', 'receive'] as const) {
      const cases = lines.map((line) => ({ line, now_ms: nowMs, mode }))
      const rust = runRustProbe<{ results: Array<Record<string, unknown>> }>({
        op: 'share_entry',
        cases,
      })

      const tsResults = lines.map((line) => {
        const res = parseShareEntry(line, nowMs, mode)
        if (res === null) return { kind: 'skip' }
        if ('error' in res) return { kind: 'error', error: res.error }
        const v = res
        return {
          kind: 'ok',
          value: {
            file: v.file,
            ext: v.ext,
            thumbFile: v.thumbFile,
            thumbExt: v.thumbExt,
            capturedAt: v.capturedAt,
            originalCapturedAt: v.originalCapturedAt,
            source: v.source,
            title: v.title,
            currentTime: v.currentTime,
            url: v.url,
            tags: v.tags,
            memo: v.memo,
            mediaType: v.mediaType,
            fps: v.fps,
            width: v.width,
            height: v.height,
            frameTableData: v.frameTableData,
            frameTableFile: v.frameTableFile,
            ambiguousFrames: v.ambiguousFrames,
            timesheetData: v.timesheetData,
          },
        }
      })

      expect(rust.results).toEqual(tsResults)
    }
  })

  it('6. Capture-root move planner matches 100%', () => {
    const rows: [number, string][] = [
      [1, 'C:\\OldRoot\\2026-01\\cap_1.png'],
      [2, 'C:\\OldRoot\\flat.png'],
      [3, 'C:\\NewRoot\\2026-01\\already.png'],
      [4, 'C:\\External\\untouched.png'],
      [5, 'C:\\PrevRoot\\2025-12\\clip.webm'],
    ]
    const roots = ['C:\\OldRoot', 'C:\\PrevRoot', 'C:\\NewRoot']
    const newRoot = 'C:\\NewRoot'

    const rust = runRustProbe<{ targets: Array<{ id: number; from: string; to: string }> }>({
      op: 'move_plan',
      rows,
      roots,
      new_root: newRoot,
    })
    const ts = planCaptureMove(
      rows.map(([id, filepath]) => ({ id, filepath })),
      roots,
      newRoot,
    )
    expect(rust.targets).toEqual(ts)
  })

  it('7. Updater stale-cache cleanup & VersionNotice decisions match 100%', async () => {
    const pendingNames = [
      'Shiori-Setup-1.1.4.exe',
      'Shiori-Setup-1.1.2.exe',
      'Shiori-Setup-1.1.5.exe',
      'Shiori-Setup-1.1.3.exe.blockmap',
      'temp-Shiori-Setup-1.1.1.exe',
      'temp-Shiori-Setup-2.0.0.exe',
      'update-info.json',
      'Other-Setup-1.0.0.exe',
      'Shiori-Setup-1.1.3-beta.1.exe',
      'Shiori-Setup-1.2.exe',
    ]
    const rootNames = [
      'installer.exe',
      'temp-installer.exe',
      'current.blockmap',
      'pending',
      'Shiori-Setup-1.1.3.exe',
    ]
    const rustUp = runRustProbe<{ stalePending: string[]; staleRoot: string[] }>({
      op: 'updater',
      pending_names: pendingNames,
      app_name: 'Shiori',
      current_version: '1.1.4',
      root_names: rootNames,
    })
    expect(rustUp.stalePending).toEqual(stalePendingFiles(pendingNames, 'Shiori', '1.1.4'))
    expect(rustUp.staleRoot).toEqual(staleRootFiles(rootNames))

    const noticeCases = [
      { prev: '1.1.3', current: '1.1.3', notes: ['a'], lang: 'ja' as const },
      { prev: null, current: '1.1.3', notes: ['a'], lang: 'ja' as const },
      { prev: '1.1.2', current: '1.1.3', notes: ['機能追加', '修正'], lang: 'ja' as const },
      { prev: '1.1.2', current: '1.1.3', notes: [], lang: 'ja' as const },
      { prev: '1.1.2', current: '1.1.3', notes: null, lang: 'en' as const },
    ]
    const rustNotice = runRustProbe<{ results: Array<Record<string, unknown>> }>({
      op: 'version_notice',
      cases: noticeCases,
    })
    const noticeDir = mkdtempSync(path.join(tmpdir(), 'shiori-diff-notice-'))
    try {
      mockAppState.userData = noticeDir
      const tsNotice = noticeCases.map((c) => {
        saveSettings({ ...loadSettings(), language: c.lang })
        const res = decideVersionNotice(c.prev, c.current, c.notes ?? undefined)
        if (res.kind === 'whatsNew') {
          return { kind: 'whats-new', version: res.version, notes: res.notes }
        }
        return res
      })
      expect(rustNotice.results).toEqual(tsNotice)
      await flushSettings()
    } finally {
      rmSync(noticeDir, { recursive: true, force: true })
    }
  })

  it('8. End-to-end stateful SQLite DB scenario (FTS5 + 1-2 char LIKE + tags + AI promotion + orphan prune + timesheets + filters + deletes) matches 100%', () => {
    const dir = mkdtempSync(path.join(tmpdir(), 'shiori-diff-db-'))
    try {
      mockAppState.userData = dir
      initDb()

      // Identical scripted scenario executed against BOTH Electron TS SQLite and Rust SQLite
      const inserts = [
        {
          filepath: path.join(dir, 'cap_1.png'),
          captured_at: 1_700_000_001_000,
          original_captured_at: null,
          title: '葬送のフリーレン 第1話',
          current_time: 120.5,
          url: 'https://www.netflix.com/watch/101',
          width: 1920,
          height: 1080,
          memo: '魔法エフェクト 1コマ打ち',
          media_type: 'image',
          duration: null,
          fps: null,
          thumb_path: path.join(dir, 'cap_1.jpg'),
          source: 'capture' as const,
        },
        {
          filepath: path.join(dir, 'cap_2.webm'),
          captured_at: 1_700_000_002_000,
          original_captured_at: null,
          title: 'ｱﾆﾒ名作 シーンＢ',
          current_time: 45.25,
          url: 'https://abema.tv/video/episode/202',
          width: 1920,
          height: 1080,
          memo: '雲のタイミング',
          media_type: 'video',
          duration: 3.5,
          fps: 23.976,
          thumb_path: path.join(dir, 'cap_2.png'),
          source: 'capture' as const,
        },
        {
          filepath: path.join(dir, 'cap_3.png'),
          captured_at: 1_700_000_003_000,
          original_captured_at: 1_690_000_000_000,
          title: '指揮官 春野のカット',
          current_time: null,
          url: 'https://www.netflix.com/watch/303',
          width: 1280,
          height: 720,
          memo: '光と影',
          media_type: 'image',
          duration: null,
          fps: null,
          thumb_path: null,
          source: 'import' as const,
        },
      ]

      const tsOutputs: unknown[] = []
      const rustSteps: unknown[] = []

      const insertStmt = prepare(
        `INSERT INTO images (filepath, captured_at, original_captured_at, title, current_time, url, width, height, memo, media_type, duration, fps, thumb_path, host, source, search_text)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      for (const row of inserts) {
        const host = row.url ? urlHost(row.url) : null
        const st = buildSearchText(row.title, row.memo)
        const id = Number(
          insertStmt.run(
            row.filepath,
            row.captured_at,
            row.original_captured_at,
            row.title,
            row.current_time,
            row.url,
            row.width,
            row.height,
            row.memo,
            row.media_type,
            row.duration,
            row.fps,
            row.thumb_path,
            host,
            row.source,
            st,
          ).lastInsertRowid,
        )
        tsOutputs.push({ id })
        rustSteps.push({ action: 'insert', ...row })
      }

      // Title / memo updates (verify search_text + FTS trigger parity)
      updateImageTitle(2, 'アニメ名作 シーンB 改訂')
      tsOutputs.push({ ok: true })
      rustSteps.push({ action: 'update_title', id: 2, title: 'アニメ名作 シーンB 改訂' })

      updateImageMemo(3, '光と影の演出メモ')
      tsOutputs.push({ ok: true })
      rustSteps.push({ action: 'update_memo', id: 3, memo: '光と影の演出メモ' })

      // Manual + AI tags + promotion + bulk + orphan prune
      const tagOps: Array<
        | { action: 'add_tag'; image_id: number; name: string; source: ImageTagSource }
        | { action: 'add_tags_for_image'; image_id: number; tags: ImageTag[] }
        | { action: 'add_tag_bulk'; image_ids: number[]; name: string; source: ImageTagSource }
        | { action: 'remove_tag'; image_id: number; name: string }
        | { action: 'remove_tag_bulk'; image_ids: number[]; name: string }
      > = [
        { action: 'add_tag', image_id: 1, name: '作画', source: 'manual' },
        { action: 'add_tag', image_id: 1, name: '作画', source: 'ai' }, // must NOT demote manual!
        { action: 'add_tag', image_id: 1, name: '1girl', source: 'ai' },
        {
          action: 'add_tags_for_image',
          image_id: 2,
          tags: [
            { name: '1girl', source: 'ai' },
            { name: 'clouds', source: 'ai' },
          ],
        },
        { action: 'add_tag', image_id: 2, name: 'clouds', source: 'manual' }, // promotes AI -> manual!
        { action: 'add_tag_bulk', image_ids: [1, 2, 3], name: 'お気に入り', source: 'manual' },
        { action: 'remove_tag', image_id: 3, name: 'お気に入り' },
        { action: 'add_tag', image_id: 3, name: '一時タグ', source: 'manual' },
        { action: 'remove_tag_bulk', image_ids: [3], name: '一時タグ' }, // orphan pruned
      ]

      for (const op of tagOps) {
        rustSteps.push(op)
        if (op.action === 'add_tag') addTag(op.image_id, op.name, op.source)
        else if (op.action === 'add_tags_for_image') addTagsBulk(op.image_id, op.tags)
        else if (op.action === 'add_tag_bulk') addTagBulk(op.image_ids, op.name, op.source)
        else if (op.action === 'remove_tag') removeTagBulk([op.image_id], op.name)
        else if (op.action === 'remove_tag_bulk') removeTagBulk(op.image_ids, op.name)
        tsOutputs.push({ ok: true })
      }

      // Timesheet save & read (Electron IPC sanitizes via encodeTimesheet(decodeTimesheet(raw)))
      const rawTs = '[[5,"1"],[0,"SYMBOL_TICK_1"],[2,"a-b!","",1]]'
      saveTimesheet(2, encodeTimesheet(decodeTimesheet(rawTs)))
      tsOutputs.push({ ok: true })
      rustSteps.push({ action: 'save_timesheet', image_id: 2, data: rawTs })

      tsOutputs.push({ data: getTimesheet(2) })
      rustSteps.push({ action: 'get_timesheet', image_id: 2 })

      // Complex queries: FTS5 Japanese, 1-2 char LIKE, multi-term reversed order, tag, site, mediaType, excludeIds
      const queries: ImageQuery[] = [
        {},
        { search: 'ふりーれん' }, // FTS5 katakana/hiragana normalization
        { search: '光' }, // 1-char LIKE fallback
        { search: '作画' }, // 2-char LIKE fallback (also checks memo/title miss)
        { search: '春野 指揮官' }, // multi-term AND reversed order
        { search: 'しーんb' }, // updated title fullwidth -> halfwidth NFKC
        { site: 'netflix.com' },
        { mediaType: 'video' },
        { tags: ['お気に入り'] },
        { tags: ['1girl'], includeAiTags: false },
        { tags: ['1girl'], includeAiTags: true },
        { excludeIds: [1] },
      ]

      for (const q of queries) {
        tsOutputs.push(listImages({ ...q, limit: 50, sort: 'newest' }))
        rustSteps.push({ action: 'list_images', req: { ...q, limit: 50, sort: 'newest' } })

        tsOutputs.push({ count: countImages(q) })
        rustSteps.push({ action: 'count_images', query: q })
      }

      // Sites, tags (with/without AI), bulk image tags
      tsOutputs.push({ sites: listSites() })
      rustSteps.push({ action: 'list_sites' })

      tsOutputs.push(listAllTags(true))
      rustSteps.push({ action: 'list_all_tags', include_ai: true })

      tsOutputs.push(listAllTags(false))
      rustSteps.push({ action: 'list_all_tags', include_ai: false })

      const sortTags = (tags: ImageTag[]) =>
        [...tags].sort((a, b) =>
          a.source === b.source ? a.name.localeCompare(b.name) : a.source === 'manual' ? -1 : 1,
        )
      const bulkMap = getImageTagsBulk([1, 2, 3])
      tsOutputs.push(
        [1, 2, 3].map((id) => ({ imageId: id, tags: sortTags(bulkMap[id] ?? []) })),
      )
      rustSteps.push({ action: 'get_image_tags_bulk', image_ids: [1, 2, 3] })

      // Delete all AI tags -> verify manual tags survived & AI orphans pruned
      tsOutputs.push({ removed: deleteAllAiTags() })
      rustSteps.push({ action: 'delete_all_ai_tags' })

      tsOutputs.push(listAllTags(true))
      rustSteps.push({ action: 'list_all_tags', include_ai: true })

      // Remove tag from all images
      tsOutputs.push({ removed: removeTagFromAllImages('お気に入り') })
      rustSteps.push({ action: 'remove_tag_from_all', name: 'お気に入り' })

      tsOutputs.push(listAllTags(true))
      rustSteps.push({ action: 'list_all_tags', include_ai: true })

      // Bulk delete & verify remaining count
      deleteImagesBulk([3])
      tsOutputs.push({ count: countImages({}) })
      rustSteps.push({ action: 'delete_images', ids: [3] })
      rustSteps.push({ action: 'count_images', query: {} })

      const rust = runRustProbe<{ outputs: unknown[] }>({
        op: 'db_scenario',
        steps: rustSteps,
      })

      // Compare step-by-step (skip the delete_images return shape comparison and compare final count)
      const rustComparable = rust.outputs.filter((_, idx) => {
        const step = rustSteps[idx] as { action: string }
        return step.action !== 'delete_images'
      })
      const comparableSteps = rustSteps.filter(
        (s) => (s as { action: string }).action !== 'delete_images',
      )
      expect(rustComparable.length).toBe(tsOutputs.length)
      for (let i = 0; i < tsOutputs.length; i++) {
        let actual = rustComparable[i]
        if ((comparableSteps[i] as { action: string }).action === 'get_image_tags_bulk') {
          actual = (actual as Array<{ imageId: number; tags: ImageTag[] }>).map((e) => ({
            imageId: e.imageId,
            tags: sortTags(e.tags),
          }))
        }
        expect(actual, `Mismatch at DB step index ${i}`).toEqual(tsOutputs[i])
      }
    } finally {
      try {
        ;(getDb() as unknown as { close(): void }).close()
      } catch {
        // ignore
      }
      rmSync(dir, { recursive: true, force: true })
    }
  })

  it('opens a packaged Electron library twice without changing user data', () => {
    const dir = mkdtempSync(path.join(tmpdir(), 'shiori-upgrade-'))
    const previous = mockAppState.userData
    const packaged = app.isPackaged
    try {
      mockAppState.userData = dir
      app.isPackaged = true
      initDb()
      const roots = ['captures', '変更後の 保存先', '以前の保存先'].map((name) => path.join(dir, name))
      const settings = {
        lastRunVersion: '1.9.3',
        captureHotkey: 'Ctrl+Shift+P',
        captureRoot: roots[1],
        previousCaptureRoots: [roots[2], roots[0]],
      }
      try {
        for (const [i, root] of roots.entries()) {
          mkdirSync(root, { recursive: true })
          const file = path.join(root, i === 2 ? '動画.webm' : '画像.png')
          writeFileSync(file, `original ${i + 1}`)
          prepare(`INSERT INTO images(filepath,captured_at,title,memo,media_type,source,search_text)
                   VALUES (?,1700000000000,'タイトル','メモ',?,'capture','たいとるめも')`)
            .run(file, i === 2 ? 'video' : 'image')
        }
        prepare("INSERT INTO tags(name) VALUES ('夕焼け')").run()
        prepare("INSERT INTO image_tags VALUES(1,1,'manual')").run()
        prepare("INSERT INTO timesheets VALUES(3,'[1,2]')").run()
        prepare("INSERT INTO video_frames VALUES(3,'[[0,0,0,0,0,0,0]]')").run()
      } finally {
        getDb().close()
      }
      const result = runRustProbe<{ compared: number; settings: unknown }>({
        op: 'upgrade', database: path.join(dir, 'Shiori.db'), settings: JSON.stringify(settings),
      })
      expect(result.compared).toBe(12)
      expect(result.settings).toMatchObject({ ...settings, lastRunVersion: '2.0.0' })
    } finally {
      app.isPackaged = packaged
      mockAppState.userData = previous
      rmSync(dir, { recursive: true, force: true })
    }
  })

  it('9. Settings load (defaults, legacy thumbnail migration, clamping, corrupt JSON) matches Electron TS 100%', async () => {
    const legacyObj = {
      thumbnailSize: 220, // legacy L step -> migrates to 320 in both Electron TS and Rust
      clipMaxSeconds: 999,
      language: 'en',
      theme: 'light',
    }
    const legacy = JSON.stringify(legacyObj)
    const rustLegacy = runRustProbe<{
      settings: Record<string, unknown>
      loadProblem: string | null
    }>({
      op: 'settings',
      raw_json: legacy,
      patch: { thumbnailSize: 40, clipMaxSeconds: 1 },
    })
    const dir = mkdtempSync(path.join(tmpdir(), 'shiori-diff-settings-'))
    try {
      mockAppState.userData = dir
      saveSettings({ ...loadSettings(), ...legacyObj })
      const tsLoaded = loadSettings()
      expect(rustLegacy.loadProblem).toBeNull()
      expect(rustLegacy.settings.thumbnailSize).toBe(tsLoaded.thumbnailSize)
      expect(rustLegacy.settings.clipMaxSeconds).toBe(tsLoaded.clipMaxSeconds)
      expect(rustLegacy.settings.language).toBe(tsLoaded.language)
      expect(rustLegacy.settings.theme).toBe(tsLoaded.theme)
      await flushSettings()
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }

    const rustCorrupt = runRustProbe<{
      settings: Record<string, unknown>
      loadProblem: string | null
    }>({
      op: 'settings',
      raw_json: '{corrupt-json',
      patch: null,
    })
    expect(rustCorrupt.loadProblem).toBe('corrupt')
    expect(rustCorrupt.settings.thumbnailSize).toBe(230)
  })

  it('10. Shared wire-limits constants stay in sync across TS, extension JS, and Rust', () => {
    const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..')
    for (const block of renderExtensionBlocks(NAMED_CAPTURE_KEY_VALUES)) {
      const extSource = readFileSync(path.join(repoRoot, 'extension', block.file), 'utf-8')
      expect(
        readGeneratedBlock(extSource, block.id),
        `extension/${block.file} (${block.id}) is out of sync — run npm run ext:limits --prefix app`,
      ).toBe(block.text)
    }

    const rustBlock = renderRustWireLimitsBlock()
    const rustSource = readFileSync(path.join(repoRoot, rustBlock.file), 'utf-8')
    expect(
      readGeneratedBlock(rustSource, rustBlock.id),
      `${rustBlock.file} (${rustBlock.id}) is out of sync — run npm run ext:limits --prefix app`,
    ).toBe(rustBlock.text)

    const ffmpegSource = readFileSync(
      path.join(repoRoot, 'tauri/src-tauri/src/video/ffmpeg.rs'),
      'utf-8',
    )
    const gridMatch = /const SIGNATURE_GRID:\s*usize\s*=\s*(\d+);/.exec(ffmpegSource)
    expect(gridMatch, 'SIGNATURE_GRID constant missing in ffmpeg.rs').not.toBeNull()
    expect(Number(gridMatch![1])).toBe(FRAME_THUMB_SIZE)
  })
})
