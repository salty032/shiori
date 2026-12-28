// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import { FRAME_QUALITY, type ClipFrames, type ClipGap, type FrameQuality } from '../../../shared/api.video'
import { isPrecisionGuaranteed } from '../../../shared/frame-severity'
import { ja } from '../../../shared/i18n/ja'
import type { Translate } from '../i18n'
import { clipCaution, ClipCautionOverlay } from './clipCaution'
import { buildGapIndex, clipStatus, frameReadout } from './frameReadout'
import { isClipUnreliable } from './frameTable'

const tr: Translate['t'] = (key) => key
const { captured: C, reused: R, misaligned: M } = FRAME_QUALITY
const N = 100

function clip(bad: FrameQuality[] = [], over: Partial<ClipFrames> = {}): ClipFrames {
  return {
    rowKey: 'k', sourceBased: true,
    pts: Array.from({ length: N }, (_, i) => i / 24),
    quality: Array.from({ length: N }, (_, i) => bad[i] ?? C),
    ...over,
  }
}
const gap = (animeMissing?: number): ClipGap => ({ afterIndex: 50, missing: 1, animeMissing }) as ClipGap
const UNRELIABLE = 'viewer.frameUnreliable'
const UNGUARANTEED = 'viewer.frameUnguaranteed'

const cases: [string, ClipFrames, number | null, string | null][] = [
  ['問題なし', clip(), 24, null],
  ['fps が分からない', clip(), null, null],
  ['撮り逃し 5%（線の上）', clip(Array(5).fill(R)), 24, null],
  ['撮り逃し 6%', clip(Array(6).fill(R)), 24, UNRELIABLE],
  ['ずれ 1 コマ', clip([M]), 24, UNRELIABLE],
  ['抜け 5 コマ', clip([], { gaps: [gap(5)] }), 24, null],
  ['抜け 6 コマ', clip([], { gaps: [gap(6)] }), 24, UNRELIABLE],
  ['コマ数の分からない抜け', clip([], { gaps: [gap()] }), 24, null],
  ['対応を確認できていない', clip([M], { unconfirmed: true }), 24, UNGUARANTEED],
  ['30fps ちょうど', clip([M]), 30, UNRELIABLE],
  ['60fps', clip([M]), 60, UNGUARANTEED],
]

describe('clipCaution', () => {
  it.each(cases)('%s：ビューアのコマ番号の横に出る印と同じ', (_name, frames, fps, expected) => {
    const caution = clipCaution(frames, { fps }, tr)
    expect(caution.badge?.label ?? null).toBe(expected)

    const index = buildGapIndex(frames)
    // 行 90 は撮れていて抜けの手前でもないので、出るとしたら録画全体の印だけ。
    const readout = frameReadout({
      kind: 'source', idx: 90, gap: 0, frames, index, estimatedFps: 24,
      unreliable: isClipUnreliable(frames), guaranteed: isPrecisionGuaranteed(fps),
    }, tr)!
    expect(readout.text.split(' · ')[1] ?? null).toBe(expected)
    if (caution.badge) expect(readout.color).toBe(caution.badge.color)
    expect(caution.lines).toEqual(clipStatus(frames, index, tr, isPrecisionGuaranteed(fps)))
  })

  it('コマ表の無い録画は「精度保証外」、取り込んだ動画には印を付けない', () => {
    const frames = clip([], { sourceBased: false, quality: [] })
    expect(clipCaution(frames, { fps: 24, source: 'capture' }, tr).badge?.label).toBe(UNGUARANTEED)
    expect(clipCaution(frames, { fps: 60, source: 'import' }, tr).badge).toBeNull()
  })

  it('コマ表が読めるまでは何も言わない', () => {
    expect(clipCaution(null, { fps: 24 }, tr)).toEqual({ badge: null, lines: [] })
    expect(clipCaution(clip([], { pts: [], quality: [] }), { fps: 60 }, tr)).toEqual({ badge: null, lines: [] })
  })
})

describe('ClipCautionOverlay', () => {
  afterEach(cleanup)

  it('撮り逃しが多すぎる録画では「要注意」を出し、押すと理由が開閉する', () => {
    render(<ClipCautionOverlay frames={clip(Array(6).fill(R))} fps={24} playing={false} />)
    expect(screen.queryByText(ja['viewer.frameNeedsReview'])).toBeNull()
    fireEvent.click(screen.getByText(ja['viewer.frameUnreliable']))
    expect(screen.getByText(/^6 コマで絵が撮れず/)).toBeTruthy()
    fireEvent.click(screen.getByText(/^6 コマで絵が撮れず/))
    expect(screen.queryByText(/^6 コマで絵が撮れず/)).toBeNull()
  })

  it('問題の無い録画と再生中は何も出さない', () => {
    const { container, rerender } = render(<ClipCautionOverlay frames={clip()} fps={24} playing={false} />)
    expect(container.childElementCount).toBe(0)
    rerender(<ClipCautionOverlay frames={clip([M])} fps={24} playing />)
    expect(container.childElementCount).toBe(0)
  })
})
