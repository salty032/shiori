import { describe, expect, it } from 'vitest'
import { frameSeekSec, shownFramePos, stepFramePos, stoppedAtSec, type FramePos } from './frameStep'

const S = 1 / 24
// 6 行目は撮り逃し（5 行目と同じ時刻）。10 行目の後ろに 2 コマの抜け。
const pts = [0, 1, 2, 3, 4, 5, 5, 6, 7, 8, 9, 12, 13].map((f) => f * S)
const total = pts.length
const missingAfter = (idx: number): number => (idx === 10 ? 2 : 0)
const viewer = { missingAfter }
const trimmer = {}

function walk(start: FramePos, delta: number, times: number, mode: Parameters<typeof stepFramePos>[3]): FramePos[] {
  const seen: FramePos[] = []
  let pos = start
  for (let i = 0; i < times; i++) { pos = stepFramePos(pos, delta, total, mode); seen.push(pos) }
  return seen
}

describe('stepFramePos - ビューアとトリミング画面のコマ送り', () => {
  it('抜けが無ければ、2 つの画面は同じ行へ動く（違うのは抜けで止まるかだけ）', () => {
    const noGaps = { missingAfter: () => 0 }
    for (let idx = 0; idx < total; idx++) {
      for (const delta of [-30, -3, -1, 1, 3, 30]) {
        expect(stepFramePos({ idx, gap: 0 }, delta, total, noGaps))
          .toEqual(stepFramePos({ idx, gap: 0 }, delta, total, trimmer))
      }
    }
  })

  it('ビューアは抜けでも止まり、トリミング画面は絵のある行だけを渡る', () => {
    const start = { idx: 9, gap: 0 }
    expect(walk(start, 1, 4, viewer)).toEqual([
      { idx: 10, gap: 0 }, { idx: 10, gap: 1 }, { idx: 10, gap: 2 }, { idx: 11, gap: 0 },
    ])
    expect(walk(start, 1, 2, trimmer)).toEqual([{ idx: 10, gap: 0 }, { idx: 11, gap: 0 }])
    // 戻るときも同じ。ビューアは抜けの最後のコマから入る。
    expect(walk({ idx: 11, gap: 0 }, -1, 2, viewer)).toEqual([{ idx: 10, gap: 2 }, { idx: 10, gap: 1 }])
    expect(walk({ idx: 11, gap: 0 }, -1, 1, trimmer)).toEqual([{ idx: 10, gap: 0 }])
  })

  it('撮り逃しの行（同じ時刻の行）には、どちらの画面でも 1 行ずつ止まる', () => {
    // 時刻から引き直すと同じ時刻の並びの最後へ飛ぶ（2026-11-02 にトリミング画面で −1 コマが止まった）。
    expect(walk({ idx: 7, gap: 0 }, -1, 3, trimmer).map((p) => p.idx)).toEqual([6, 5, 4])
    expect(walk({ idx: 7, gap: 0 }, -1, 3, viewer).map((p) => p.idx)).toEqual([6, 5, 4])
  })

  it('まとめて動かしても端で止まる（読み込み中に溜めたコマ送り）', () => {
    expect(stepFramePos({ idx: 2, gap: 0 }, -30, total, trimmer)).toEqual({ idx: 0, gap: 0 })
    expect(stepFramePos({ idx: 2, gap: 0 }, 30, total, trimmer)).toEqual({ idx: total - 1, gap: 0 })
    expect(stepFramePos({ idx: 2, gap: 0 }, -30, total, viewer)).toEqual({ idx: 0, gap: 0 })
    expect(stepFramePos({ idx: 2, gap: 0 }, 30, total, viewer)).toEqual({ idx: total - 1, gap: 0 })
  })

  it('開始は終了の 1 行前まで、終了は開始の 1 行後ろまでしか動かない', () => {
    expect(stepFramePos({ idx: 4, gap: 0 }, 1, total, { hi: 4 })).toEqual({ idx: 4, gap: 0 })
    expect(stepFramePos({ idx: 5, gap: 0 }, -1, total, { lo: 5 })).toEqual({ idx: 5, gap: 0 })
    expect(stepFramePos({ idx: 2, gap: 0 }, 5, total, { hi: 4 })).toEqual({ idx: 4, gap: 0 })
    // 終了が先頭の行にあって範囲が空でも、開始は 0 行目に留まる（負の行へ行かない）。
    expect(stepFramePos({ idx: 0, gap: 0 }, 1, total, { hi: -1 })).toEqual({ idx: 0, gap: 0 })
  })
})

describe('frameSeekSec - 映すためのシーク先', () => {
  it('そのコマ自身の長さの真ん中。抜けの手前の行でも次の行との中間にしない', () => {
    const dur = pts.map(() => S)
    // 10 行目（9 枚目）の次の行は 12 枚目。中間（10.5 枚目）を狙うと抜けの中の別の絵に着く。
    expect(frameSeekSec({ pts, dur }, 10, S, 100)).toBeCloseTo(9 * S + S / 2, 9)
  })

  it('動画の長さを超えない・負にならない', () => {
    expect(frameSeekSec({ pts, dur: pts.map(() => S) }, total - 1, S, 13 * S)).toBeCloseTo(13 * S, 9)
    expect(frameSeekSec({ pts: [0], dur: [S] }, 0, S, 0)).toBe(0)
  })
})

