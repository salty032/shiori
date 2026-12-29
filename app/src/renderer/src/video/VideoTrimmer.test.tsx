// @vitest-environment jsdom
import { act, cleanup, fireEvent, render } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ClipFrames } from '../../../shared/api.video'
import type { ImageRow } from '../types'
import { frameSeekSec } from './frameStep'
import VideoTrimmer from './VideoTrimmer'

vi.mock('../i18n', () => ({
  useT: () => ({
    t: (key: string, params?: Record<string, string>) =>
      params ? `${key}(${Object.entries(params).map(([k, v]) => `${k}=${v}`).join(',')})` : key,
    tp: (key: string) => key,
    locale: 'ja-JP',
  }),
}))

const f = (n: number): number => n / 24

function makeImage(over: Partial<ImageRow> = {}): ImageRow {
  return {
    id: 1,
    filepath: 'C:\\captures\\clip.mp4',
    captured_at: 1_750_000_000_000,
    title: 'clip',
    current_time: 10,
    url: 'https://example.com',
    memo: null,
    media_type: 'video',
    duration: f(20),
    fps: 24,
    width: 1920,
    height: 1080,
    thumb_path: null,
    source: 'capture',
    ...over,
  }
}

interface VideoHarness {
  video: HTMLVideoElement
  setPaused: (paused: boolean) => void
  setSeeking: (seeking: boolean) => void
  setEnded: (ended: boolean) => void
  setDuration: (d: number) => void
  emitFrame: (mediaTime: number) => void
  pendingFrameCallbacks: () => number
  pauseSpy: ReturnType<typeof vi.fn>
  playSpy: ReturnType<typeof vi.fn>
}

function attachVideoHarness(video: HTMLVideoElement, initialDuration = f(20)): VideoHarness {
  let paused = true
  let seeking = false
  let ended = false
  let duration = initialDuration
  let nextHandle = 1
  const callbacks = new Map<number, VideoFrameRequestCallback>()

  Object.defineProperty(video, 'paused', { configurable: true, get: () => paused })
  Object.defineProperty(video, 'seeking', { configurable: true, get: () => seeking })
  Object.defineProperty(video, 'ended', { configurable: true, get: () => ended })
  Object.defineProperty(video, 'duration', { configurable: true, get: () => duration })
  Object.defineProperty(video, 'readyState', { configurable: true, get: () => 4 })

  const pauseSpy = vi.fn(() => {
    if (!paused) {
      paused = true
      fireEvent.pause(video)
    }
  })
  const playSpy = vi.fn(() => {
    paused = false
    ended = false
    fireEvent.play(video)
    return Promise.resolve()
  })

  video.pause = pauseSpy as unknown as () => void
  video.play = playSpy as unknown as () => Promise<void>

  video.requestVideoFrameCallback = (cb: VideoFrameRequestCallback): number => {
    const h = nextHandle++
    callbacks.set(h, cb)
    return h
  }
  video.cancelVideoFrameCallback = (handle: number): void => {
    callbacks.delete(handle)
  }

  return {
    video,
    setPaused: (v) => { paused = v },
    setSeeking: (v) => { seeking = v },
    setEnded: (v) => { ended = v },
    setDuration: (d) => { duration = d },
    emitFrame: (mediaTime: number) => {
      const entries = [...callbacks.entries()]
      callbacks.clear()
      const meta = { mediaTime } as VideoFrameCallbackMetadata
      for (const [, cb] of entries) cb(0, meta)
    },
    pendingFrameCallbacks: () => callbacks.size,
    pauseSpy,
    playSpy,
  }
}

function fmt(sec: number): string {
  const m = Math.floor(sec / 60)
  const s = (sec % 60).toFixed(2).padStart(5, '0')
  return `${m}:${s}`
}

function boundaryTimeText(container: HTMLElement, label: 'IN' | 'OUT'): string {
  return [...container.querySelectorAll('span')]
    .filter((el) => el.textContent === label)
    .map((el) => el.nextElementSibling?.textContent ?? '')
    .find((text) => /^\d+:\d{2}\.\d{2}$/.test(text)) ?? ''
}

function playheadTimeText(container: HTMLElement): string {
  const span = [...container.querySelectorAll('span')].find((el) => /^\d+:\d{2}\.\d{2} \/ \d+:\d{2}\.\d{2}$/.test(el.textContent ?? ''))
  return span?.textContent ?? ''
}

