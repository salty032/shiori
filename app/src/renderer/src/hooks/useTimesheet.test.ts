// @vitest-environment jsdom
import { act, cleanup, renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { encodeTimesheet } from '../../../shared/timesheet'
import { FRAME_QUALITY, type ClipFrames } from '../../../shared/api.video'
import { useFramePosition } from '../video/useFramePosition'
import { useModal } from './useModal'
import { useTimesheet } from './useTimesheet'

// 保存済みのタイムシートを読めていないときに打つと、空の表＋1 件で上書きされる（打鍵は作り直せない）。

const getTimesheet = vi.fn()

// 表を出せる 24fps のクリップ（3 コマ・全部撮れている）。
const frames: ClipFrames = {
  rowKey: 'displayed-table',
  pts: [0, 1 / 24, 2 / 24], sourceBased: true,
  quality: [FRAME_QUALITY.captured, FRAME_QUALITY.captured, FRAME_QUALITY.captured],
}

// 表を開いて、今のコマで Enter を打つ（打鍵が保存へ向かう実際の経路）。
function typeEnter(result: { current: ReturnType<typeof useTimesheet> }): void {
  act(() => { result.current.onFramesReady(frames) })
  act(() => { result.current.setOpen(true) })
  act(() => { result.current.handleKey(new KeyboardEvent('keydown', { key: 'Enter' })) })
}
const saveTimesheet = vi.fn(async () => {})

beforeEach(() => {
  getTimesheet.mockReset()
  saveTimesheet.mockClear()
  vi.stubGlobal('api', { getTimesheet, saveTimesheet })
  vi.spyOn(console, 'warn').mockImplementation(() => {})
})

afterEach(() => {
  // globals:false のため自動 cleanup が効かない（useToast.test.ts と同じ理由）。
  cleanup()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

it('一時停止やシークのある録画では新規に打てず、既存の記入は開いて編集できる', async () => {
  getTimesheet.mockResolvedValueOnce(encodeTimesheet([{ frame: 0, value: '5' }])).mockResolvedValueOnce(null)
  const { result, rerender } = renderHook((id) => useTimesheet(id, 24), { initialProps: 1 })
  const interrupted = { ...frames, interrupted: true }
  act(() => { result.current.onFramesReady(interrupted) })
  expect(result.current.ready).toBe(false)
  await waitFor(() => expect(result.current.ready).toBe(true))
  act(() => { result.current.setOpen(true) })
  expect(result.current.visible).toBe(true)
  expect(result.current.marks[0].value).toBe('5')
  act(() => { result.current.handleKey(new KeyboardEvent('keydown', { key: 'Delete' })) })
  expect(result.current.marks).toHaveLength(0)
  expect(result.current.visible).toBe(true)
  act(() => { result.current.handleKey(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true })) })
  expect(result.current.marks[0].value).toBe('5')
  rerender(2)
  await act(async () => { result.current.onFramesReady(interrupted) })
  expect(result.current.ready).toBe(false)
  expect(result.current.visible).toBe(false)
  act(() => { result.current.onFramesReady(frames) })
  expect(result.current.ready).toBe(true)
})

it('対応が未確認でも既存の打鍵を開け、注意表示は現在のコマ表に従う', async () => {
  getTimesheet.mockResolvedValue(encodeTimesheet([{ frame: 0, value: '1' }]))
  const { result } = renderHook(() => useTimesheet(1, 24))
  await waitFor(() => expect(result.current.marks).toHaveLength(1))
  act(() => { result.current.onFramesReady({ ...frames, unconfirmed: true }) })
  act(() => { result.current.setOpen(true) })
  expect(result.current.visible).toBe(true)
  expect(result.current.unconfirmed).toBe(true)
  expect(result.current.marks).toHaveLength(1)
  act(() => { result.current.onFramesReady(frames) })
  expect(result.current.unconfirmed).toBe(false)
})

describe('保存済みのタイムシートを読めなかったとき', () => {
  it('読めなかったことを返し、打っても保存しない', async () => {
    getTimesheet.mockRejectedValue(new Error('db locked'))
    const { result } = renderHook(() => useTimesheet(1, 24))
    await waitFor(() => expect(result.current.loadFailed).toBe(true))

    typeEnter(result)

    expect(saveTimesheet).not.toHaveBeenCalled()
  })

  it('読み終える前に打っても保存しない', async () => {
    getTimesheet.mockReturnValue(new Promise(() => {}))
    const { result } = renderHook(() => useTimesheet(1, 24))

    typeEnter(result)

    expect(result.current.loadFailed).toBe(false)
    expect(saveTimesheet).not.toHaveBeenCalled()
  })

  it('読めたら、打った内容を保存する', async () => {
    getTimesheet.mockResolvedValue(encodeTimesheet([{ frame: 1, value: '1' }]))
    const { result } = renderHook(() => useTimesheet(1, 24))
    await waitFor(() => expect(result.current.marks).toHaveLength(1))

    typeEnter(result)

    expect(saveTimesheet).toHaveBeenCalledTimes(1)
    expect(saveTimesheet.mock.calls[0]).toEqual([expect.any(Number), expect.any(String), 'displayed-table'])
  })
})

// 5 コマ（4 コマ目 = 添字 3 は撮り逃し）を 24fps で開き、プレーヤーの代わりを付ける。
// at は「いま映っているコマ」。再生中は、受け取った位置（onFrameIndex）より先へ進んでいる。
async function openSheet(saved: Parameters<typeof encodeTimesheet>[0]) {
  getTimesheet.mockResolvedValue(encodeTimesheet(saved))
  const { result } = renderHook(() => useTimesheet(1, 24))
  await waitFor(() => expect(result.current.marks).toHaveLength(saved.length))
  const at = { idx: 0, gap: 0 }
  const player = {
    stepFrame: vi.fn((dir: number) => { at.idx = Math.max(0, Math.min(99, at.idx + dir)); result.current.onFrameIndex(at.idx, 0) }),
    goToFrame: vi.fn((idx: number) => { at.idx = idx; at.gap = 0; result.current.onFrameIndex(idx, 0) }),
    // 実物と同じく、位置が変わっていたら知らせてから返す。
    stopHere: vi.fn(() => {
      if (at.idx !== result.current.current) result.current.onFrameIndex(at.idx, at.gap)
      return { ...at }
    }),
  }
  const total = 100
  act(() => {
    result.current.bindPlayer(player)
    result.current.onFramesReady({
      rowKey: 'k', sourceBased: true, pts: Array.from({ length: total }, (_, i) => i / 24),
      quality: Array.from({ length: total }, (_, i) => (i === 3 ? FRAME_QUALITY.reused : FRAME_QUALITY.captured)),
    })
    result.current.setOpen(true)
  })
  return {
    result, at, player,
    press: (key: string, init: KeyboardEventInit = {}): boolean => {
      let taken = false
      act(() => { taken = result.current.handleKey(new KeyboardEvent('keydown', { key, ...init })) })
      return taken
    },
    show: (idx: number): void => { at.idx = idx; act(() => result.current.onFrameIndex(idx, 0)) },
  }
}

describe('再生中に打ったとき', () => {
  it('再生を始めたコマではなく、止めたコマに入る', async () => {
    const { result, at, player, press } = await openSheet([])
    at.idx = 20                                  // 0 コマ目から流れて、20 コマ目が映っている
    press('7')
    expect(player.stopHere).toHaveBeenCalled()
    expect([result.current.current, result.current.pending]).toEqual([20, '7'])
    press('Enter')
    expect(result.current.marks).toEqual([{ frame: 20, value: '7' }])
  })

  it('Enter も Backspace も、止めたコマに効く', async () => {
    const { result, at, press } = await openSheet([{ frame: 0, value: '1' }, { frame: 30, value: '2' }])
    at.idx = 20
    press('Enter')
    expect(result.current.marks.map((m) => m.frame)).toEqual([0, 20, 30])
    at.idx = 30
    press('Backspace')
    expect(result.current.marks.map((m) => m.frame)).toEqual([0, 20])
  })

  // 打ちかけは再生前のコマのもの。止めたコマへ自動の番号を振ったり、そこの記入を消したりしない。
  it('打ちかけを残して再生した後の Enter と Backspace は、止めるだけ', async () => {
    const { result, at, press } = await openSheet([{ frame: 30, value: '2' }])
    press('5')
    at.idx = 20
    press('Enter')
    expect([result.current.pending, result.current.marks.length]).toEqual(['', 1])
    press('5')
    at.idx = 30
    press('Backspace')
    expect([result.current.pending, result.current.marks.length]).toEqual(['', 1])
  })
})

describe('記入のあるマスでの Enter', () => {
  it('打った番号を自動の番号に変えず、次のコマへ進む', async () => {
    const { result, player, press } = await openSheet([{ frame: 0, value: '5' }])
    press('Enter')
    expect(player.stepFrame).toHaveBeenCalledWith(1)
    expect(result.current.marks).toEqual([{ frame: 0, value: '5' }])
    expect(saveTimesheet).not.toHaveBeenCalled()
  })

  it('番号を打ち直したら置き換える。別の列の記入には触れない', async () => {
    const { result, press } = await openSheet([{ frame: 0, value: '5' }])
    press('ArrowRight')
    press('Enter')
    expect(result.current.marks).toEqual([{ frame: 0, value: '5' }, { frame: 0, track: 1 }])
    press('ArrowLeft')
    press('ArrowUp')
    press('6')
    press('Enter')
    expect(result.current.marks).toContainEqual({ frame: 0, value: '6' })
  })

  it('押しっぱなしで続けて打たない（ビューアにも渡さない）', async () => {
    const { result, player, press } = await openSheet([])
    press('Enter')
    for (let i = 0; i < 5; i++) expect(press('Enter', { repeat: true })).toBe(true)
    expect(result.current.marks).toEqual([{ frame: 0 }])
    expect(player.stepFrame).toHaveBeenCalledTimes(1)
  })
})

describe('撮り逃したコマ', () => {
  it('前からある記入は消せる。新しくは打てない', async () => {
    const { result, press, show } = await openSheet([{ frame: 3, value: '9' }])
    show(3)
    press('4')
    expect(result.current.pending).toBe('')
    press('Backspace')
    expect(result.current.marks).toEqual([])
    press('Enter')
    expect(result.current.marks).toEqual([])
  })

  // 抜けの中では、今の行は手前の実測行を指している。そこの記入を消してはいけない。
  it('抜けの中での Backspace は、手前のコマの記入を消さない', async () => {
    const { result, at, press } = await openSheet([{ frame: 5, value: '9' }])
    at.idx = 5; at.gap = 1
    act(() => result.current.onFrameIndex(5, 1))
    press('Backspace')
    expect(result.current.marks).toHaveLength(1)
  })
})

describe('元に戻す・やり直す', () => {
  const undo = { ctrlKey: true }

  it('打った・打ち直した・消したを 1 つずつ戻し、同じ順にやり直す', async () => {
    const { result, press, show } = await openSheet([{ frame: 0, value: '1' }])
    press('2'); press('Enter')                   // 0 コマ目を 1 → 2
    press('ArrowRight'); press('Enter')          // 1 コマ目の B に自動の番号
    press('ArrowLeft'); show(0); press('Backspace')
    const done = [{ frame: 1, track: 1 }]
    expect(result.current.marks).toEqual(done)

    press('z', undo)
    expect(result.current.marks).toEqual([{ frame: 0, value: '2' }, { frame: 1, track: 1 }])
    press('z', undo)
    expect(result.current.marks).toEqual([{ frame: 0, value: '2' }])
    press('z', undo)
    expect(result.current.marks).toEqual([{ frame: 0, value: '1' }])
    press('z', undo)                             // もう戻すものが無い
    expect(result.current.marks).toEqual([{ frame: 0, value: '1' }])

    press('y', undo)
    press('Z', { ctrlKey: true, shiftKey: true })
    press('y', undo)
    expect(result.current.marks).toEqual(done)
    expect(saveTimesheet.mock.lastCall).toEqual([1, encodeTimesheet(done), 'k'])
  })

  it('戻したマスへ移って見せる（列も）', async () => {
    const { result, press, show } = await openSheet([])
    press('ArrowRight'); press('7'); press('Enter')
    press('ArrowLeft'); show(50)
    press('z', undo)
    expect([result.current.current, result.current.track, result.current.marks]).toEqual([0, 1, []])
  })

  it('再生中なら止めてから戻す', async () => {
    const { player, at, press } = await openSheet([])
    press('7'); press('Enter')
    player.stopHere.mockClear()
    at.idx = 20
    press('z', undo)
    expect(player.stopHere).toHaveBeenCalled()
    expect(at.idx).toBe(0)
  })

  // 入力中の文字は、確定するまで記入ではない。
  it('入力中は、入力中の文字だけを消す。確定した記入には触れない', async () => {
    const { result, press } = await openSheet([])
    press('7'); press('Enter'); press('8'); press('9')
    press('z', undo)
    expect([result.current.pending, result.current.marks]).toEqual(['', [{ frame: 0, value: '7' }]])
    press('y', undo)                             // 消した入力中の文字は、記入としてよみがえらない
    expect(result.current.marks).toEqual([{ frame: 0, value: '7' }])
    press('z', undo)
    expect(result.current.marks).toEqual([])
    press('5')                                   // 入力中のやり直しは、打っている文字を捨てない
    press('y', undo)
    expect([result.current.pending, result.current.marks]).toEqual(['5', []])
  })

  it('新しく打ったら、やり直しは無くなる', async () => {
    const { result, press } = await openSheet([])
    press('7'); press('Enter'); press('z', undo)
    press('8'); press('Enter'); press('y', undo)
    expect(result.current.marks).toEqual([{ frame: 0, value: '8' }])
  })

  it('同じ番号を打ち直しても、戻す回数は増えない', async () => {
    const { result, press, show } = await openSheet([])
    press('7'); press('Enter'); show(0); press('7'); press('Enter')
    expect(saveTimesheet).toHaveBeenCalledTimes(1)
    press('z', undo)
    expect(result.current.marks).toEqual([])
  })

  it('表を閉じて開き直しても戻せる。別のクリップには持ち越さない', async () => {
    getTimesheet.mockResolvedValue('[]')
    const { result, rerender } = renderHook(({ id }) => useTimesheet(id, 24), { initialProps: { id: 1 } })
    const key = (k: string, init: KeyboardEventInit = {}): void => act(() => { result.current.handleKey(new KeyboardEvent('keydown', { key: k, ...init })) })
    const open = (): void => act(() => { result.current.onFramesReady(frames); result.current.setOpen(true) })
    await act(async () => {})
    open(); key('7'); key('Enter')
    act(() => result.current.setOpen(false))
    open(); key('z', undo)
    expect(result.current.marks).toEqual([])
    key('y', undo)
    expect(result.current.marks).toHaveLength(1)

    rerender({ id: 2 })
    await act(async () => {})
    open()
    saveTimesheet.mockClear()
    key('z', undo)
    expect(saveTimesheet).not.toHaveBeenCalled()
  })

  // 流すと、見えていない一覧の選択や削除が戻る。
  it('戻すものが無くても、押しっぱなしでも、一覧へは流さない', async () => {
    const { press, result } = await openSheet([])
    expect([press('z', undo), press('y', undo)]).toEqual([true, true])
    press('7'); press('Enter'); press('8'); press('Enter')
    press('z', undo)
    expect(press('z', { ctrlKey: true, repeat: true })).toBe(true)
    expect(result.current.marks).toHaveLength(1)
  })
})

describe('押し間違いで消えないように', () => {
  it('Backspace を押し続けても、入力中の文字の下にある記入までは消さない', async () => {
    const { result, press } = await openSheet([{ frame: 0, value: '5' }])
    press('1'); press('2')
    press('Backspace')
    for (let i = 0; i < 5; i++) press('Backspace', { repeat: true })
    expect([result.current.pending, result.current.marks]).toEqual(['', [{ frame: 0, value: '5' }]])
    press('Backspace')                           // 離して押し直せば消える
    expect(result.current.marks).toEqual([])
  })

  it('Home と End は同じ列の先頭・末尾へ。端では打ちかけを維持し、移動元の記入だけを戻せる', async () => {
    const { result, press } = await openSheet([])
    press('ArrowRight')
    press('7')
    expect([press('Home'), result.current.pending]).toEqual([true, '7'])
    expect(press('End')).toBe(true)
    expect([result.current.current, result.current.track, result.current.pending]).toEqual([99, 1, ''])
    expect(result.current.marks).toEqual([{ frame: 0, track: 1, value: '7' }])
    press('8')
    press('End')
    expect(result.current.pending).toBe('8')
    press('Home')
    expect(result.current.current).toBe(0)
    expect(result.current.marks[1]).toEqual({ frame: 99, track: 1, value: '8' })
    press('z', { ctrlKey: true })
    expect(result.current.current).toBe(99)
    expect(result.current.marks).toHaveLength(1)
    act(() => result.current.setOpen(false))
    expect(press('Home')).toBe(false)
  })

  it('東映で確認した4方向の移動で元のマスに番号を確定し、移動だけなら記入を増やさない', async () => {
    const { result, press } = await openSheet([])
    for (const key of ['ArrowDown', '1', '2', 'ArrowDown', '3', 'ArrowRight', '4', 'ArrowUp', '5', 'ArrowLeft']) press(key)
    expect([result.current.current, result.current.track]).toEqual([1, 0])
    expect(result.current.marks).toEqual([
      { frame: 1, value: '12' }, { frame: 1, value: '5', track: 1 },
      { frame: 2, value: '3' }, { frame: 2, value: '4', track: 1 },
    ])
    expect(saveTimesheet).toHaveBeenCalledTimes(4)
  })

  it('再生で打ち始めた位置を離れていたら移動先にも停止位置にも書き込まない', async () => {
    const { at, press, result } = await openSheet([])
    press('5')
    at.idx = 10
    press('End')
    expect([result.current.current, result.current.pending]).toEqual([99, ''])
    expect(saveTimesheet).not.toHaveBeenCalled()
  })

  // 設定画面はトレイからも開ける。裏の表に打つと、見えないところで記入が変わる。
  it('設定画面などが重なっている間は、キーを受け取らない', async () => {
    const { result, press } = await openSheet([{ frame: 0, value: '5' }])
    const modal = renderHook(() => useModal(() => {}))
    expect([press('Backspace'), press('Escape'), press('z', { ctrlKey: true })]).toEqual([false, false, false])
    expect([result.current.visible, result.current.marks.length]).toEqual([true, 1])
    modal.unmount()
    expect(press('Backspace')).toBe(true)
  })
})

// ビューアの位置とつないで、流しながら打つ。見ていた絵と違うコマに入ると、コマ数を数え間違える。
describe('再生中に、撮り逃しと抜けの近くで打ったとき', () => {
  // 0〜4、撮り逃し（4 と同じ絵・同じ時刻）、6、抜け 3 コマ、10〜
  const src = [0, 1, 2, 3, 4, 4, 6, ...Array.from({ length: 73 }, (_, i) => 10 + i)]
  const table: ClipFrames = {
    rowKey: 'k', sourceBased: true, pts: src.map((f) => f / 24), dur: src.map(() => 1 / 24),
    quality: src.map((_, i) => (i === 5 ? FRAME_QUALITY.reused : FRAME_QUALITY.captured)),
    gaps: [{ afterIndex: 6, missing: 3, measured: true, animeMissing: 3 }],
  }

  async function typeWhilePlaying(f: number): Promise<string | undefined> {
    getTimesheet.mockResolvedValue(null)
    vi.stubGlobal('api', { getTimesheet, saveTimesheet, getClipFrames: async () => table })
    const video = document.createElement('video')
    let paused = false
    Object.defineProperty(video, 'paused', { get: () => paused })
    video.pause = () => { paused = true }
    const { result } = renderHook(() => {
      const sheet = useTimesheet(1, 24)
      const position = useFramePosition({
        videoRef: { current: video }, id: 1, preloadFrameTable: true, stepSec: 1 / 24, clipSource: 'capture', clipFps: 24,
        onFramesReady: sheet.onFramesReady, onFrameIndex: sheet.onFrameIndex, onManualStep: () => {},
      })
      if (!position.frameLabelRef.current) (position.frameLabelRef as { current: HTMLSpanElement | null }).current = document.createElement('span')
      return { sheet, position }
    })
    await waitFor(() => expect(result.current.sheet.ready).toBe(true))
    const at = result.current.position
    act(() => {
      result.current.sheet.bindPlayer({ stepFrame: at.stepFrame, goToFrame: at.goToFrame, stopHere: at.stopHere })
      result.current.sheet.setOpen(true)
    })
    act(() => { at.followPlayback(f / 24); video.currentTime = (f + 0.3) / 24 })
    for (const key of ['5', 'Enter']) act(() => { result.current.sheet.handleKey(new KeyboardEvent('keydown', { key })) })
    return (saveTimesheet.mock.calls.at(-1) as unknown as [number, string] | undefined)?.[1]
  }

  it('絵のあるコマで打てば、次のコマが撮り逃しでも、そのコマに入る', async () => {
    expect(await typeWhilePlaying(4)).toBe(encodeTimesheet([{ frame: 4, value: '5' }]))
  })

  it.each([5, 7, 8, 9])('表に無い絵（%i 枚目）を見て打っても、手前のコマに入らない', async (f) => {
    expect(await typeWhilePlaying(f)).toBeUndefined()
  })

  it('抜けを抜けた最初のコマで打てば、そのコマに入る', async () => {
    expect(await typeWhilePlaying(10)).toBe(encodeTimesheet([{ frame: 7, value: '5' }]))
  })
})
