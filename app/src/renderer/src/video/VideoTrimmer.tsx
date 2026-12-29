import { useState, useRef, useEffect } from 'react'
import type { ImageRow } from '../types'
import { trimmerStyles as s } from './trimmerStyles'
import { isEditingTarget, mediaUrl } from '../utils'
import { FRAME_EPS, addPendingStep, estimatedStepTarget, findFrameIdx } from './frameTable'
import { frameSeekSec, stepFramePos } from './frameStep'
import { boundaryRow, inRowWithin, outRowWithin, snapToFrameStart, trimEndSec } from './trimBounds'
import ConfirmDialog from '../components/ConfirmDialog'
import { XIcon } from '../components/Icon'
import { vcBtnStyle, vcTimeLabelStyle, PlayPauseIcon, VolumeControl, vcBarStyle, MuteIcon } from './videoControls'
import type { ClipFrames, TrimErrorCode, TrimProgress } from '../../../shared/api.video'
import { ClipCautionOverlay } from './clipCaution'
import { usePreviewVolume } from './previewVolume'
import { useT, type MessageKey } from '../i18n'
import { useLatestRef } from '../hooks/useLatestRef'
import { onNextVideoFrame, supportsVideoFrameCallback, watchVideoFrames } from './videoFrameCallback'
import { MIN_TRIM_SECONDS } from '../../../shared/constants'

const EMPTY_PTS: number[] = []

type Props = {
  image: ImageRow
  onClose: () => void
  onTrimmed: () => void
}

function fmtTime(sec: number): string {
  const m = Math.floor(sec / 60)
  const s = (sec % 60).toFixed(2).padStart(5, '0')
  return `${m}:${s}`
}

function safeDur(d: number | null | undefined): number {
  if (d == null || !Number.isFinite(d) || d <= 0) return 0
  return d
}

// main が返す符丁を画面の言葉にする。**ここに無いものはそのまま出す**——ffmpeg の
// 生のメッセージが入るので、潰すと失敗の手掛かりが画面から消える。
const TRIM_ERROR_KEY: Record<TrimErrorCode, MessageKey> = {
  invalid_id: 'trim.errNotFound',
  not_found: 'trim.errNotFound',
  invalid_in: 'trim.errRange',
  invalid_out: 'trim.errRange',
  already_trimming: 'trim.errBusy',
  path_error: 'trim.errPath',
}

// 符丁なら文言に、そうでなければ（ffmpeg の生のメッセージ）そのまま。
function trimErrorText(error: string, t: (key: MessageKey) => string): string {
  const key = (TRIM_ERROR_KEY as Partial<Record<string, MessageKey>>)[error]
  return key ? t(key) : error
}

function fileName(path: string): string {
  return path.split(/[\\/]/).pop() || path
}