// 再生やシークバーで着いた時刻から、見えている絵のコマを決める。間違えると、見ていた絵と違うコマに記入が入る。
describe('shownFramePos - 映っている絵のコマ', () => {
  // 1 コマ目〜: 撮れた 0〜5、撮り逃し 2 行（5 と同じ時刻）、8、抜け 3 コマ、12、13
  const table = {
    pts: [0, 1, 2, 3, 4, 5, 5, 5, 8, 12, 13].map((f) => f * S),
    dur: Array.from({ length: 11 }, () => S),
    quality: [0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0],
  }
  const missing = (idx: number): number => (idx === 8 ? 3 : 0)
  const at = (f: number, over: Partial<typeof table> = {}): FramePos => shownFramePos({ ...table, ...over }, f * S, missing, S)

  it('撮れたコマの絵が映っている間は、後ろに並ぶ撮り逃しではなく、そのコマ', () => {
    expect([5, 5.4, 5.9].map((f) => at(f))).toEqual(Array(3).fill({ idx: 5, gap: 0 }))
    // 録画の絵が次に変わるまで長く映っているなら、その間ずっと。
    const dur = table.dur.map((d, i) => (i >= 5 && i <= 7 ? 3 * S : d))
    expect(at(7.5, { dur })).toEqual({ idx: 5, gap: 0 })
  })

  it('撮り逃しの間に表に無い絵が映っていたら、手前のコマにしない', () => {
    expect([6.1, 7.1].map((f) => at(f))).toEqual([{ idx: 6, gap: 0 }, { idx: 7, gap: 0 }])
  })

  it('抜けの間に映っている絵は、抜けの何コマ目か。手前のコマの絵が続いている間は手前のコマ', () => {
    expect([8, 8.9, 9.1, 10.1, 11.1, 11.9, 12].map((f) => at(f))).toEqual([
      { idx: 8, gap: 0 }, { idx: 8, gap: 0 }, { idx: 8, gap: 1 }, { idx: 8, gap: 2 }, { idx: 8, gap: 3 }, { idx: 8, gap: 3 }, { idx: 9, gap: 0 },
    ])
    const dur = table.dur.map((d, i) => (i === 8 ? 4 * S : d))
    expect(at(11, { dur })).toEqual({ idx: 8, gap: 0 })
  })

  it('撮り逃しの直後に抜けが続く所も、順に数える', () => {
    const after = (idx: number): number => (idx === 7 ? 2 : 0)
    // 5(絵) 6,7(撮り逃し) 抜け 2 コマ、次は 10 コマ目の位置
    const pts = [0, 1, 2, 3, 4, 5, 5, 5, 10, 11, 12].map((f) => f * S)
    expect([5.5, 6.1, 7.1, 8.1, 9.1, 10].map((f) => shownFramePos({ ...table, pts }, f * S, after, S))).toEqual([
      { idx: 5, gap: 0 }, { idx: 6, gap: 0 }, { idx: 7, gap: 0 }, { idx: 7, gap: 1 }, { idx: 7, gap: 2 }, { idx: 8, gap: 0 },
    ])
  })

  it('先頭の撮り逃しは後ろのコマの絵を借りている。絵の持ち主がどこにも無ければ撮り逃しのまま', () => {
    const lead = { pts: [0, 0, 1].map((f) => f * S), dur: [S, S, S] }
    expect(shownFramePos({ ...lead, quality: [1, 0, 0] }, 0, () => 0, S)).toEqual({ idx: 1, gap: 0 })
    expect(shownFramePos({ ...lead, quality: [0, 0, 0] }, 0, () => 0, S)).toEqual({ idx: 0, gap: 0 })
    expect(lead.pts.length && shownFramePos({ ...lead, quality: [1, 1, 0] }, 0.5 * S, () => 0, S).idx).toBeLessThan(2)
  })

  it('抜けも撮り逃しも無ければ、これまでと同じ行', () => {
    const pts = [0, 2, 4, 6].map((f) => f * S)
    // 表が使わない絵（奇数枚目）で止まっても、その番号のコマ。
    expect([0, 1.5, 2, 3.5, 6, 9].map((f) => shownFramePos({ pts, dur: pts.map(() => S) }, f * S, () => 0, S).idx)).toEqual([0, 0, 1, 1, 3, 3])
  })
})

describe('stoppedAtSec - 映った知らせと再生位置のどちらを信じるか', () => {
  const pts = [0, 1, 2, 2, 2, 5, 9, 10].map((f) => f * S)
  const table = { pts, dur: [1, 1, 3, 3, 3, 1, 1, 1].map((n) => n * S), quality: [0, 0, 0, 1, 1, 0, 0, 0] }
  const missing = (idx: number): number => (idx === 5 ? 3 : 0)
  const pick = (shown: number | null, now: number): number => Math.round(stoppedAtSec(table, shown === null ? null : shown * S, now * S, missing, S) / S * 100) / 100

  it('隣の絵なら映った方。撮り逃しの行が挟まっていても、絵が隣なら同じ', () => {
    expect([pick(0, 1.1), pick(1, 0.9), pick(2, 5.1), pick(5, 4.9)]).toEqual([0, 1, 2, 5])
  })

  it('知らせが途切れて離れたら再生位置。抜けをまたぐときは 1 行の差でも離れている', () => {
    expect([pick(null, 1.5), pick(0, 5.1), pick(5, 8.5), pick(5, 9.2)]).toEqual([1.5, 5.1, 8.5, 9.2])
  })

  it('抜けの中の絵を見て止めたなら、再生位置が次のコマに掛かっていても抜けの中', () => {
    expect(pick(7, 9.2)).toBe(7)
  })
})
