// @vitest-environment jsdom
import { cleanup, renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { ClipFrames } from '../../../shared/api.video'
import { useFramePosition } from './useFramePosition'

// 再生を止めたときに、どのコマに居ることにするか。寄せる絵はここで決めた行で決まる。
// 実際の画面で番号と絵が揃うかは scripts/verify-renderer.cjs で見る。

afterEach(cleanup)

async function setup(over: Partial<ClipFrames> = {}) {
  // 表は偶数枚目だけを使う（24fps の 0,2,4,… 枚目）。
  const pts = over.pts ?? Array.from({ length: 12 }, (_, k) => (2 * k) / 24)
  const frames: ClipFrames = { pts, dur: pts.map(() => 1 / 24), sourceBased: true, quality: pts.map(() => 0), gaps: [], ...over }
  vi.stubGlobal('api', { getClipFrames: async () => frames })
  const video = document.createElement('video')
  const { result } = renderHook(() => useFramePosition({
    videoRef: { current: video }, id: 1, preloadFrameTable: true, stepSec: 1 / 24, clipSource: 'capture', clipFps: 24,
    onFramesReady: undefined, onFrameIndex: undefined, onManualStep: () => {},
  }))
  await vi.waitFor(() => expect(result.current.framesRef.current).not.toBeNull())
  return { video, position: result.current }
}

describe('playbackStopped', () => {
  it('映った知らせが途切れて古いままの位置は、再生位置から引き直す', async () => {
    const { video, position } = await setup()
    position.followPlayback(6 / 24)          // 最後に知らせが来たのは 6 枚目（4 行目）
    video.currentTime = 19.3 / 24            // 実際は 19 枚目まで流れていた
    position.playbackStopped()
    expect(position.currentFrameIdx()).toBe(9)
    expect(video.currentTime).toBeCloseTo(19.3 / 24, 6)
    position.stopHere()
    expect(video.currentTime).toBeCloseTo(18.5 / 24, 6)
  })

  it('絵が再生位置より先に映っただけなら、映った方のコマに居る', async () => {
    const { video, position } = await setup()
    position.followPlayback(8 / 24)
    video.currentTime = 7.96 / 24
    position.playbackStopped()
    expect(position.currentFrameIdx()).toBe(4)
  })
})

function playing(video: HTMLVideoElement): void {
  let paused = false
  Object.defineProperty(video, 'paused', { get: () => paused })
  video.pause = () => { paused = true }
}

// タイムシートへ打つ直前に止める口。返した行と、その後に画面へ出る行が食い違うと、別のコマに記入が入る。
describe('stopHere', () => {
  it('末尾の停止中は録画時刻を保ち、記入時だけコマ表の絵に合わせる', async () => {
    const { video, position } = await setup({ pts: [0, 6.983], dur: [0.04, 3.017] })
    video.currentTime = 9.9
    position.playbackStopped()
    expect(video.currentTime).toBe(9.9)
    expect(position.stopHere()).toEqual({ idx: 1, gap: 0 })
    expect(video.currentTime).toBeCloseTo(8.4915, 6)
  })

  it('冒頭をシークした後は同じ行を選んでも表の絵に移る', async () => {
    const { video, position } = await setup({ pts: [6.415, 6.469], dur: [0.054, 0.04] })
    position.goToFrame(0)
    position.syncFrameIdx()
    video.currentTime = 3
    position.syncFrameIdx()
    expect(video.currentTime).toBe(3)
    position.goToFrame(0)
    expect(video.currentTime).toBeCloseTo(6.442, 6)
  })

  it('再生を止め、映っていたコマを返す', async () => {
    const { video, position } = await setup()
    playing(video)
    position.followPlayback(8 / 24)
    video.currentTime = 8.4 / 24
    expect(position.stopHere()).toEqual({ idx: 4, gap: 0 })
    expect(video.paused).toBe(true)
  })

  it('止めた後に遅れて届いた知らせで、返したコマから動かない', async () => {
    const { video, position } = await setup()
    playing(video)
    position.followPlayback(8 / 24)
    video.currentTime = 8.4 / 24
    position.stopHere()
    position.followPlayback(10 / 24)
    video.currentTime = 13 / 24
    position.playbackStopped()
    expect(position.currentFrameIdx()).toBe(4)
    position.forgetPosition()                // もう一度流せば、また追いかける
    position.followPlayback(12 / 24)
    expect(position.currentFrameIdx()).toBe(6)
  })
})

// 撮り逃しの行は手前のコマと同じ時刻。時刻から決めると、絵のあるコマで止めても撮り逃しに居ることになり、打った番号が捨てられる。
describe('撮り逃しと抜けのある録画', () => {
  // 0〜4、撮り逃し 2 行（4 と同じ絵・同じ時刻）、7、抜け 3 コマ、11、12
  const holes = {
    pts: [0, 1, 2, 3, 4, 4, 4, 7, 11, 12].map((f) => f / 24),
    quality: [0, 0, 0, 0, 0, 1, 1, 0, 0, 0] as ClipFrames['quality'],
    gaps: [{ afterIndex: 7, missing: 3, measured: true, animeMissing: 3 }],
  }

  it('絵のあるコマで止めたら、同じ時刻の撮り逃しではなく、そのコマに居る', async () => {
    const { video, position } = await setup(holes)
    playing(video)
    position.followPlayback(4 / 24)
    video.currentTime = 4.3 / 24
    expect(position.stopHere()).toEqual({ idx: 4, gap: 0 })
  })

  it('抜けの途中の絵で止めたら抜けの中に居る（手前のコマにしない）。絵は手前のコマに寄せる', async () => {
    const { video, position } = await setup(holes)
    playing(video)
    position.followPlayback(9 / 24)
    video.currentTime = 9.4 / 24
    expect(position.stopHere()).toEqual({ idx: 7, gap: 2 })
    expect(video.currentTime).toBeCloseTo(7.5 / 24, 6)
    position.syncFrameIdx()                   // 寄せたシークが着いても、抜けの中のまま
    expect(position.stopHere()).toEqual({ idx: 7, gap: 2 })
    position.moveFrames(1)
    expect(position.stopHere()).toEqual({ idx: 7, gap: 3 })
  })

  it('コマ送りで選んだ撮り逃しのコマは、時刻が同じでも手前へ戻さない', async () => {
    const { video, position } = await setup(holes)
    position.goToFrame(4)
    position.syncFrameIdx()
    position.moveFrames(1)
    position.syncFrameIdx()
    position.refreshFrameReadout()
    expect(position.stopHere()).toEqual({ idx: 5, gap: 0 })
    position.moveFrames(1)
    expect(position.stopHere()).toEqual({ idx: 6, gap: 0 })
    position.moveFrames(-2)
    expect(position.stopHere()).toEqual({ idx: 4, gap: 0 })
    expect(video.currentTime).toBeCloseTo(4.5 / 24, 6)
  })

  it('再生中にコマ送りしたとき、後から届く停止と絵の知らせで、選んだコマから動かない', async () => {
    for (const steps of [1, 2]) {
      const { video, position } = await setup(holes)
      playing(video)
      position.followPlayback(4 / 24)
      video.currentTime = 4.3 / 24
      for (let i = 0; i < steps; i++) position.moveFrames(1)
      position.followPlayback(7 / 24)
      position.playbackStopped()
      expect(position.stopHere()).toEqual({ idx: 4 + steps, gap: 0 })
      cleanup()
    }
  })

  it('終了時に表示通知が途切れても、遅れて届いても、末尾の番号を保つ', async () => {
    const { video, position } = await setup({ pts: [0, 1, 2, 2].map((f) => f / 24), quality: [0, 0, 0, 1] })
    position.followPlayback(1 / 24)
    video.currentTime = 3 / 24
    Object.defineProperty(video, 'ended', { value: true })
    position.playbackStopped()
    expect(position.currentFrameIdx()).toBe(3)
    position.followPlayback(2 / 24)
    expect(position.currentFrameIdx()).toBe(3)
    position.forgetPosition()
    position.followPlayback(0)
    expect(position.currentFrameIdx()).toBe(0)
  })

  it('最後まで流れたときは、最後のコマが撮り逃しでも最後の番号にする', async () => {
    const { video, position } = await setup({ pts: [0, 1, 1].map((f) => f / 24), quality: [0, 0, 1] })
    position.followPlayback(1 / 24)
    video.currentTime = 2 / 24
    Object.defineProperty(video, 'ended', { value: true })
    position.playbackStopped()
    expect(position.currentFrameIdx()).toBe(2)
  })
})
