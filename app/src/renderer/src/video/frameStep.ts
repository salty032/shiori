// コマ送りで「どの行へ動き、どこへシークするか」の計算。ビューア（useFramePosition）とトリミング画面
// （VideoTrimmer）の両方がこれだけを使う。
//
// **画面ごとに書かない。** 以前は 2 つの画面が別々に書いていて、撮り逃しの行で −1 コマが止まる
// 不具合がトリミング画面にだけ残った（2026-11-02。.claude/rules/frames.md「ビューアのコマ送り」）。
//
// 2 つの画面で違うのは**抜けで止まるかだけ**で、それは呼ぶ側が渡す。
// - ビューアは止まる。抜けたコマも番号に数えるので、止まらないと番号がタイムシートと食い違う。
// - トリミング画面は止まらない。抜けの位置から切っても ffmpeg は手前の絵を捨てて次の絵から始め、
//   表の引き継ぎもずれる（docs/SPEC.md「切り出し」）。切れる場所は絵のある行だけ。
import { FRAME_QUALITY } from '../../../shared/api.video'
import { FRAME_EPS, findFrameIdx, frameSeekTarget } from './frameTable'
import { walkFrames } from './frameReadout'

/** コマ送りの位置。idx は表の行、gap はその行の後ろの抜けの何コマ目か（0 は行そのもの） */
export interface FramePos {
  idx: number
  gap: number
}

/** 抜けでも止まる（ビューア）。その行の後ろに抜けが何コマあるかを返す */
interface StopInGaps {
  missingAfter: (idx: number) => number
}

/** 絵のある行だけを渡る（トリミング画面）。動ける行の範囲を両端込みで狭められる */
interface RowsOnly {
  lo?: number
  hi?: number
}

// pos から delta コマ動いた先。total は表の行数。端で止まる。
//
// 範囲（lo / hi）は抜けで止まらないときだけ渡せる（開始を終了より前に保つのに使う）。抜けの中の
// 位置まで含めた範囲は要らないので、型で混ぜられないようにしてある。
export function stepFramePos(pos: FramePos, delta: number, total: number, mode: StopInGaps | RowsOnly): FramePos {
  if ('missingAfter' in mode) return walkFrames(pos.idx, pos.gap, delta, total, mode.missingAfter)
  const lo = mode.lo ?? 0
  const hi = mode.hi ?? total - 1
  return { idx: Math.max(lo, Math.min(pos.idx + delta, hi)), gap: 0 }
}

// idx 行の絵を映すために <video> へ渡す時刻。そのコマの長さの真ん中（frameSeekTarget）を、
// 0〜limitSec に収める。limitSec は動画の長さ（分からなければ十分大きい数）。
export function frameSeekSec(
  table: { pts: number[]; dur?: number[] }, idx: number, fallbackDur: number, limitSec: number
): number {
  return Math.max(0, Math.min(frameSeekTarget(table.pts, idx, fallbackDur, table.dur), limitSec))
}

type ShownTable = { pts: number[]; dur?: number[]; quality?: number[] }

// t に当たる行。同じ時刻の行が並ぶときは最後の行（先頭の並びだけは最初の行。開いた直後を 1 コマ目にする）。
function rowAt(pts: number[], t: number): number {
  let row = findFrameIdx(pts, t)
  if (t > pts[0] + FRAME_EPS) while (row + 1 < pts.length && pts[row + 1] <= t + FRAME_EPS) row++
  return row
}

const ownDur = (table: ShownTable, row: number, fallbackDur: number): number => {
  const own = table.dur?.[row]
  return own !== undefined && own > 0 ? own : fallbackDur
}

// 録画の時刻 t に映っている絵は、どのコマのものか。**再生やシークバーで着いた位置にだけ使う。**
// コマ送りや行のクリックで選んだ位置は行で持っているので、ここを通さない（撮り逃しは手前と同じ時刻なので、
// 時刻から引き直すと手前へ戻ってしまう）。
//
// - 撮れたコマの絵が映っている間は、そのコマ。後ろに同じ時刻で並ぶ撮り逃しの行にはしない。
// - その絵が終わって、表に無い絵が映っていたら、撮り逃しか抜けの中。手前のコマにすると、見ていた絵と
//   違うコマに記入が入る。何コマ目かは、次の行までの時間を、間のコマ数で割って出す。
export function shownFramePos(
  table: ShownTable, t: number, missingAfter: (idx: number) => number, fallbackDur: number
): FramePos {
  const { pts, quality } = table
  const row = rowAt(pts, t)
  const sameTime = (i: number): boolean => i >= 0 && i < pts.length && Math.abs(pts[i] - pts[row]) < FRAME_EPS
  const reused = (i: number): boolean => quality?.[i] === FRAME_QUALITY.reused
  let first = row
  while (sameTime(first - 1)) first--
  let last = row
  while (sameTime(last + 1)) last++

  // この絵を撮れたコマ。先頭の撮り逃しは、後ろのコマの絵を借りている。
  let owner = row
  while (owner >= first && reused(owner)) owner--
  if (owner < first) {
    owner = row
    while (owner <= last && reused(owner)) owner++
    if (owner > last) owner = -1
  }
  if (owner >= 0 && t < pts[row] + ownDur(table, row, fallbackDur) - FRAME_EPS) return { idx: owner, gap: 0 }

  // 表に無い絵が映っている。並んだ行と抜けのうち、持ち主より後ろのどこか。
  const rows = last - first + 1
  const span = rows + missingAfter(last)
  const from = owner >= 0 ? owner - first + 1 : 0
  if (from >= span) return { idx: owner, gap: 0 }
  const ratio = last + 1 < pts.length ? (t - pts[row]) / (pts[last + 1] - pts[row]) : 1
  const at = Math.max(from, Math.min(Math.floor(ratio * span + 1e-6), span - 1))
  return at < rows ? { idx: first + at, gap: 0 } : { idx: last, gap: at - rows + 1 }
}

// 止めたとき、最後に「映った」と知らされた時刻 shown と、再生位置 now のどちらを信じるか。
//
// ふだんは shown（now はまだ映っていない次の絵を指すことがある）。知らせが途切れて、隣の絵より離れたら now。
// 間に抜けや撮り逃しがあると隣の絵でも何コマも離れるので、shown の絵が終わって 1 コマ以上経っていたら now。
export function stoppedAtSec(
  table: ShownTable, shown: number | null, now: number, missingAfter: (idx: number) => number, fallbackDur: number
): number {
  if (shown === null) return now
  const { pts, quality } = table
  const a = rowAt(pts, shown)
  const b = rowAt(pts, now)
  const lo = Math.min(a, b)
  const hi = Math.max(a, b)
  // 撮り逃しが並ぶ所は行が何本もあるが、絵は 1 枚。行の数ではなく、時刻の違う隣どうしかで見る。
  if (lo !== hi && findFrameIdx(pts, pts[hi] - 2 * FRAME_EPS) !== lo) return now
  if (missingAfter(lo) === 0 && quality?.[lo] !== FRAME_QUALITY.reused) return shown
  const ownEnd = pts[a] + ownDur(table, a, fallbackDur)
  // 表に無い絵は長さが分からない。次の行までは続いているかもしれない。
  const pictureEnd = shown < ownEnd - FRAME_EPS ? ownEnd : (pts[a + 1] ?? ownEnd)
  return now >= pictureEnd + fallbackDur ? now : shown
}