async function mountTrimmer(frames: ClipFrames, imageOver: Partial<ImageRow> = {}) {
  const getClipFrames = vi.fn().mockResolvedValue(frames)
  const getTimelineStrip = vi.fn().mockResolvedValue(null)
  const trimVideo = vi.fn().mockResolvedValue({ ok: true })
  const onTrimProgress = vi.fn(() => () => {})
  vi.stubGlobal('api', { getClipFrames, getTimelineStrip, trimVideo, onTrimProgress })

  const ui = render(<VideoTrimmer image={makeImage(imageOver)} onClose={vi.fn()} onTrimmed={vi.fn()} />)
  const video = ui.container.querySelector('video')!
  const harness = attachVideoHarness(video, imageOver.duration ?? f(20))

  await act(async () => { await Promise.resolve() })
  return { ui, harness, trimVideo }
}

describe('VideoTrimmer コマ精度と停止時の絵・IN/OUT 一致', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  afterEach(() => {
    cleanup()
    vi.unstubAllGlobals()
  })

  it('開いた直後に先頭コマの絵へ寄せ、後から届く loadedmetadata の余白尺で dur を上書きしない', async () => {
    // 先頭が 0 秒ではない表（pts[0] = f(2), 末尾 = f(10)）
    const pts = [f(2), f(3), f(4), f(5), f(6), f(7), f(8), f(9), f(10)]
    const dur = pts.map(() => f(1))
    const { ui, harness } = await mountTrimmer(
      { pts, dur, sourceBased: true, quality: pts.map(() => 0), gaps: [] },
      { duration: f(18), fps: 24 }
    )

    // 表読み込み直後に先頭コマ（idx=0）の中央へシークし、表示時刻も pts[0] になる
    const expectedFirst = frameSeekSec({ pts, dur }, 0, f(1), f(11))
    expect(harness.video.currentTime).toBeCloseTo(expectedFirst, 5)
    expect(playheadTimeText(ui.container)).toBe(`${fmt(pts[0])} / ${fmt(f(11))}`)

    // 遅れてコンテナの余白付き duration で loadedmetadata が届いても dur は f(11) のまま
    act(() => {
      harness.setDuration(f(18))
      fireEvent.loadedMetadata(harness.video)
    })
    expect(playheadTimeText(ui.container)).toBe(`${fmt(pts[0])} / ${fmt(f(11))}`)
  })

  it('コマ送り後の seeked/rVFC がわずかに異なる mediaTime を返しても撮り逃し行が崩れない', async () => {
    // 行 2 と行 3 が同じ時刻 f(2)（撮り逃しの並び）
    const pts = [f(0), f(1), f(2), f(2), f(3), f(4), f(5)]
    const dur = pts.map(() => f(1))
    const { ui, harness } = await mountTrimmer(
      { pts, dur, sourceBased: true, quality: [0, 0, 0, 1, 0, 0, 0], gaps: [] },
      { duration: f(6), fps: 24 }
    )

    // 0 -> 1 -> 2（撮り逃し並びの先頭）へコマ送り
    act(() => { fireEvent.keyDown(document, { key: '.', code: 'Period' }) })
    act(() => { fireEvent.keyDown(document, { key: '.', code: 'Period' }) })
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 2, f(1), f(6)), 5)

    // 自分のシーク完了後に rVFC が FRAME_EPS(0.5ms) を超える丸め差を返しても、行 2 のまま保持される
    act(() => {
      fireEvent.seeked(harness.video)
      harness.emitFrame(f(2) + 0.002)
    })

    // もう 1 回 `.` を押すと行 3（同じ f(2)）に留まり、行 4 (f(3)) へ飛び越さない
    act(() => { fireEvent.keyDown(document, { key: '.', code: 'Period' }) })
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 3, f(1), f(6)), 5)
    expect(boundaryTimeText(ui.container, 'IN')).toBe(fmt(f(0)))

    // さらにもう 1 回 `.` で行 4 (f(3)) へ進む
    act(() => { fireEvent.keyDown(document, { key: '.', code: 'Period' }) })
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 4, f(1), f(6)), 5)
  })

  it('再生中のタイムラインクリックとマーカードラッグで動画を一時停止し、絵と指定位置を一致させる', async () => {
    const pts = [f(0), f(1), f(2), f(3), f(4), f(5), f(6), f(7), f(8), f(9)]
    const dur = pts.map(() => f(1))
    const { ui, harness } = await mountTrimmer(
      { pts, dur, sourceBased: true, quality: pts.map(() => 0), gaps: [] },
      { duration: f(10), fps: 24 }
    )

    const timeline = ui.container.querySelector('[title="trim.seekHint"]') as HTMLDivElement
    vi.spyOn(timeline, 'getBoundingClientRect').mockReturnValue({
      left: 0, top: 0, width: 1000, height: 52, right: 1000, bottom: 52, x: 0, y: 0, toJSON: () => ({}),
    })

    // 再生開始 -> タイムライン中央 (ratio = 0.5 -> f(5)) をクリック
    act(() => { fireEvent.keyDown(document, { key: ' ', code: 'Space' }) })
    expect(harness.video.paused).toBe(false)

    act(() => { fireEvent.click(timeline, { clientX: 500 }) })
    expect(harness.video.paused).toBe(true)
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 5, f(1), f(10)), 5)

    // そのまま I を押すとクリックした行 5 (f(5)) が IN になる
    act(() => { fireEvent.keyDown(document, { key: 'i' }) })
    expect(boundaryTimeText(ui.container, 'IN')).toBe(fmt(f(5)))

    // 再び再生 -> OUT マーカーをドラッグして ratio = 0.8 (f(8)) で離す
    act(() => { fireEvent.keyDown(document, { key: ' ', code: 'Space' }) })
    expect(harness.video.paused).toBe(false)

    const handles = timeline.querySelectorAll('div[style*="ew-resize"]')
    const outHandle = handles[1] as HTMLDivElement
    act(() => {
      fireEvent.mouseDown(outHandle, { clientX: 900 })
      fireEvent.mouseMove(window, { clientX: 800 })
      fireEvent.mouseUp(window)
    })
    expect(harness.video.paused).toBe(true)
    expect(boundaryTimeText(ui.container, 'OUT')).toBe(fmt(f(8)))
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 8, f(1), f(10)), 5)
  })

  it('抜け区間で秒差が 1 コマを超えても行差 1 以内なら映っていた行を保ち、2 行以上離れれば再生位置から引き直す', async () => {
    // 行 2 = f(2) の後ろに 3 コマ抜けがあり、行 3 = f(6)（間隔 4 コマ = 166.7ms > step）
    const pts = [f(0), f(1), f(2), f(6), f(7), f(8)]
    const dur = [f(1), f(1), f(1), f(1), f(1), f(1)]
    const { ui, harness } = await mountTrimmer(
      { pts, dur, sourceBased: true, quality: pts.map(() => 0), gaps: [{ afterIndex: 2, missing: 3, measured: true, animeMissing: 3 }] },
      { duration: f(9), fps: 24 }
    )

    // rVFC が行 2 (f(2)) を描いた後、currentTime が行 3 (f(6.1)) に入った直後に停止（秒差 4.1 コマ >> step、行差 1）
    act(() => { fireEvent.keyDown(document, { key: ' ', code: 'Space' }) })
    act(() => {
      harness.emitFrame(f(2))
      harness.video.currentTime = f(6.1)
    })
    act(() => { fireEvent.keyDown(document, { key: ' ', code: 'Space' }) })

    // 行差 1 以内なので映っていた行 2 (f(2)) の絵へ揃い、直後の I も行 2 になる
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 2, f(1), f(9)), 5)
    act(() => { fireEvent.keyDown(document, { key: 'i' }) })
    expect(boundaryTimeText(ui.container, 'IN')).toBe(fmt(f(2)))

    // rVFC が行 2 のまま途切れ、currentTime が 2 行以上先（行 5 = f(8)）まで進んでから停止した場合は再生位置から引き直す
    act(() => { fireEvent.keyDown(document, { key: ' ', code: 'Space' }) })
    act(() => {
      harness.emitFrame(f(2))
      harness.video.currentTime = f(8.1)
    })
    act(() => { fireEvent.keyDown(document, { key: ' ', code: 'Space' }) })
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 5, f(1), f(9)), 5)
  })

  it('IN/OUT が指定可能範囲に補正された場合、実際に設定されたコマの絵と再生ヘッドへ移動する（表あり）', async () => {
    const pts = [f(0), f(1), f(2), f(3), f(4), f(5), f(6), f(7), f(8), f(9)]
    const dur = pts.map(() => f(1))
    const { ui, harness } = await mountTrimmer(
      { pts, dur, sourceBased: true, quality: pts.map(() => 0), gaps: [] },
      { duration: f(10), fps: 24 }
    )

    // OUT を 5 行目 (f(5)) に設定（9 -> 8 -> 7 -> 6 -> 5）
    const outMinus = [...ui.container.querySelectorAll('button')].filter((b) => b.textContent === '−1f')[1]
    for (let k = 0; k < 4; k++) act(() => { fireEvent.click(outMinus) })
    expect(boundaryTimeText(ui.container, 'OUT')).toBe(fmt(f(5)))

    // 再生ヘッドを OUT より後ろの 7 行目 (f(7)) へ進めてから I（「開始にする」）を押す
    act(() => { fireEvent.keyDown(document, { key: '.', code: 'Period' }) })
    act(() => { fireEvent.keyDown(document, { key: '.', code: 'Period' }) })
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 7, f(1), f(10)), 5)

    act(() => { fireEvent.keyDown(document, { key: 'i' }) })
    // IN は outIdx - 1 = 4 行目 (f(4)) へ補正され、見えている絵と再生ヘッドも 4 行目へ一致する
    expect(boundaryTimeText(ui.container, 'IN')).toBe(fmt(f(4)))
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 4, f(1), f(10)), 5)
    expect(playheadTimeText(ui.container)).toBe(`${fmt(f(4))} / ${fmt(f(10))}`)

    // 次に再生ヘッドを IN より手前の 2 行目 (f(2)) へ戻してから O（「終了にする」）を押す
    act(() => { fireEvent.keyDown(document, { key: ',', code: 'Comma' }) })
    act(() => { fireEvent.keyDown(document, { key: ',', code: 'Comma' }) })
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 2, f(1), f(10)), 5)

    act(() => { fireEvent.keyDown(document, { key: 'o' }) })
    // OUT は inIdx + 1 = 5 行目 (f(5)) へ補正され、見えている絵と再生ヘッドも 5 行目へ一致する
    expect(boundaryTimeText(ui.container, 'OUT')).toBe(fmt(f(5)))
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 5, f(1), f(10)), 5)
    expect(playheadTimeText(ui.container)).toBe(`${fmt(f(5))} / ${fmt(f(10))}`)

    // 再生中に OUT (5 行目) 以降にいるタイミングで I を押しても、停止して補正先 (4 行目) の絵を表示する
    act(() => { fireEvent.keyDown(document, { key: ' ', code: 'Space' }) })
    act(() => {
      harness.video.currentTime = f(5)
      harness.emitFrame(f(5))
    })
    act(() => { fireEvent.keyDown(document, { key: 'i' }) })
    expect(harness.video.paused).toBe(true)
    expect(boundaryTimeText(ui.container, 'IN')).toBe(fmt(f(4)))
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 4, f(1), f(10)), 5)
  })

  it('表が無いフォールバック時でも、範囲補正された IN/OUT の位置へ絵と再生ヘッドが一致する', async () => {
    const { ui, harness } = await mountTrimmer(
      { pts: [], sourceBased: false, quality: [], gaps: [] },
      { duration: 1.0, fps: 24 }
    )

    // OUT を 0.40s にセット
    harness.video.currentTime = 0.4
    act(() => { fireEvent.keyDown(document, { key: 'o' }) })
    expect(boundaryTimeText(ui.container, 'OUT')).toBe(fmt(0.4))

    // 0.80s（OUT より後ろ）で I を押すと outSec - step へ補正され、絵と再生ヘッドもそこへ移る
    harness.video.currentTime = 0.8
    act(() => { fireEvent.keyDown(document, { key: 'i' }) })
    const expectedIn = 0.4 - 1 / 24
    expect(boundaryTimeText(ui.container, 'IN')).toBe(fmt(expectedIn))
    expect(harness.video.currentTime).toBeCloseTo(expectedIn, 5)
    expect(playheadTimeText(ui.container)).toBe(`${fmt(expectedIn)} / ${fmt(1.0)}`)
  })

  it('冒頭が停止中なら先頭から開き、OUT だけ動かしても冒頭の停止時間を残す', async () => {
    const pts = [6.415, 6.457, 6.499, 6.541]
    const { ui, harness, trimVideo } = await mountTrimmer({
      filePtsRange: [0, 6.541], pts, dur: pts.map(() => f(1)), sourceBased: true, quality: pts.map(() => 0)
    }, { duration: 6.58 })
    fireEvent.loadedData(harness.video)
    expect(harness.video.currentTime).toBe(0)
    fireEvent.timeUpdate(harness.video)
    expect(playheadTimeText(ui.container)).toMatch(/^0:00\.00/)
    fireEvent.click(ui.getAllByText('+1f')[0])
    expect(boundaryTimeText(ui.container, 'IN')).toBe(fmt(pts[0]))
    fireEvent.click(ui.getAllByText('−1f')[0])
    expect(boundaryTimeText(ui.container, 'IN')).toBe(fmt(0))
    expect(harness.video.currentTime).toBe(0)
    // 停止区間から一歩進むと最初の実測行に着く。
    fireEvent.keyDown(document, { key: '.', code: 'Period' })
    expect(harness.video.currentTime).toBeCloseTo(pts[0] + f(1) / 2, 5)
    fireEvent.keyDown(document, { key: '.', code: 'Period' })
    fireEvent.keyDown(document, { key: 'o' })
    await act(async () => { fireEvent.click(ui.getByText('trim.save')) })
    expect(trimVideo).toHaveBeenCalledWith(1, 0, pts[2], false, false)
  })

  it('IN だけ動かしても末尾の停止を保持する録画フレームを含めて保存する', async () => {
    const pts = [0, 0.042, 6.983]
    const { ui, trimVideo } = await mountTrimmer({
      filePtsRange: [0, 10], pts, dur: [0.042, 0.042, 3.017], sourceBased: true, quality: [0, 0, 0]
    }, { duration: 10 })
    fireEvent.keyDown(document, { key: '.', code: 'Period' })
    fireEvent.keyDown(document, { key: 'i' })
    await act(async () => { fireEvent.click(ui.getByText('trim.save')) })
    expect(trimVideo).toHaveBeenCalledWith(1, pts[1], 10.001, false, false)
  })

  it('保存は IN の頭から OUT を含む範囲。音声を外してもプレビューは消音しない', async () => {
    const pts = Array.from({ length: 10 }, (_, i) => f(i))
    const { ui, harness, trimVideo } = await mountTrimmer({
      pts, dur: pts.map(() => f(1)), sourceBased: true, quality: pts.map(() => 0), gaps: []
    })
    const next = (): void => { fireEvent.keyDown(document, { key: '.', code: 'Period' }) }
    next()
    fireEvent.keyDown(document, { key: 'i' })
    for (let i = 0; i < 4; i++) next()
    fireEvent.keyDown(document, { key: 'o' })
    fireEvent.click(ui.getByTitle('trim.audioOnTitle'))
    expect(harness.video.muted).toBe(false)
    await act(async () => { fireEvent.click(ui.getByText('trim.save')) })
    expect(trimVideo).toHaveBeenCalledWith(1, pts[1], pts[6], true, false)
  })

  it('1 コマだけの動画で OUT を進めても表の外を指さない', async () => {
    const { ui, harness } = await mountTrimmer({
      pts: [0], dur: [f(1)], sourceBased: true, quality: [0], gaps: []
    })
    fireEvent.click(ui.getAllByText('+1f')[1])
    expect(boundaryTimeText(ui.container, 'OUT')).toBe(fmt(0))
    expect(harness.video.currentTime).toBeCloseTo(f(0.5), 5)
  })

  it('ended 到達時にループしない場合（短すぎる範囲など）は末尾コマの絵へ揃え、playing も止まる', async () => {
    // 2 コマ（0.083s < MIN_TRIM_SECONDS=0.1s）で canTrim=false の状態
    const pts = [f(0), f(1)]
    const dur = [f(1), f(1)]
    const { harness } = await mountTrimmer(
      { pts, dur, sourceBased: true, quality: [0, 0], gaps: [] },
      { duration: f(4), fps: 24 }
    )
    act(() => {
      harness.setPaused(false)
      fireEvent.play(harness.video)
    })
    act(() => {
      harness.video.currentTime = f(4)
      harness.setPaused(true)
      harness.setEnded(true)
      fireEvent.ended(harness.video)
    })
    expect(harness.video.currentTime).toBeCloseTo(frameSeekSec({ pts, dur }, 1, f(1), f(2)), 5)
  })
})
