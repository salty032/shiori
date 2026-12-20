// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { FramePrefetcher, frameCacheBudget, rowsAhead, rowsAround } from './framePrefetch'

// 偽の動画。currentTime を変えると少し後に seeked を出す（stuck のときは出さない）。
// createImageBitmap は、その瞬間の currentTime を覚えた偽の絵を返す。
type FakeBitmap = { at: number; close: () => void; closed: boolean }
let fake: HTMLVideoElement & { stuck: boolean }
const bitmaps: FakeBitmap[] = []

beforeEach(() => {
  bitmaps.length = 0
  const realCreate = document.createElement.bind(document)
  vi.spyOn(document, 'createElement').mockImplementation(((tag: string) => {
    if (tag !== 'video') return realCreate(tag)
    const el = realCreate('video') as HTMLVideoElement & { stuck: boolean }
    let t = 0
    el.stuck = false
    Object.defineProperty(el, 'duration', { get: () => 10 })
    Object.defineProperty(el, 'currentTime', {
      get: () => t,
      set: (v: number) => { t = v; if (!el.stuck) setTimeout(() => el.dispatchEvent(new Event('seeked')), 1) },
    })
    el.load = () => {}
    setTimeout(() => el.dispatchEvent(new Event('loadeddata')), 0)
    fake = el
    return el
  }) as typeof document.createElement)
  vi.stubGlobal('createImageBitmap', vi.fn(async (v: HTMLVideoElement) => {
    const b = { width: 1920, height: 1080, at: v.currentTime, closed: false, close() { this.closed = true } }
    bitmaps.push(b)
    return b
  }))
})

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

const targetOf = (row: number): number => row * 0.1 + 0.05

describe('FramePrefetcher', () => {
  it('頼んだ行の時刻（targetOf）へ飛んでから、その絵を作る', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf)
    const b = await pre.get(3) as unknown as FakeBitmap
    expect(b.at).toBeCloseTo(0.35, 9)
    pre.dispose()
  })

  it('先読みした絵は、もう一度頼んでも作り直さない', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf)
    pre.want([1, 2, 3])
    const b2 = await pre.get(2)
    const again = await pre.get(2)
    expect(again).toBe(b2)
    await pre.get(3)
    expect(bitmaps.map((b) => Math.round(b.at * 100))).toEqual([15, 25, 35])
    pre.dispose()
  })

  it('範囲から外れた行の絵は捨てる（メモリを数コマぶんに保つ）', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf)
    pre.want([1, 2])
    await pre.get(2)
    const first = bitmaps.find((b) => Math.round(b.at * 100) === 15)!
    pre.want([2, 3])
    expect(first.closed).toBe(true)
    pre.dispose()
  })

  it('飛び終わりの知らせが来なければ、その行は諦めて null（呼ぶ側は別のコマの絵を出さない）', async () => {
    vi.useFakeTimers()
    const pre = new FramePrefetcher('clip.webm', targetOf)
    await vi.advanceTimersByTimeAsync(1)
    fake.stuck = true
    const pending = pre.get(4)
    await vi.advanceTimersByTimeAsync(2000)
    expect(await pending).toBeNull()
    pre.dispose()
  })

  it('片付けたら、待っている取り出しは null で返り、作った絵は捨てる', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf)
    const made = await pre.get(1) as unknown as FakeBitmap
    fake.stuck = true
    const pending = pre.get(5)
    pre.dispose()
    expect(await pending).toBeNull()
    expect(made.closed).toBe(true)
  })

  it('実寸が想定を超えたら上限を超える絵を解放し、通常の再生へ戻す', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf)
    const close = vi.fn()
    vi.mocked(createImageBitmap).mockImplementation(async () =>
      ({ width: 7680, height: 4320, close }) as unknown as ImageBitmap)
    expect(await pre.get(0)).not.toBeNull()
    expect(await pre.get(1)).toBeNull()
    expect(close).toHaveBeenCalledTimes(1)
    expect(pre.peek(1)).toBeNull()
    pre.want([1])
    expect(await pre.get(1)).not.toBeNull()
    pre.dispose()
  })

  it('peek はキャッシュ済みの絵を同期で返し、未作成なら null', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf)
    expect(pre.peek(2)).toBeNull()
    const b = await pre.get(2)
    expect(pre.peek(2)).toBe(b)
    pre.dispose()
  })

  it('seed は表示中の <video> からシークなしでキャッシュへ取り込む', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf)
    const visible = document.createElement('video')
    Object.defineProperty(visible, 'readyState', { get: () => 4 })
    Object.defineProperty(visible, 'seeking', { get: () => false })
    visible.currentTime = 0.55
    pre.seed(5, visible)
    await new Promise((r) => setTimeout(r, 10))
    const cached = pre.peek(5) as unknown as FakeBitmap | null
    expect(cached).not.toBeNull()
    expect(cached!.at).toBeCloseTo(0.55, 9)
    pre.dispose()
  })

  it('表示中の絵の取り込みが失敗したら全員の待ちを解除し、同じ行を再取得できる', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf, { concurrency: 2 })
    const visible = document.createElement('video')
    Object.defineProperty(visible, 'readyState', { get: () => 4 })
    vi.mocked(createImageBitmap).mockRejectedValueOnce(new Error('decode failed'))
    pre.seed(2, visible)
    pre.want([2])
    const pending = Promise.all([pre.get(2), pre.get(2)])
    expect(await pending).toEqual([null, null])
    expect(await pre.get(2)).not.toBeNull()
    pre.dispose()
  })

  it('画像生成が応答しなくても待ちを打ち切り、遅れて届いた絵は破棄できる', async () => {
    vi.useFakeTimers()
    const pre = new FramePrefetcher('clip.webm', targetOf)
    let finish!: (bitmap: ImageBitmap) => void
    vi.mocked(createImageBitmap).mockImplementationOnce(() => new Promise<ImageBitmap>(resolve => { finish = resolve }))
    const pending = pre.get(1)
    await vi.advanceTimersByTimeAsync(1600)
    expect(await pending).toBeNull()
    pre.dispose()
    const close = vi.fn()
    finish({ close } as unknown as ImageBitmap)
    await vi.advanceTimersByTimeAsync(0)
    expect(close).toHaveBeenCalledOnce()
  })

  it('先読み範囲から外れた未処理の行を待ち続けない', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf)
    const pending = pre.get(2)
    pre.want([8])
    expect(await pending).toBeNull()
    expect(await pre.get(8)).not.toBeNull()
    pre.dispose()
  })

  it('concurrency: 2 で複数行を重複なく並列先読みできる', async () => {
    const pre = new FramePrefetcher('clip.webm', targetOf, { concurrency: 2 })
    pre.want([1, 2, 3, 4])
    await Promise.all([pre.get(1), pre.get(2), pre.get(3), pre.get(4)])
    expect(bitmaps).toHaveLength(4)
    expect(new Set(bitmaps.map((b) => Math.round(b.at * 100)))).toEqual(new Set([15, 25, 35, 45]))
    pre.dispose()
  })
})

