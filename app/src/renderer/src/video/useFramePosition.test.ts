// @vitest-environment jsdom
import { cleanup, renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { ClipFrames } from '../../../shared/api.video'
import { useFramePosition } from './useFramePosition'

// 再生を止めたときに、どのコマに居ることにするか。寄せる絵はここで決めた行で決まる。
// 実際の画面で番号と絵が揃うかは scripts/verify-renderer.cjs で見る。

afterEach(cleanup)

async function setup() {
  // 表は偶数枚目だけを使う（24fps の 0,2,4,… 枚目）。
  const pts = Array.from({ length: 12 }, (_, k) => (2 * k) / 24)
  const frames: ClipFrames = { pts, dur: pts.map(() => 1 / 24), sourceBased: true, quality: pts.map(() => 0), gaps: [] }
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
    position.snapToShownFrame()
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

// タイムシートへ打つ直前に止める口。返した行と、その後に画面へ出る行が食い違うと、別のコマに記入が入る。
describe('stopHere', () => {
  function playing(video: HTMLVideoElement): void {
    let paused = false
    Object.defineProperty(video, 'paused', { get: () => paused })
    video.pause = () => { paused = true }
  }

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
