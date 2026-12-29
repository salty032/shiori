import { describe, expect, it } from 'vitest'
import { FRAME_QUALITY, type ClipFrames, type ClipGap } from '../../../shared/api.video'
import {
  buildGapIndex, clipStatus, frameReadout, sourceFrameNo, walkFrames, FRAME_COLOR,
} from './frameReadout'

// 文言そのものではなく「どのキーがどの値で選ばれたか」を見る。訳文を変えてもテストは
// 落ちないが、出し分けを間違えれば落ちる。
const tr = ((key: string, params?: Record<string, string>) =>
  params ? `${key}(${Object.entries(params).map(([k, v]) => `${k}=${v}`).join(',')})` : key) as never

function gap(afterIndex: number, missing: number, animeMissing?: number): ClipGap {
  return { afterIndex, missing, measured: true, ...(animeMissing != null ? { animeMissing } : {}) }
}

function frames(over: Partial<ClipFrames> = {}): ClipFrames {
  const pts = over.pts ?? [0, 0.04, 0.08, 0.12]
  return {
    pts,
    sourceBased: true,
    quality: over.quality ?? pts.map(() => FRAME_QUALITY.captured),
    gaps: over.gaps,
    ...over,
  }
}

describe('buildGapIndex - 抜けの積み上げ', () => {
  it('抜けが無ければ積み上げは全部 0 で、母数は行数と同じ', () => {
    const idx = buildGapIndex(frames())
    expect(idx.gapBefore).toEqual([0, 0, 0, 0])
    expect(idx.totalWithGaps).toBe(4)
  })

  // 行 1 の後ろに 2 コマ抜けていれば、行 2 以降の番号は 2 つ先へずれる。
  it('抜けの後ろの行は、抜けたぶんだけ番号が進む', () => {
    const idx = buildGapIndex(frames({ gaps: [gap(1, 3, 2)] }))
    expect(idx.gapBefore).toEqual([0, 0, 2, 2])
    expect(idx.totalWithGaps).toBe(6)
  })

  // **通知欠落数（missing）とアニメの抜け（animeMissing）を混ぜない**（docs/ANIME-FRAMES.md「抜けの数え方」）。
  // 番号に使うのは animeMissing だけ。
  it('推定できなかった抜けは 0 コマ扱いで、known が false になる', () => {
    const idx = buildGapIndex(frames({ gaps: [gap(1, 3)] }))
    expect(idx.gapBefore).toEqual([0, 0, 0, 0])
    expect(idx.totalWithGaps).toBe(4)
    expect(idx.gaps.get(1)).toEqual({ missing: 0, technicalMissing: 3, known: false })
  })

  it('コマ表が無ければ空の索引を返す', () => {
    expect(buildGapIndex(null)).toEqual({ gaps: new Map(), gapBefore: [], totalWithGaps: 0 })
  })
})

describe('sourceFrameNo - 画面に出すコマ番号', () => {
  it('番号は 1 始まり', () => expect(sourceFrameNo(0, [0, 0, 0])).toBe(1))

  // ここが詰まると「同じコマなのにビューアとタイムシートで違う番号」になる（2026-08-31）。
  it('抜けたコマも 1 コマとして数える', () => expect(sourceFrameNo(2, [0, 0, 2])).toBe(5))

  it('抜けの中に居るぶんも足す', () => expect(sourceFrameNo(1, [0, 0, 2], 2)).toBe(4))
})

describe('walkFrames - 実測行と推定した抜けをまたいで歩く', () => {
  // 行 1 の後ろに 2 コマ抜け。1 → (抜け1) → (抜け2) → 2 の順で進む。
  const missingAfter = (i: number): number => (i === 1 ? 2 : 0)

  it('抜けの中を 1 コマずつ通ってから次の行へ移る', () => {
    expect(walkFrames(1, 0, 1, 4, missingAfter)).toEqual({ idx: 1, gap: 1 })
    expect(walkFrames(1, 1, 1, 4, missingAfter)).toEqual({ idx: 1, gap: 2 })
    expect(walkFrames(1, 2, 1, 4, missingAfter)).toEqual({ idx: 2, gap: 0 })
  })

  it('戻るときは次の行から抜けの最後に入る', () => {
    expect(walkFrames(2, 0, -1, 4, missingAfter)).toEqual({ idx: 1, gap: 2 })
    expect(walkFrames(1, 2, -1, 4, missingAfter)).toEqual({ idx: 1, gap: 1 })
    expect(walkFrames(1, 1, -1, 4, missingAfter)).toEqual({ idx: 1, gap: 0 })
  })

  // 「1 つずつ、飛ばさず・戻らず」（docs/ANIME-FRAMES.md「コマ送りが保証すべきこと」）。まとめて送っても
  // 1 コマずつ送ったのと同じ場所に着く。
  it('まとめて送っても 1 コマずつ送ったのと同じ場所に着く', () => {
    expect(walkFrames(1, 0, 3, 4, missingAfter)).toEqual({ idx: 2, gap: 0 })
    expect(walkFrames(2, 0, -3, 4, missingAfter)).toEqual({ idx: 1, gap: 0 })
  })

  it('端では止まる（先頭より前・末尾より先へは行かない）', () => {
    expect(walkFrames(0, 0, -5, 4, missingAfter)).toEqual({ idx: 0, gap: 0 })
    expect(walkFrames(3, 0, 5, 4, missingAfter)).toEqual({ idx: 3, gap: 0 })
  })

  it('動かさなければ位置は変わらない', () => {
    expect(walkFrames(1, 1, 0, 4, missingAfter)).toEqual({ idx: 1, gap: 1 })
  })
})