describe('rowsAhead（これから絵が要る行の並び）', () => {
  it('次の行から ahead 行ぶん', () => {
    expect(rowsAhead(3, 10, 4, false)).toEqual([4, 5, 6, 7])
  })
  it('ループしないなら最後の行で打ち切る', () => {
    expect(rowsAhead(8, 10, 4, false)).toEqual([9])
  })
  it('ループするなら頭へ回る', () => {
    expect(rowsAhead(8, 10, 4, true)).toEqual([9, 0, 1, 2])
  })
})

describe('rowsAround（手動コマ送りの双方向キャッシュ窓）', () => {
  it('逆コマ送り（dir=-1）では -1 と +1 を最優先し、残りは後ろ側を厚く積む', () => {
    const rows = rowsAround(20, 50, -1, 10)
    expect(rows).toHaveLength(10)
    expect(rows[0]).toBe(19)
    expect(rows[1]).toBe(21)
    expect(rows[rows.length - 1]).toBe(20)
    const behind = rows.filter((r) => r < 20)
    const ahead = rows.filter((r) => r > 20)
    expect(behind.length).toBeGreaterThan(ahead.length)
  })

  it('正コマ送り（dir=+1）では +1 と -1 を最優先し、残りは前側を厚く積む', () => {
    const rows = rowsAround(20, 50, 1, 10)
    expect(rows[0]).toBe(21)
    expect(rows[1]).toBe(19)
    expect(rows[rows.length - 1]).toBe(20)
    const ahead = rows.filter((r) => r > 20)
    const behind = rows.filter((r) => r < 20)
    expect(ahead.length).toBeGreaterThan(behind.length)
  })

  it('停止直後（dir=0）は前後均等に広げる', () => {
    expect(rowsAround(10, 30, 0, 7)).toEqual([9, 11, 8, 12, 7, 13, 10])
  })

  it('端に近いときは反対側へ枠を回して予算を使い切る', () => {
    const rows = rowsAround(1, 30, -1, 8)
    expect(rows).toHaveLength(8)
    expect(rows[0]).toBe(0)
    expect(rows[1]).toBe(2)
    expect(rows[rows.length - 1]).toBe(1)
  })
})

describe('frameCacheBudget（解像度に応じたメモリ上限）', () => {
  it('4K・8K でも画素メモリ上限に収まる', () => {
    expect(frameCacheBudget(1920, 1080)).toBe(25)
    expect(frameCacheBudget(1280, 720)).toBe(32)
    expect(frameCacheBudget(3840, 2160)).toBe(6)
    expect(frameCacheBudget(7680, 4320)).toBe(1)
    expect(frameCacheBudget(15360, 8640)).toBe(0)
  })
})
