// @vitest-environment jsdom
import { useRef } from 'react'
import { act, cleanup, fireEvent, render } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ImageRow } from '../types'
import { usePreviewVolume, usePreviewVolumeStore } from './previewVolume'
import { VolumeControl } from './videoControls'
import VideoPlayer from './VideoPlayer'
import VideoTrimmer from './VideoTrimmer'

// 編集画面は下の映像を残したまま重なって開く。片方で変えた音量がもう片方に伝わらないと、
// 消音で見ていたのに編集を開いた途端に音が出る。

function Screen({ id = 1 }: { id?: number }): React.JSX.Element {
  const ref = useRef<HTMLVideoElement>(null)
  const { volume, muted, onVolumeChange } = usePreviewVolume(ref, id)
  return (
    <div>
      <video key={id} ref={ref} onVolumeChange={onVolumeChange} />
      <VolumeControl videoRef={ref} volume={volume} muted={muted} />
      <output>{`${volume}/${muted}`}</output>
    </div>
  )
}

const videos = (c: HTMLElement): HTMLVideoElement[] => [...c.querySelectorAll('video')]
const shown = (c: HTMLElement): (string | null)[] => [...c.querySelectorAll('output')].map((o) => o.textContent)
function change(v: HTMLVideoElement, next: { volume?: number; muted?: boolean }): void {
  act(() => { Object.assign(v, next); fireEvent.volumeChange(v) })
}

beforeEach(() => {
  usePreviewVolumeStore.setState({ volume: 1, muted: false })
  vi.stubGlobal('api', {
    getClipFrames: vi.fn(async () => ({ pts: [0, 1 / 24], sourceBased: false, quality: [] })),
    getTimelineStrip: vi.fn(async () => null),
    onTrimProgress: vi.fn(() => () => {}),
  })
})
afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe('映像を見るときの音量の共有', () => {
  it('どちらの画面で変えても、もう片方の映像と表示が揃う', () => {
    const { container } = render(<><Screen /><Screen /></>)
    const [under, over] = videos(container)
    change(over, { volume: 0.3 })
    expect(under.volume).toBe(0.3)
    change(over, { muted: true })
    expect([under.muted, under.volume]).toEqual([true, 0.3])
    change(under, { muted: false, volume: 0.6 })
    expect([over.muted, over.volume]).toEqual([false, 0.6])
    expect(shown(container)).toEqual(['0.6/false', '0.6/false'])
  })

  it('後から開いた画面と、映像を切り替えた後も、直近の音量と消音で始まる', () => {
    const first = render(<Screen />)
    change(videos(first.container)[0], { volume: 0.2, muted: true })
    first.rerender(<Screen id={2} />)
    const second = render(<Screen />)
    for (const v of [videos(first.container)[0], videos(second.container)[0]]) {
      expect([v.volume, v.muted]).toEqual([0.2, true])
    }
    expect(shown(second.container)).toEqual(['0.2/true'])
  })

  it('配られた側からの通知では、値を配り直さない（往復しない）', () => {
    const { container } = render(<><Screen /><Screen /></>)
    const [a, b] = videos(container)
    const seen = vi.fn()
    const stop = usePreviewVolumeStore.subscribe(seen)
    change(a, { volume: 0.4 })
    seen.mockClear()
    act(() => { fireEvent.volumeChange(b); fireEvent.volumeChange(a) })
    stop()
    expect(seen).not.toHaveBeenCalled()
  })

  it('閉じた画面の映像は、もう触らない', () => {
    const first = render(<Screen />)
    const closed = videos(first.container)[0]
    first.unmount()
    const { container } = render(<Screen />)
    change(videos(container)[0], { volume: 0.1 })
    expect(closed.volume).toBe(1)
  })

  it('ビューアの映像も同じ音量を使う', () => {
    const { container } = render(<><VideoPlayer id={1} /><Screen /></>)
    const [player, other] = videos(container)
    change(other, { volume: 0.5, muted: true })
    expect([player.volume, player.muted]).toEqual([0.5, true])
    change(player, { muted: false })
    expect(other.muted).toBe(false)
  })
})

describe('「音声を外して保存」', () => {
  it('押しても、いま聞こえている音は変えない', async () => {
    const image = { id: 1, filepath: 'a.mp4', media_type: 'video', duration: 1, fps: 24 } as ImageRow
    const { container } = render(<VideoTrimmer image={image} onClose={vi.fn()} onTrimmed={vi.fn()} />)
    await act(async () => { await Promise.resolve() })
    const v = videos(container)[0]
    const find = (on: boolean): Element | undefined => [...container.querySelectorAll('button')]
      .find((b) => b.title === (on ? '音声を入れて保存します。押すと外します。' : '音声を外して保存します。押すと戻します。'))
    fireEvent.click(find(true)!)
    expect(find(false)).toBeTruthy()
    expect([v.volume, v.muted]).toEqual([1, false])
    expect(usePreviewVolumeStore.getState()).toEqual({ volume: 1, muted: false })
  })
})