describe('frameReadout - 何を出すか', () => {
  const base = {
    idx: 0,
    gap: 0,
    frames: frames(),
    index: buildGapIndex(frames()),
    unreliable: false,
    guaranteed: true,
    estimatedFps: 24,
  }

  // 読み込み中と fps 換算は「コマ単位で何も言えない」状態。**ここでタイムシートへ位置を
  // 知らせると、実測でない番号が行として通ってしまう。**
  it('読み込み中は位置を知らせない', () => {
    const out = frameReadout({ ...base, kind: 'loading' }, tr)
    expect(out?.cur).toBeNull()
    expect(out?.text).toBe('viewer.frameLoading')
    expect(out?.color).toBe(FRAME_COLOR.muted)
  })

  it('fps 換算のときは位置を知らせず、刻みの fps を出す', () => {
    const out = frameReadout({ ...base, kind: 'estimated', estimatedFps: 30 }, tr)
    expect(out?.cur).toBeNull()
    expect(out?.text).toBe('viewer.frameEstimated(fps=30)')
    expect(out?.color).toBe(FRAME_COLOR.warn)
  })

  it('コマ表が無ければ表示を書き換えない（null を返す）', () => {
    expect(frameReadout({ ...base, kind: 'source', frames: null }, tr)).toBeNull()
    expect(frameReadout({ ...base, kind: 'source', frames: frames({ pts: [] }) }, tr)).toBeNull()
  })

  // 録画クリップのファイルのフレームは画面キャプチャの供給レートの産物で、素材のコマとは
  // 対応しない。**取り込み動画と同じ顔で出してはいけない。**
  it('表が無い録画クリップは、素材のコマではないと分かる出し方にする', () => {
    const out = frameReadout({ ...base, kind: 'file', clipSource: 'clip' }, tr)
    expect(out?.text).toBe('viewer.frameIndexFile(cur=1,total=4)')
    expect(out?.color).toBe(FRAME_COLOR.warn)
  })

  it('取り込み動画のファイルのフレームは素材のコマなので、そのまま出す', () => {
    const out = frameReadout({ ...base, kind: 'file', clipSource: 'import' }, tr)
    expect(out?.text).toBe('viewer.frameIndex(cur=1,total=4)')
    expect(out?.color).toBe(FRAME_COLOR.ok)
  })

  it('問題が無いコマは番号だけを出す（注記を足さない）', () => {
    const out = frameReadout({ ...base, kind: 'source', idx: 1 }, tr)
    expect(out?.text).toBe('viewer.frameIndex(cur=2,total=4)')
    expect(out?.color).toBe(FRAME_COLOR.ok)
  })

  // 抜けの中は録画画像が無く、映像は手前の行のまま。**番号だけ進めることを黙らせない。**
  it('推定した抜けの中に居ることを、常に添えて出す', () => {
    const f = frames({ gaps: [gap(1, 3, 2)] })
    const out = frameReadout({ ...base, kind: 'source', frames: f, index: buildGapIndex(f), idx: 1, gap: 1 }, tr)
    expect(out?.text).toBe('viewer.frameIndex(cur=3,total=6) · viewer.frameInGapEstimated')
    expect(out?.color).toBe(FRAME_COLOR.warn)
  })

  it('未取得のコマには注記を添える', () => {
    const f = frames({ quality: [FRAME_QUALITY.captured, FRAME_QUALITY.reused, FRAME_QUALITY.captured, FRAME_QUALITY.captured] })
    const out = frameReadout({ ...base, kind: 'source', frames: f, index: buildGapIndex(f), idx: 1 }, tr)
    expect(out?.text).toBe('viewer.frameIndex(cur=2,total=4) · viewer.frameNeedsReview')
    expect(out?.color).toBe(FRAME_COLOR.warn)
  })

  // 未取得が多いクリップは isClipUnreliable で要注意になり、コマごとの「撮り逃し」より要注意を出す。
  it('要注意のクリップでは、未取得のコマでも要注意を出す', () => {
    const f = frames({ quality: [FRAME_QUALITY.captured, FRAME_QUALITY.reused, FRAME_QUALITY.captured, FRAME_QUALITY.captured] })
    const out = frameReadout({ ...base, kind: 'source', frames: f, index: buildGapIndex(f), idx: 1, unreliable: true }, tr)
    expect(out?.text).toContain('viewer.frameUnreliable')
    expect(out?.color).toBe(FRAME_COLOR.alert)
  })

  it('枚数を推定できなかった抜けの手前では「未確認」と出す', () => {
    const f = frames({ gaps: [gap(1, 3)] })
    const out = frameReadout({ ...base, kind: 'source', frames: f, index: buildGapIndex(f), idx: 1 }, tr)
    expect(out?.text).toBe('viewer.frameIndex(cur=2,total=4) · viewer.frameGapUnknown')
    expect(out?.color).toBe(FRAME_COLOR.warn)
  })

  it('抜けの手前では、この先何コマ抜けるかを出す', () => {
    const f = frames({ gaps: [gap(1, 3, 2)] })
    const out = frameReadout({ ...base, kind: 'source', frames: f, index: buildGapIndex(f), idx: 1 }, tr)
    expect(out?.text).toBe('viewer.frameIndex(cur=2,total=6) · viewer.frameGapAfterEstimated(count=2)')
  })

  // 注記は重ねない。**重いものが 1 つだけ出る**（並べると判断が変わらないのに読む量だけ増える）。
  // 30fps を超える素材は精度を保証しない。要注意・撮り逃し・抜けのどれより先に「精度保証外」だけを出す。
  it('精度を保証しない素材では、要注意や撮り逃しの代わりに「精度保証外」とだけ出す', () => {
    const f = frames({ quality: [FRAME_QUALITY.captured, FRAME_QUALITY.reused, FRAME_QUALITY.captured, FRAME_QUALITY.captured] })
    const out = frameReadout({ ...base, kind: 'source', frames: f, index: buildGapIndex(f), idx: 1, unreliable: true, guaranteed: false }, tr)
    expect(out?.text).toBe('viewer.frameIndex(cur=2,total=4) · viewer.frameUnguaranteed')
    expect(out?.color).toBe(FRAME_COLOR.muted)
  })

  it('60fpsでも抜けを1コマずつ往復し、抜けの中だけ絵がないと示す', () => {
    const f = frames({ gaps: [gap(1, 2, 2)] })
    const index = buildGapIndex(f)
    let pos = { idx: 1, gap: 0 }
    for (const number of [3, 4, 5, 4, 3, 2]) {
      const delta = number > sourceFrameNo(pos.idx, index.gapBefore, pos.gap) ? 1 : -1
      pos = walkFrames(pos.idx, pos.gap, delta, f.pts.length, i => index.gaps.get(i)?.missing ?? 0)
      const out = frameReadout({ ...base, kind: 'source', frames: f, index, ...pos, guaranteed: false }, tr)
      const note = number === 3 || number === 4 ? ' · viewer.frameNoPicture' : ''
      expect(out?.text).toBe(`viewer.frameIndex(cur=${number},total=6) · viewer.frameUnguaranteed${note}`)
      expect(out?.color).toBe(FRAME_COLOR.muted)
    }
  })

  describe('注記が重なったら重い方だけを出す', () => {
    const f = frames({
      quality: [FRAME_QUALITY.captured, FRAME_QUALITY.reused, FRAME_QUALITY.captured, FRAME_QUALITY.captured],
      gaps: [gap(1, 3, 2)],
    })
    const at = (over: Record<string, unknown>) =>
      frameReadout({ ...base, kind: 'source', frames: f, index: buildGapIndex(f), idx: 1, ...over }, tr)

    it('クリップ全体が当てにならないなら、それだけを赤で出す', () => {
      const out = at({ unreliable: true })
      expect(out?.text).toBe('viewer.frameIndex(cur=2,total=6) · viewer.frameUnreliable')
      expect(out?.color).toBe(FRAME_COLOR.alert)
    })

    it('全体が無事なら、抜けが未取得より先に出る', () => {
      expect(at({})?.text).toBe('viewer.frameIndex(cur=2,total=6) · viewer.frameGapAfterEstimated(count=2)')
    })
  })

  it('添字が範囲の外でも端に丸める', () => {
    expect(frameReadout({ ...base, kind: 'source', idx: 99 }, tr)?.cur).toBe(3)
    expect(frameReadout({ ...base, kind: 'source', idx: -5 }, tr)?.cur).toBe(0)
  })
})