export default function VideoTrimmer({ image, onClose, onTrimmed }: Props) {
  const { t } = useT()
  const videoRef = useRef<HTMLVideoElement>(null)
  const timelineRef = useRef<HTMLDivElement>(null)
  const playheadRef = useRef<HTMLDivElement>(null)
  const vcTimeLabelRef = useRef<HTMLSpanElement>(null)
  const ptsLoadedRef = useRef(false)
  const hasTableRef = useRef(false)
  const initialSnappedRef = useRef(false)
  const selfSeekRef = useRef(false)
  const suppressPauseSnapRef = useRef(false)
  const seekSeqRef = useRef(0)          // 古い rVFC callback を無効化するシーケンス番号
  const displayedSecRef = useRef(0)    // rVFC が確認した実表示フレーム時刻
  const mountedRef = useRef(true)      // アンマウント後の setState を防ぐ
  const posRef = useRef(0)
  // コマ表の取得が終わるまでに押されたコマ送りの正味の量（ビューアの pendingSteps と同じ）。
  const pendingStepsRef = useRef(0)
  const dragInSecRef = useRef(0)
  const dragOutSecRef = useRef(0)
  const inDimRef = useRef<HTMLDivElement>(null)
  const outDimRef = useRef<HTMLDivElement>(null)
  const inHandleRef = useRef<HTMLDivElement>(null)
  const outHandleRef = useRef<HTMLDivElement>(null)
  const inTimeRef = useRef<HTMLSpanElement>(null)
  const outTimeRef = useRef<HTMLSpanElement>(null)
  const selRangeRef = useRef<HTMLSpanElement>(null)
  const selBorderRef = useRef<HTMLDivElement>(null)
  const inTabRef = useRef<HTMLDivElement>(null)
  const outTabRef = useRef<HTMLDivElement>(null)

  const [dur, setDur] = useState(() => safeDur(image.duration))
  const [inSec, setInSec] = useState(0)
  const [outSec, setOutSec] = useState(() => safeDur(image.duration))
  const [trimming, setTrimming] = useState(false)
  // 保存するクリップに音声を入れるか。通話の声などが入った録画から音だけ外すため。
  const [removeAudio, setRemoveAudio] = useState(false)
  // トリミングの進み具合。null は走っていない状態。
  const [trimProgress, setTrimProgress] = useState<TrimProgress | null>(null)
  const [showCloseConfirm, setShowCloseConfirm] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [clipFrames, setClipFrames] = useState<ClipFrames | null>(null)
  const framePts = clipFrames?.pts ?? EMPTY_PTS
  // 1 コマずつの長さ（録画ファイル側の実測）。**シーク先を出すためだけに持つ。**
  // pts だけで中央を狙うと、抜けをまたぐ場所で別の絵に着く（frameTable.ts の frameSeekTarget を参照）。
  const frameDurs = clipFrames?.dur
  const [ptsLoading, setPtsLoading] = useState(true)
  const [ptsError, setPtsError] = useState(false)
  const [stripUrl, setStripUrl] = useState<string | null>(null)
  const [playing, setPlaying] = useState(false)
  const previewVolume = usePreviewVolume(videoRef, image.id)

  // フレームテーブルが使えるか
  const hasTable = framePts.length > 0
  // IN/OUT が表の何行目か。**時刻だけでは決まらない**——撮り逃したコマは直前のコマと
  // 同じ時刻で並ぶ（ipc-video.ts の buildClipFrames）ので、時刻から引くと必ずその並びの
  // 最後の行になり、−1f が撮り逃しの所で止まって戻れなかった。
  const [inRow, setInRow] = useState(-1)
  const [outRow, setOutRow] = useState(-1)
  const playRowRef = useRef(-1)  // 再生位置の行（同じ理由）
  const rowAt = (row: number, sec: number): number => boundaryRow(framePts, row, sec)
  const inIdx = hasTable ? rowAt(inRow, inSec) : -1
  const outIdx = hasTable ? rowAt(outRow, outSec) : -1

  // ffmpeg に渡す終端時刻: OUT フレームの次フレーム開始時刻（OUT含む）
  const exportOutSec = exportOutOf(outSec)

  // フレームテーブルが無いときの刻み幅。クリップの実際の fps（image.fps）、分からなければ 24。
  const fps = Math.max(1, image.fps ?? 24)
  const step = 1 / fps  // rVFC フォールバック用

  const canTrim = !ptsLoading && exportOutSec - inSec >= MIN_TRIM_SECONDS && dur > 0

  const updatePosRef = useLatestRef(updatePos)

  // トリム画面を開いたらフレーム時刻テーブルを生成
  useEffect(() => {
    let canceled = false
    setPtsLoading(true)
    setPtsError(false)
    ptsLoadedRef.current = false
    hasTableRef.current = false
    initialSnappedRef.current = false
    playRowRef.current = -1
    window.api.getClipFrames(image.id)
      .then((frames) => {
        if (canceled) return
        const { pts, dur: frameDur } = frames
        setClipFrames(frames)
        ptsLoadedRef.current = true
        if (pts.length === 0) {
          setPtsError(true)
        } else {
          // 一時停止中は素材のコマが増えない。録画ファイルに残っている両端を
          // 表の範囲へ切り詰めない。FFmpeg の終了は排他的なので末尾の実測 PTS も含める。
          const first = frames.filePtsRange?.[0] ?? pts[0]
          const last = frames.filePtsRange?.[1] ?? pts[pts.length - 1]
          const nextDur = Math.max(pts[pts.length - 1] + 1 / fps, last + 0.001)
          hasTableRef.current = true
          setInSec(first)
          setOutSec(pts[pts.length - 1])
          setInRow(0)
          setOutRow(pts.length - 1)
          setDur(nextDur)
          // 開いた直後は録画の先頭を表示する。保留中のコマ送りがあるときは
          // 直後の effect で 0 行目を起点に動かすため、ここでは位置だけ 0 行目に合わせる。
          const v = videoRef.current
          if (pendingStepsRef.current === 0 && playRowRef.current < 0) {
            playRowRef.current = 0
            displayedSecRef.current = first
            updatePosRef.current(first, nextDur)
            if (v && v.paused && !draggingRef.current) {
              const target = first < pts[0] ? first : frameSeekSec({ pts, dur: frameDur }, 0, 1 / fps, nextDur)
              if (Math.abs(v.currentTime - target) > FRAME_EPS) {
                selfSeekRef.current = true
                seekSeqRef.current += 1
                v.currentTime = target
              }
              if (v.readyState >= 2) initialSnappedRef.current = true
            }
          } else if (playRowRef.current < 0) {
            playRowRef.current = 0
            displayedSecRef.current = pts[0]
          }
        }
      })
      .catch(() => {
        if (canceled) return
        ptsLoadedRef.current = true
        setPtsError(true)
      })
      .finally(() => { if (!canceled) setPtsLoading(false) })
    return () => { canceled = true }
  }, [image.id, fps, updatePosRef])

  useEffect(() => {
    window.api.getTimelineStrip(image.id, 15)
      .then((b64) => { if (b64 && mountedRef.current) setStripUrl(`data:image/jpeg;base64,${b64}`) })
      .catch(() => {})
  }, [image.id])

  // アンマウント時に進行中の rVFC / timeout callback の setState を無効化する
  useEffect(() => {
    mountedRef.current = true
    return () => { mountedRef.current = false }
  }, [])

  // 再生は IN/OUT 区間に閉じ込め、末尾まで来たら IN へ戻して繰り返す。
  // トリム画面の再生は「切り出す範囲を確かめる」ためのものなので、範囲外まで流れていく
  // 全尺再生では用をなさない。区間を繰り返し見られると、境界を 1 コマ動かした結果が
  // そのまま次の周回で確認できる。
  //
  // 監視は rVFC で行う（timeupdate は約 4Hz でしか発火せず、OUT を最大 250ms 分
  // 超えてから戻ることになり、切り出さないはずのコマが見えてしまう）。
  // 停止中の移動は制限しない（コマ送りやタイムラインクリックで範囲外を確認することは
  // あるため、閉じ込めるのは再生中だけにする）。
  // コマごとの位置の書き込みは、呼ぶ時点の最新を使う（updatePos は下で宣言）。
  useEffect(() => {
    const v = videoRef.current
    if (!v || !playing) return
    const stop = watchVideoFrames(v, (meta) => {
      if (v.paused || v.seeking) return
      if (meta.mediaTime >= exportOutSec - FRAME_EPS) {
        selfSeekRef.current = true
        v.currentTime = inSec
        displayedSecRef.current = inSec
        if (hasTable) playRowRef.current = inIdx
        updatePosRef.current(inSec)
      } else {
        // 止めた後のコマ送りと IN/OUT 指定はここから動く。書かないと、再生を始めた位置から動いてしまう。
        displayedSecRef.current = meta.mediaTime
        if (hasTable) playRowRef.current = findFrameIdx(framePts, meta.mediaTime)
        updatePosRef.current(meta.mediaTime)
      }
    })
    return stop ?? undefined
  }, [playing, inSec, inIdx, exportOutSec, dur, hasTable, framePts, updatePosRef])

  function updatePos(t: number, totalDur = dur): void {
    posRef.current = t
    if (playheadRef.current && totalDur > 0) playheadRef.current.style.left = `${(t / totalDur) * 100}%`
    if (vcTimeLabelRef.current) vcTimeLabelRef.current.textContent = `${fmtTime(t)} / ${fmtTime(totalDur)}`
  }

  // OUT に選んだフレームの「終わり」の時刻（trimBounds.ts）。OUT はそのフレームを含むので、帯やマーカーも
  // ここまで塗る。開始時刻で描くと、末尾のフレームを選んでも 1 コマ分だけ右端に届かない。
  function exportOutOf(outS: number): number {
    return hasTable ? trimEndSec(framePts, dur, outS) : outS
  }

  function updateSelRangeUI(inS: number, outS: number): void {
    if (!selRangeRef.current) return
    const expOut = exportOutOf(outS)
    selRangeRef.current.textContent = t('trim.selection', { seconds: (expOut - inS).toFixed(2) })
  }

  function updateSelBorder(inP: string, outP: string): void {
    if (selBorderRef.current) {
      selBorderRef.current.style.left = inP
      selBorderRef.current.style.width = `calc(${outP} - ${inP})`
    }
  }

  function updateInUI(sec: number): void {
    const p = dur > 0 ? `${(sec / dur) * 100}%` : '0%'
    const outP = dur > 0 ? `${(exportOutOf(dragOutSecRef.current) / dur) * 100}%` : '0%'
    if (inDimRef.current) inDimRef.current.style.width = p
    if (inHandleRef.current) inHandleRef.current.style.left = p
    if (inTabRef.current) inTabRef.current.style.left = p
    if (inTimeRef.current) inTimeRef.current.textContent = fmtTime(sec)
    updateSelBorder(p, outP)
    updateSelRangeUI(sec, dragOutSecRef.current)
  }

  function updateOutUI(sec: number): void {
    const p = dur > 0 ? `${(exportOutOf(sec) / dur) * 100}%` : '0%'
    const inP = dur > 0 ? `${(dragInSecRef.current / dur) * 100}%` : '0%'
    if (outDimRef.current) outDimRef.current.style.left = p
    if (outHandleRef.current) outHandleRef.current.style.left = p
    if (outTabRef.current) outTabRef.current.style.left = p
    if (outTimeRef.current) outTimeRef.current.textContent = fmtTime(sec)
    updateSelBorder(inP, p)
    updateSelRangeUI(dragInSecRef.current, sec)
  }

  // 流れていた動画の、いま映っている絵の時刻（表が無いフォールバック用）。
  function playedSec(v: HTMLVideoElement): number {
    const shown = displayedSecRef.current
    return supportsVideoFrameCallback(v) && Math.abs(shown - v.currentTime) < step ? shown : v.currentTime
  }

  // 再生が止まったときに居るべき表の行（ビューアの useFramePosition.playbackStopped と同じ規則）。
  // 追っていた行が再生位置と 1 行以内なら映っていた方を使い、2 行以上離れていれば再生位置から引き直す。
  function stoppedRow(v: HTMLVideoElement): number {
    const timeIdx = findFrameIdx(framePts, v.currentTime)
    if (!supportsVideoFrameCallback(v) || playRowRef.current < 0) return timeIdx
    return Math.abs(playRowRef.current - timeIdx) <= 1 ? playRowRef.current : timeIdx
  }

  // handlePause 側の自動スナップを走らせずに一時停止する（呼び出し側が直後に行を確定するとき用）。
  function pauseWithoutSnap(v: HTMLVideoElement): void {
    if (v.paused) return
    suppressPauseSnapRef.current = true
    // pause イベントは pause() が戻った後にも届く。イベントを受け取るまで保持する。
    v.pause()
  }

  // 表の idx 行に居ることにし、違う絵が出ていればその行の絵へ寄せる。
  function restOnRow(v: HTMLVideoElement, idx: number): void {
    playRowRef.current = idx
    displayedSecRef.current = framePts[idx]
    updatePos(framePts[idx])
    const target = seekSecOf(idx)
    if (Math.abs(v.currentTime - target) > FRAME_EPS) {
      selfSeekRef.current = true
      seekSeqRef.current += 1
      v.currentTime = target
    }
  }

  // 素材の行がない位置では、録画時刻へ絵と再生ヘッドを揃える。
  function restOnSec(v: HTMLVideoElement | null, sec: number): void {
    const clamped = Math.max(0, Math.min(dur > 0 ? dur : sec, sec))
    displayedSecRef.current = clamped
    updatePos(clamped)
    if (v && Math.abs(v.currentTime - clamped) > FRAME_EPS) {
      selfSeekRef.current = true
      seekSeqRef.current += 1
      v.currentTime = clamped
    }
  }

  // 「開始にする」「終了にする」で使う今の表の行（流れていれば止める）。
  // **押した時点で決め、映った知らせを待たない。** 以前は最大 200ms 待っていて、その間にコマ送りすると
  // 「追い越された」とみなして、指定したことが黙って取り消されていた。
  function stopAtCurrentRow(): number {
    const v = videoRef.current
    if (!v) return rowAt(playRowRef.current, posRef.current)
    seekSeqRef.current += 1
    if (v.paused) return rowAt(playRowRef.current, displayedSecRef.current)
    const idx = stoppedRow(v)
    pauseWithoutSnap(v)
    setPlaying(false)
    return idx
  }

  // 表が無いフォールバック時の現在位置取得（流れていれば止める）。
  function stopAtCurrentSecFallback(): number {
    const v = videoRef.current
    if (!v) return posRef.current
    seekSeqRef.current += 1
    if (v.paused) return v.currentTime
    const sec = playedSec(v)
    pauseWithoutSnap(v)
    setPlaying(false)
    return sec
  }

  // 再生 / 一時停止。**入口を 1 つにする**——以前は Space・映像クリック・バーのボタンの
  // 3 か所が同じことを書いていて、片方だけ直す食い違いが出る形だった。
  //
  // **範囲の外から流し始めない。** 再生は「切り出す範囲を確かめる」ためのものなので、
  // IN より手前や OUT より後ろで押したときは IN へ着けてから流す。以前は OUT 側しか
  // 見ていなかったため、最初の一周だけ切り捨てる区間が混ざって見えていた。
  function togglePlayback(): void {
    const v = videoRef.current
    if (!v) return
    if (!v.paused) { v.pause(); return }
    if (v.currentTime < inSec - FRAME_EPS || v.currentTime >= exportOutSec - FRAME_EPS) {
      seekSeqRef.current += 1
      selfSeekRef.current = true
      v.currentTime = Math.max(0, Math.min(dur, inSec))
      displayedSecRef.current = inSec
      if (hasTable) playRowRef.current = inIdx
      updatePos(inSec)
    }
    void v.play()
  }

  // 表の idx 行の絵を映し、再生位置の線をその行へ置く（コマ送り 3 種の共通の後半）。
  function showRow(idx: number): void {
    const v = videoRef.current
    if (v) {
      pauseWithoutSnap(v)
      setPlaying(false)
      seekSeqRef.current += 1
      selfSeekRef.current = true
      v.currentTime = seekSecOf(idx)
      displayedSecRef.current = framePts[idx]
    }
    playRowRef.current = idx
    updatePos(framePts[idx])
  }

  function outsideSourceRows(sec: number): boolean {
    if (!clipFrames?.filePtsRange || !hasTable) return false
    return sec < framePts[0] - FRAME_EPS ||
      (clipFrames.filePtsRange[1] > framePts[framePts.length - 1] + step &&
        sec >= framePts[framePts.length - 1] + step)
  }

  // 再生中はコマ表に使わない絵も流れる。止めたときは IN/OUT の選択と同じ行を映す。
  // コマ送りやマーカー移動が先にシークを始めた場合は、その行を優先する。
  function handlePause(): void {
    setPlaying(false)
    if (suppressPauseSnapRef.current) {
      suppressPauseSnapRef.current = false
      return
    }
    const v = videoRef.current
    if (!v || !v.paused || v.seeking || v.ended || !hasTable || draggingRef.current) return
    if (outsideSourceRows(v.currentTime)) restOnSec(v, v.currentTime)
    else restOnRow(v, stoppedRow(v))
  }

  // 開始・終了を 1 コマずつ動かす。**抜けでは止まらない**（切れる場所は絵のある行だけ。frameStep.ts）。
  // 開始は終了より 1 行前まで、終了は開始より 1 行後ろまで。
  function stepIn(dir: number): void {
    if (hasTable) {
      // 先頭の停止区間を外した後も、逆の操作で録画の先頭まで戻せるようにする。
      if (dir < 0 && inIdx === 0 && defaultInSec < framePts[0]) {
        if (videoRef.current) pauseWithoutSnap(videoRef.current)
        setPlaying(false)
        playRowRef.current = 0
        restOnSec(videoRef.current, defaultInSec)
        setInSec(defaultInSec)
        setInRow(0)
        return
      }
      const idx = inSec < framePts[0] ? -1 : inIdx
      const targetIdx = stepFramePos({ idx, gap: 0 }, dir, framePts.length, { hi: outIdx - 1 }).idx
      showRow(targetIdx)
      setInSec(framePts[targetIdx])
      setInRow(targetIdx)
    } else {
      stepBoundaryRvfc(dir, 'in')
    }
  }

  function stepOut(dir: number): void {
    if (hasTable) {
      if (framePts.length === 1) return
      const targetIdx = stepFramePos({ idx: outIdx, gap: 0 }, dir, framePts.length, { lo: inIdx + 1 }).idx
      showRow(targetIdx)
      setOutSec(framePts[targetIdx])
      setOutRow(targetIdx)
    } else {
      stepBoundaryRvfc(dir, 'out')
    }
  }

  // 表が無いときの開始・終了のコマ送り。**ここだけは frameStep.ts を使わない**——開始・終了には
  // コマの頭の時刻が要る（ffmpeg は開始時刻より前に始まるコマを捨てる）。表が無いとコマの頭は
  // 分からないので、隣のコマの中へシークし、実際に映ったコマの時刻（rVFC の mediaTime）を取る。
  // 今の値は前回映ったコマの頭（初めは 0 か動画の終わり）なので、+1.5 / −0.5 コマで隣のコマの中に入る。
  // ビューアの fps 換算（estimatedStepTarget）は今の値がコマの真ん中にあるときの計算で、ここには合わない。
  function stepBoundaryRvfc(dir: number, kind: 'in' | 'out'): void {
    const v = videoRef.current
    if (!v) return
    pauseWithoutSnap(v)
    setPlaying(false)
    seekSeqRef.current += 1
    const seq = seekSeqRef.current
    const cur = kind === 'in' ? inSec : outSec
    const lo = kind === 'in' ? 0 : inSec + step
    const hi = kind === 'in' ? outSec - step : dur || cur
    const apply = (t: number): void => {
      const clamped = Math.max(lo, Math.min(t, hi))
      if (kind === 'in') setInSec(clamped)
      else setOutSec(clamped)
      restOnSec(v, clamped)
    }
    if (supportsVideoFrameCallback(v)) {
      const target = Math.max(0, Math.min(dir > 0 ? cur + step * 1.5 : cur - step * 0.5, dur || 1e9))
      selfSeekRef.current = true
      v.currentTime = target
      onNextVideoFrame(v, (meta) => {
        if (!mountedRef.current || seekSeqRef.current !== seq) return
        apply(meta.mediaTime)
      })
    } else {
      const t = Math.max(lo, Math.min(cur + dir * step, hi))
      apply(t)
    }
  }

  function setCurrentAsIn(): void {
    if (ptsLoading) return
    if (hasTable) {
      const idx = inRowWithin(stopAtCurrentRow(), outIdx)
      setInSec(framePts[idx])
      setInRow(idx)
      // 指定可能範囲へ補正された場合も含め、実際に設定されたコマの絵を表示する。
      if (videoRef.current) restOnRow(videoRef.current, idx)
    } else {
      const sec = stopAtCurrentSecFallback()
      const next = Math.max(0, Math.min(sec, outSec - step))
      setInSec(next)
      restOnSec(videoRef.current, next)
    }
  }

  function setCurrentAsOut(): void {
    if (ptsLoading) return
    if (hasTable) {
      const idx = outRowWithin(stopAtCurrentRow(), inIdx, framePts.length)
      setOutSec(framePts[idx])
      setOutRow(idx)
      // 指定可能範囲へ補正された場合も含め、実際に設定されたコマの絵を表示する。
      if (videoRef.current) restOnRow(videoRef.current, idx)
    } else {
      const sec = stopAtCurrentSecFallback()
      const maxSec = dur > 0 ? dur : sec
      const next = Math.min(maxSec, Math.max(sec, inSec + step))
      setOutSec(next)
      restOnSec(videoRef.current, next)
    }
  }

  // IN/OUT が録画全体の初期範囲から変わっているか。
  // 変わっている状態で Esc/✕ を押すと確認ダイアログを挟む（下の requestClose 参照）。
  const defaultInSec = clipFrames?.filePtsRange?.[0] ?? framePts[0] ?? 0
  const defaultOutSec = hasTable ? framePts[framePts.length - 1] : dur
  // 行も見る。撮り逃しの並びの中で動かしただけだと時刻は変わらない。
  const boundaryChanged = Math.abs(inSec - defaultInSec) > FRAME_EPS || Math.abs(outSec - defaultOutSec) > FRAME_EPS
    || (hasTable && (inIdx !== 0 || outIdx !== framePts.length - 1))

  function requestClose(): void {
    if (boundaryChanged || removeAudio) setShowCloseConfirm(true)
    else onClose()
  }

  // 再生位置のコマ送り。フレームテーブルがあれば実 PTS を辿り、無ければ fps 換算で動かす。
  function stepPlayhead(dir: number): void {
    const v = videoRef.current
    if (!v) return
    // **コマ表の取得中は推定の刻みへ落とさず保留する**（ビューアのコマ送りと同じ）。
    // 実測は数百ms 後に必ず来るのに、その間だけ fps 換算で動かすと、開いた直後の 1〜2 手
    // だけ素材のコマと無関係な位置へ飛ぶ。開いてすぐ押すのは普通の操作なので待つ方が正しい。
    // **押した手は捨てずに溜める**——握り潰すと「押したのに動かない」で終わる。
    if (ptsLoading) {
      pauseWithoutSnap(v)
      setPlaying(false)
      pendingStepsRef.current = addPendingStep(pendingStepsRef.current, dir)
      return
    }
    if (hasTable) {
      const sec = v.paused ? displayedSecRef.current : v.currentTime
      const curIdx = outsideSourceRows(sec) ? (sec < framePts[0] ? -1 : framePts.length)
        : v.paused ? rowAt(playRowRef.current, displayedSecRef.current) : stoppedRow(v)
      showRow(stepFramePos({ idx: curIdx, gap: 0 }, dir, framePts.length, {}).idx)
    } else {
      pauseWithoutSnap(v)
      setPlaying(false)
      // 表が無いときはビューアと同じ fps 換算（今いるコマを数えて、dir 先のコマの真ん中へ）。
      const target = estimatedStepTarget(v.currentTime || 0, step, dir, dur)
      restOnSec(v, target)
    }
  }

  // キーボードショートカット — document で処理し window への伝搬を遮断する
  // ref-delegation: ハンドラ本体は毎レンダー更新、addEventListener は初回のみ
  const keyHandlerRef = useRef<(e: KeyboardEvent) => void>(() => {})
  keyHandlerRef.current = (e: KeyboardEvent): void => {
    e.stopPropagation()
    if (e.key === 'Escape') { if (!trimming) requestClose(); return }
    if (trimming) return
    // コマ送りは , / . のみ。ビューア（Viewer）・ブラウザ拡張・動画編集ソフトの慣習と同じで、
    // 画面ごとに違うキーを覚えずに済む。以前ここだけ Shift+←/→ も受けていたが、拡張側を
    // , / . へ移したので役目が終わった。
    // 入力欄でだけ譲る。**ボタンは除外しない**——−1f や「ここを開始位置に設定」を押すと
    // フォーカスがそのボタンに残るので、除外すると「一度ボタンを押したあとだけキーが死ぬ」
    // ことになる。押した本人にはフォーカスの場所が見えないため、原因の分からない不発になる。
    // 以前はここが , / . だけ除外なしで、Space と I / O だけがボタンで死んでいた
    // （同じ画面でキーごとに挙動が違う状態）。
    //
    // Space はフォーカスの残ったボタンをブラウザが押し直すが、下の preventDefault が
    // それも同時に止めるので、二重に効くことはない（ビューアが元からこの形）。
    if (isEditingTarget(e.target)) return
    const isStepBack = e.key === ',' || (!e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && e.code === 'Comma')
    const isStepFwd = e.key === '.' || (!e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && e.code === 'Period')
    if (isStepBack || isStepFwd) {
      e.preventDefault()
      stepPlayhead(isStepFwd ? 1 : -1)
      return
    }
    switch (e.key) {
      case 'i': case 'I': e.preventDefault(); setCurrentAsIn(); break
      case 'o': case 'O': e.preventDefault(); setCurrentAsOut(); break
      case ' ':
        e.preventDefault()
        togglePlayback()
        break
      // ビューアと同じ M。**画面ごとに違うキーを覚えさせない**（, / . を揃えたのと同じ理由）。
      case 'm': case 'M': {
        e.preventDefault()
        const v = videoRef.current
        if (v) v.muted = !v.muted
        break
      }
    }
  }

  useEffect(() => {
    const handler = (e: KeyboardEvent): void => keyHandlerRef.current(e)
    document.addEventListener('keydown', handler)
    return () => document.removeEventListener('keydown', handler)
  }, [])

  // 表の取得が終わったら、保留していたコマ送りをまとめて動かす。
  // **取得に失敗したときも動かす**——そこでは推定の刻みしか無いが、押した手を握り潰さない
  // 方を採る（ビューアの settle と同じ判断）。
  // 走らせるのは ptsLoading が変わったときだけ。stepPlayhead は取得後の framePts を掴んだ最新の版を呼ぶ。
  const stepPlayheadRef = useLatestRef(stepPlayhead)
  useEffect(() => {
    if (ptsLoading) return
    const pending = pendingStepsRef.current
    pendingStepsRef.current = 0
    if (pending !== 0) stepPlayheadRef.current(pending)
  }, [ptsLoading, stepPlayheadRef])

  // ネイティブシーク（video controls や外部操作）後に displayedSecRef と表示行を更新する。
  // 自分のシーク完了時に rVFC の微小差で保持中の行（特に撮り逃し並び）を壊さないよう読み飛ばす。
  function handleSeeked(): void {
    const v = videoRef.current
    if (!v || v.seeking) return
    if (selfSeekRef.current) {
      selfSeekRef.current = false
      return
    }
    // 知らせが届く前に別の所へ動かしていたら捨てる（動かす前の絵の時刻で、今の位置を書き戻さない）。
    const seq = seekSeqRef.current
    onNextVideoFrame(v, (meta) => {
      if (!mountedRef.current || seekSeqRef.current !== seq) return
      displayedSecRef.current = meta.mediaTime
      if (hasTable && v.paused && !draggingRef.current) {
        restOnRow(v, findFrameIdx(framePts, meta.mediaTime))
      }
    })
  }

  // idx 番目のコマを**確実に映す**ためのシーク先。
  //
  // **コマの開始時刻ちょうどは狙わない。** 丸めやデコーダの解釈差で 1 つ手前のコマに
  // 着地することがあり、そうなると f{N} と出ている番号と映っている絵が食い違う。
  // ここは切る場所を絵で決める画面なので、番号だけ合っていても意味が無い。
  // 表示区間の中央を狙えば必ずそのコマに入る（frameTable.ts の frameSeekTarget の注記。
  // ビューアのコマ送りも同じ狙い方をしている）。
  //
  // **再生ヘッドや IN/OUT の値には使わない**——あちらはコマの開始時刻そのものが正しい。
  // ここで返すのは「そのコマを映すために video へ渡す時刻」だけ。計算はビューアと同じ frameSeekSec。
  function seekSecOf(idx: number): number {
    return frameSeekSec({ pts: framePts, dur: frameDurs }, idx, step, dur)
  }

  // タイムライン上の秒数→近い方のコマの頭（trimBounds.ts）
  function snapToPts(sec: number): number {
    return hasTable ? snapToFrameStart(framePts, sec) : sec
  }

  function handleTimelineClick(e: React.MouseEvent<HTMLDivElement>): void {
    if (!timelineRef.current || dur === 0) return
    const rect = timelineRef.current.getBoundingClientRect()
    const ratio = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width))
    const raw = ratio * dur
    const sec = outsideSourceRows(raw) ? raw : snapToPts(raw)
    if (hasTable && !outsideSourceRows(raw)) {
      showRow(findFrameIdx(framePts, sec))
    } else {
      if (videoRef.current) {
        pauseWithoutSnap(videoRef.current)
        setPlaying(false)
      }
      restOnSec(videoRef.current, sec)
    }
  }

  // IN/OUT マーカードラッグ — mousedown 時に直接リスナー登録して mouseup 取りこぼしを防ぐ
  const draggingRef = useRef(false)

  function startDrag(kind: 'in' | 'out', e: React.MouseEvent): void {
    e.preventDefault()
    e.stopPropagation()
    const wasPlaying = Boolean(videoRef.current && !videoRef.current.paused)
    draggingRef.current = true
    if (videoRef.current) {
      pauseWithoutSnap(videoRef.current)
      setPlaying(false)
    }
    document.body.style.userSelect = 'none'

    dragInSecRef.current = inSec
    dragOutSecRef.current = outSec
    const curOutIdx = outIdx
    const curInIdx = inIdx
    const curOutSec = outSec
    const curInSec = inSec
    let dragRow = kind === 'in' ? curInIdx : curOutIdx
    let moved = false
    // タイムラインのクリックと同じく、映るのを待たずに位置を書く。
    const moveTo = (sec: number): void => {
      moved = true
      seekSeqRef.current += 1
      selfSeekRef.current = true
      displayedSecRef.current = sec
      updatePos(sec)
    }

    function onMove(ev: MouseEvent): void {
      if (!timelineRef.current || dur === 0) return
      const rect = timelineRef.current.getBoundingClientRect()
      const ratio = Math.max(0, Math.min(1, (ev.clientX - rect.left) / rect.width))
      const raw = ratio * dur
      // 掴んでいる間も、映すのは「そのコマの表示区間の中央」にする（seekSecOf の注記）。
      // ドラッグ中こそ絵を見ながら境目を決めているので、1 つ手前が映ると見誤る。
      const idx = hasTable
        ? (kind === 'in'
            ? inRowWithin(findFrameIdx(framePts, snapToPts(raw)), curOutIdx)
            : outRowWithin(findFrameIdx(framePts, snapToPts(raw)), curInIdx, framePts.length))
        : -1
      if (hasTable) { dragRow = idx; playRowRef.current = idx }
      if (kind === 'in') {
        const beforeTable = hasTable && raw < framePts[0]
        const sec = beforeTable ? defaultInSec : hasTable ? framePts[idx] : Math.max(0, Math.min(raw, curOutSec - step))
        dragInSecRef.current = sec
        updateInUI(sec)
        moveTo(sec)
        if (videoRef.current) {
          videoRef.current.currentTime = hasTable && !beforeTable ? seekSecOf(idx) : Math.max(0, Math.min(dur, sec))
        }
      } else {
        const sec = hasTable ? framePts[idx] : Math.max(curInSec + step, Math.min(raw, dur))
        dragOutSecRef.current = sec
        updateOutUI(sec)
        moveTo(sec)
        if (videoRef.current) {
          videoRef.current.currentTime = hasTable ? seekSecOf(idx) : Math.max(0, Math.min(dur, sec))
        }
      }
    }

    function onUp(): void {
      draggingRef.current = false
      document.body.style.userSelect = ''
      window.removeEventListener('mousemove', onMove)
      window.removeEventListener('mouseup', onUp)
      if (!moved && wasPlaying && hasTable && videoRef.current) {
        restOnRow(videoRef.current, stoppedRow(videoRef.current))
      }
      if (kind === 'in') { setInSec(dragInSecRef.current); setInRow(dragRow) }
      else { setOutSec(dragOutSecRef.current); setOutRow(dragRow) }
    }

    window.addEventListener('mousemove', onMove)
    window.addEventListener('mouseup', onUp)
  }

  async function handleTrim(): Promise<void> {
    if (!canTrim || trimming) return
    // 焼き直しの間ずっと区間ループが回り続けて音も鳴っていた。押した意図は「これで切る」
    // なので、確かめる再生はそこで終わっている。
    videoRef.current?.pause()
    setTrimming(true)
    setTrimProgress({ ratio: 0, phase: 'encode' })
    setError(null)
    // 進み具合の購読は、走っている間だけ張る（閉じたあとに届いても捨てる）。
    const offProgress = window.api.onTrimProgress((p) => { if (mountedRef.current) setTrimProgress(p) })
    try {
      // Opus 音声付き WebM は映像の先頭が 0 秒とは限らない。全範囲かは画面上の選択で伝える。
      const result = await window.api.trimVideo(image.id, inSec, exportOutSec, removeAudio, !boundaryChanged)
      if (result.ok) {
        onTrimmed()
        onClose()
      } else {
        setError(result.error)
      }
    } catch (err) {
      setError(String(err))
    } finally {
      offProgress()
      setTrimming(false)
      setTrimProgress(null)
    }
  }

  const pct = (sec: number): string => dur > 0 ? `${(sec / dur) * 100}%` : '0%'
  const videoTitle = image.title ? image.title : fileName(image.filepath)

  // 外側クリックも Escape / ✕ と同じ道を通す。以前はここだけ「変更があれば何もしない」
  // だったため、IN/OUT を動かしたあとに枠外を押すと閉じも確認も出ず、黙って無反応になっていた。
  function handleOverlayClick(): void {
    if (!trimming) requestClose()
  }

  return (
    <div style={s.overlay} onClick={handleOverlayClick}>
      <div style={s.modal} onClick={(e) => e.stopPropagation()}>
        <div style={s.header}>
          <span style={s.fileTitle} title={videoTitle}>{videoTitle}</span>
          <button style={s.closeBtn} onClick={requestClose} disabled={trimming} title={t('action.close')}><XIcon size={16} /></button>
        </div>

        <div style={s.videoWrap}>
          <video
            ref={videoRef}
            src={mediaUrl(image.id)}
            style={s.video}
            onClick={togglePlayback}
            onLoadedMetadata={(e) => {
              const d = safeDur(e.currentTarget.duration)
              // コマ表で末尾フレーム + 1 コマへ詰めた全長を、遅れて届くコンテナ尺で上書きしない。
              if (!hasTableRef.current) setDur(d)
              if (!ptsLoadedRef.current) setOutSec(d)
            }}
            onLoadedData={(e) => {
              const v = e.currentTarget
              if (!hasTable || initialSnappedRef.current || !v.paused || draggingRef.current) return
              initialSnappedRef.current = true
              if (displayedSecRef.current < framePts[0]) return
              restOnRow(v, playRowRef.current >= 0 ? playRowRef.current : 0)
            }}
            onTimeUpdate={(e) => {
              // 白い線は「映っているコマの左の境目」に置く（IN/OUT の線と同じく境目を指す）。
              // **video の時刻をそのまま描かない**——コマ送りは絵を確実に映すためにコマの
              // 真ん中へシークする（seekSecOf）ので、ここで生の時刻を描くと、±1f で境目に
              // 置いた白い線がすぐ真ん中へ動き、IN/OUT の線と半コマずれて見えていた。
              const v = e.currentTarget
              if (v.seeking || draggingRef.current) return
              if (outsideSourceRows(v.currentTime)) {
                updatePos(v.currentTime)
              } else if (hasTable) {
                const idx = v.paused && playRowRef.current >= 0 ? playRowRef.current : findFrameIdx(framePts, v.currentTime)
                updatePos(framePts[idx])
              } else {
                updatePos(v.currentTime)
              }
            }}
            onSeeked={handleSeeked}
            onPlay={() => {
              setPlaying(true)
              // 流れ始めたら停止中の行記憶を捨てる（ビューアの forgetPosition と同じ）。
              playRowRef.current = -1
              // 停止中に範囲外へ動かしてから再生した場合は IN から始める
              // （そのまま流すと、切り出さない区間の再生から始まってしまう）。
              const v = videoRef.current
              if (!v) return
              if (v.currentTime < inSec - FRAME_EPS || v.currentTime >= exportOutSec - FRAME_EPS) {
                selfSeekRef.current = true
                v.currentTime = inSec
                displayedSecRef.current = inSec
                if (hasTable) playRowRef.current = inIdx
                updatePos(inSec)
              }
            }}
            onPause={handlePause}
            onEnded={(e) => {
              // 最終コマより先には rVFC が来ないため、末尾までの範囲は ended で戻す。
              const v = e.currentTarget
              if (!v.ended) return
              if (trimming || !canTrim || document.hidden) {
                setPlaying(false)
                if (hasTable) restOnRow(v, framePts.length - 1)
                return
              }
              selfSeekRef.current = true
              v.currentTime = inSec
              displayedSecRef.current = inSec
              if (hasTable) playRowRef.current = inIdx
              updatePos(inSec)
              void v.play().catch(() => setPlaying(false))
            }}
            onVolumeChange={previewVolume.onVolumeChange}
          />
          <ClipCautionOverlay frames={clipFrames} fps={image.fps} source={image.source} playing={playing} />
          <div style={{ ...vcBarStyle, position: 'absolute', bottom: 0, left: 0, right: 0 }}>
            <button style={vcBtnStyle} onClick={togglePlayback}>
              <PlayPauseIcon playing={playing} />
            </button>
            <div style={{ flex: 1 }} />
            {/* updatePos() が毎フレーム textContent を書き換える先。ref だけ作られて
                JSX に出ておらず、現在時刻がどこにも表示されていなかった。 */}
            <span ref={vcTimeLabelRef} style={vcTimeLabelStyle}>{fmtTime(posRef.current)} / {fmtTime(dur)}</span>
            <VolumeControl videoRef={videoRef} volume={previewVolume.volume} muted={previewVolume.muted} />
          </div>
        </div>

        <div style={s.timelineWrap}>
          {/* 保存する動画に音声を入れるか。PC の編集ソフトでトラックの消音がタイムラインの
              左端（トラックの頭）にあるのに倣う。外すと斜線入りの灰色になる。 */}
          <button
            style={{ ...s.audioTrackBtn, ...(removeAudio ? s.audioTrackBtnOff : {}) }}
            onClick={() => setRemoveAudio((v) => !v)}
            disabled={trimming}
            title={removeAudio ? t('trim.audioOffTitle') : t('trim.audioOnTitle')}
          >
            <span style={s.audioTrackIcon}><MuteIcon muted={removeAudio} /></span>
          </button>
          <div
            ref={timelineRef}
            style={s.timeline}
            onClick={handleTimelineClick}
            title={t('trim.seekHint')}
          >
            <div style={{ ...s.timelineStrip, ...(stripUrl ? { backgroundImage: `url(${stripUrl})`, backgroundSize: '100% 100%' } : {}) }}>
              {dur > 0 && (
                <>
                  <div ref={inDimRef} style={{ ...s.timelineDim, left: 0, width: pct(inSec) }} />
                  <div ref={outDimRef} style={{ ...s.timelineDim, left: pct(exportOutSec), right: 0 }} />
                </>
              )}
            </div>
            {dur > 0 && (
              <>
                <div ref={selBorderRef} style={{ ...s.selectionBorder, left: pct(inSec), width: `calc(${pct(exportOutSec)} - ${pct(inSec)})` }} />
                <div ref={inTabRef} style={{ ...s.handleTab, ...s.handleTabIn, left: pct(inSec) }}>
                  <span style={{ ...s.handleFlag, ...s.handleFlagIn }}>IN</span>
                </div>
                <div ref={outTabRef} style={{ ...s.handleTab, ...s.handleTabOut, left: pct(exportOutSec) }}>
                  <span style={{ ...s.handleFlag, ...s.handleFlagOut }}>OUT</span>
                </div>
                <div ref={inHandleRef} style={{ ...s.dragHandle, left: pct(inSec) }} onMouseDown={(e) => startDrag('in', e)} />
                <div ref={outHandleRef} style={{ ...s.dragHandle, left: pct(exportOutSec) }} onMouseDown={(e) => startDrag('out', e)} />
                <div ref={playheadRef} style={{ ...s.playhead, left: pct(posRef.current) }} />
              </>
            )}
          </div>
        </div>

        <div style={s.controls}>
          <div style={s.boundaryGrid}>
            {/* IN/OUT の 2 枚は同じグリッドテンプレート（boundaryCard）を共有する。
                左右カードで各列の幅が一致するので、バッジ・時刻・コマ送り・設定ボタンが
                横一列に揃う（列幅がボタン文言の長さで動かないよう setBtn は固定幅）。 */}
            <div style={s.boundaryCard}>
              <span style={{ ...s.badge, ...s.badgeIn }}>IN</span>
              <span ref={inTimeRef} style={s.time}>{fmtTime(inSec)}</span>
              <div style={s.stepper}>
                <button style={s.stepBtn} onClick={() => stepIn(-1)} disabled={ptsLoading}>−1f</button>
                <button style={{ ...s.stepBtn, ...s.stepBtnRight }} onClick={() => stepIn(+1)} disabled={ptsLoading}>+1f</button>
              </div>
              <button style={s.setBtn} onClick={setCurrentAsIn} disabled={ptsLoading}>{t('trim.setIn')}</button>
            </div>
            <div style={s.boundaryCard}>
              <span style={{ ...s.badge, ...s.badgeOut }}>OUT</span>
              <span ref={outTimeRef} style={s.time}>{fmtTime(outSec)}</span>
              <div style={s.stepper}>
                <button style={s.stepBtn} onClick={() => stepOut(-1)} disabled={ptsLoading}>−1f</button>
                <button style={{ ...s.stepBtn, ...s.stepBtnRight }} onClick={() => stepOut(+1)} disabled={ptsLoading}>+1f</button>
              </div>
              <button style={s.setBtn} onClick={setCurrentAsOut} disabled={ptsLoading}>{t('trim.setOut')}</button>
            </div>
          </div>
          <div style={s.infoRow}>
            <span ref={selRangeRef} style={s.duration}>
              {t('trim.selection', { seconds: (exportOutSec - inSec).toFixed(2) })}
            </span>
            {ptsLoading && <span style={s.ptsStatus}>{t('trim.analyzing')}</span>}
            {!ptsLoading && ptsError && <span style={s.ptsWarn}>{t('trim.analyzeFailed')}</span>}
            {/* 保存ボタンが灰色になる理由。**押せない状態を黙って出さない**——
                以前は範囲を詰めすぎると理由も出ずにボタンだけ死んでいた。 */}
            {!ptsLoading && dur > 0 && exportOutSec - inSec < MIN_TRIM_SECONDS && (
              <span style={s.ptsWarn}>{t('trim.tooShort', { seconds: MIN_TRIM_SECONDS })}</span>
            )}
            <span style={s.shortcutHint}>{t('trim.shortcutHint')}</span>
          </div>
          {error && <div style={s.errorMsg}>{t('trim.error', { message: trimErrorText(error, t) })}</div>}
        </div>

        <div style={s.footer}>
          <button style={s.cancelBtn} onClick={requestClose} disabled={trimming}>{t('action.cancel')}</button>
          <button
            style={{ ...s.trimBtn, ...(!canTrim || trimming ? s.trimDisabled : {}) }}
            onClick={handleTrim}
            disabled={!canTrim || trimming}
          >
            {!trimming
              ? t('trim.save')
              : trimProgress == null
                ? t('trim.working')
                : trimProgress.phase === 'finish'
                  ? t('trim.finishing')
                  : t('trim.workingPercent', { percent: String(Math.floor(trimProgress.ratio * 100)) })}
          </button>
        </div>
      </div>
      {showCloseConfirm && (
        <ConfirmDialog
          title={t('trim.discardTitle')}
          message={t('trim.discardMessage')}
          confirmLabel={t('action.close')}
          danger
          onConfirm={onClose}
          onClose={() => setShowCloseConfirm(false)}
        />
      )}
    </div>
  )
}
