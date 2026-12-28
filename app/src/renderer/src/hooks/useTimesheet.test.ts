// @vitest-environment jsdom
import { act, cleanup, renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { encodeTimesheet } from '../../../shared/timesheet'
import { FRAME_QUALITY, type ClipFrames } from '../../../shared/api.video'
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
    goToFrame: vi.fn(),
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