describe('clipStatus - この録画の状態', () => {
  const M = FRAME_QUALITY.misaligned
  const R = FRAME_QUALITY.reused
  const C = FRAME_QUALITY.captured
  const texts = (f: ClipFrames): string[] => clipStatus(f, buildGapIndex(f), tr).map((l) => `${l.label}:${l.text}`)

  it('コマ表がなければ撮り逃しを判定せず、取り込み動画とは区別する', () => {
    const f = frames({ sourceBased: false, quality: [] })
    expect(texts(f)).toEqual(['viewer.frameUnguaranteed:viewer.statusFileOnly'])
    expect(clipStatus(f, buildGapIndex(f), tr, true, 'import').map(l => l.text)).toEqual(['viewer.statusImported'])
  })

  it('何も見つからなければ、ラベルの無い 1 行だけ', () => {
    const f = frames()
    expect(clipStatus(f, buildGapIndex(f), tr)).toEqual([
      { label: null, color: FRAME_COLOR.ok, text: 'viewer.statusClean' },
    ])
  })

  it('ずれは要注意で、最初にずれたコマの番号と行数を出す', () => {
    expect(texts(frames({ quality: [C, M, M, M] }))).toEqual([
      'viewer.frameUnreliable:viewer.statusMisaligned(from=2,count=3)',
    ])
  })

  it('番号は画面と同じく抜けを数える（言われた番号へ送れば、そのコマに着く）', () => {
    // 行 0 の後ろに 5 コマ抜け（6 コマ中 5 コマ＝欠けも要注意になる）。行 1 は画面では 7 番。
    expect(texts(frames({ quality: [C, M, M, M], gaps: [gap(0, 5, 5)] }))[0])
      .toBe('viewer.frameUnreliable:viewer.statusMisaligned(from=7,count=3)')
  })

  it('欠けが多ければ要注意で数と割合を出し、同じ抜けを「抜け」で重ねて言わない', () => {
    expect(texts(frames({ gaps: [gap(1, 1, 1)] }))).toEqual([
      'viewer.frameUnreliable:viewer.statusMissingSevere(count=1,total=5,pct=20)',
    ])
  })

  it('欠けが少なければ「抜け」で、か所・合計・最初の位置を出す', () => {
    const pts = Array.from({ length: 100 }, (_, i) => i * 0.04)
    expect(texts(frames({ pts, gaps: [gap(40, 2, 2), gap(10, 1, 1)] }))).toEqual([
      'viewer.statusLabelGap:viewer.statusGap(places=2,count=3,from=11)',
    ])
  })

  it('コマ数の分からない抜けは別の行で出す', () => {
    const pts = Array.from({ length: 100 }, (_, i) => i * 0.04)
    expect(texts(frames({ pts, gaps: [gap(20, 3)] }))).toEqual([
      'viewer.statusLabelGap:viewer.statusGapUnknown(places=1,from=21)',
    ])
  })

  it('撮り逃しは数と最初の位置を出す', () => {
    expect(texts(frames({ quality: [C, C, R, R] }))).toEqual([
      'viewer.frameNeedsReview:viewer.statusReused(count=2,from=3)',
    ])
  })
})

describe('clipStatus - 精度を保証しない素材', () => {
  it('問題を数え上げず、精度を保証しないことだけを 1 行で出す', () => {
    const f = frames({ quality: [FRAME_QUALITY.misaligned, FRAME_QUALITY.reused, FRAME_QUALITY.captured, FRAME_QUALITY.captured] })
    const lines = clipStatus(f, buildGapIndex(f), tr, false)
    expect(lines.map((l) => l.label)).toEqual(['viewer.frameUnguaranteed'])
  })
})

describe('絵とコマの対応を確認できていない録画', () => {
  it('30fps 以下でも「精度保証外」とだけ出し、理由は fps ではなく対応の方を出す', () => {
    const f = frames({ unconfirmed: true, quality: [FRAME_QUALITY.captured, FRAME_QUALITY.reused, FRAME_QUALITY.captured, FRAME_QUALITY.captured] })
    const index = buildGapIndex(f)
    const out = frameReadout({ gap: 0, estimatedFps: 24, kind: 'source', frames: f, index, idx: 1, unreliable: false, guaranteed: true }, tr)
    expect(out?.text).toBe('viewer.frameIndex(cur=2,total=4) · viewer.frameUnguaranteed')
    expect(clipStatus(f, index, tr, true).map((l) => l.text)).toEqual(['viewer.statusUnconfirmed'])
  })
})
