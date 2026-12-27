// コマ送り・コマ再生の先読み。画面に出さない <video> を使い、前後の行の絵を先に作っておく。
//
// **1 コマごとに表の動画を飛ばしてから映すと、飛ぶのにかかる時間（キーフレームからの距離で 10〜60ms、
// 長い GOP の取り込み動画では 100〜300ms）がそのまま遅れや引っかかりになる。**
// 特に逆コマ送り（,）は毎回デコーダがリセットされて直前のキーフレームから引き直すため重い。
// ここは現在位置の前後（進行方向を厚めに）を解像度に応じたメモリ上限内で保持し、
// キャッシュ済みの行は 0ms で重ねて映す。
//
// 絵を作るシーク先は、表の動画を動かすのと同じ計算を呼ぶ側が渡す（targetOf）。表があれば frameSeekSec
// （frameStep.ts。.claude/rules/frames.md「シーク先はそのコマ自身の長さの中央」）、コマの時刻が分からなければ fps で数えた
// コマの真ん中（estimatedStepTarget と同じ）。同じファイルの同じ時刻なので、重ねた絵と、その下で表の動画が
// 映す絵は同じになる。

// コマ再生で先に作っておく行の数。1 コマ 0.1 秒でも、飛ぶ時間の長い所（〜60ms）が続いて追いつかれないだけの余裕。
export const PREFETCH_AHEAD = 8
// 先読みキャッシュの画素メモリ上限（200 MiB。4K で 6 コマ、8K で 1 コマ）。
export const MAX_CACHE_BYTES = 200 * 1024 * 1024
const MAX_CACHE_FRAMES = 32
// 1 枚作るのを待つ上限。超えたらその行は諦める（呼ぶ側は表の動画で映す）。
const CAPTURE_TIMEOUT_MS = 1500

export interface FramePrefetcherOptions {
  /** 並列で先読みする裏 <video> の数（既定 1。ビューアでは 2 で前後先読みを倍速化）。 */
  concurrency?: number
}

interface DecoderWorker {
  video: HTMLVideoElement
  ready: Promise<boolean>
  busy: boolean
}

export class FramePrefetcher {
  private readonly workers: DecoderWorker[] = []
  private readonly bitmaps = new Map<number, ImageBitmap>()
  private readonly inFlight = new Set<number>()
  private readonly waiting = new Map<number, Array<(bitmap: ImageBitmap | null) => void>>()
  private keep: Set<number> | null = null
  private queue: number[] = []
  private disposed = false

  constructor(
    src: string,
    private readonly targetOf: (row: number) => number,
    options?: FramePrefetcherOptions
  ) {
    const count = Math.max(1, Math.min(4, Math.floor(options?.concurrency ?? 1)))
    for (let i = 0; i < count; i++) {
      const v = document.createElement('video')
      v.muted = true
      v.preload = 'auto'
      v.src = src
      const ready = new Promise<boolean>((resolve) => {
        v.addEventListener('loadeddata', () => resolve(true), { once: true })
        v.addEventListener('error', () => resolve(false), { once: true })
      })
      this.workers.push({ video: v, ready, busy: false })
    }
  }

  /** キャッシュ済みの絵を同期で返す（手動コマ送りの 0ms 表示用）。無ければ null。 */
  peek(row: number): ImageBitmap | null {
    if (this.disposed) return null
    return this.bitmaps.get(row) ?? null
  }

  /**
   * すでに画面に映っている <video> の絵をそのままキャッシュへ取り込む（シーク不要）。
   * コマ送りで着いた絵を覚えておくと、1 コマ進んで戻る操作が即座に当たる。
   * 渡してよいのは row の絵のシーク先に居るときだけ（VideoPlayer.tsx の seedLanded）。
   */
  seed(row: number, video: HTMLVideoElement): void {
    if (this.disposed || this.bitmaps.has(row) || this.inFlight.has(row)) return
    if (video.seeking || video.readyState < 2 || !frameCacheBudget(video.videoWidth, video.videoHeight)) return
    this.inFlight.add(row)
    void this.seedFromVideo(row, video)
  }

  private async seedFromVideo(row: number, video: HTMLVideoElement): Promise<void> {
    let bitmap: ImageBitmap
    try {
      bitmap = await createImageBitmap(video)
    } catch {
      this.settle(row, null)
      return
    } finally {
      this.inFlight.delete(row)
    }
    if (this.disposed || this.bitmaps.has(row) || (this.keep !== null && !this.keep.has(row) && !this.waiting.has(row))) {
      bitmap.close()
      return
    }
    if (!this.storeBitmap(row, bitmap)) return
    this.queue = this.queue.filter((r) => r !== row)
    this.settle(row, bitmap)
  }

  // rows の絵を（まだ無ければ）作る。順番どおりに作る。範囲の外の絵は捨てる。
  want(rows: number[]): void {
    if (this.disposed) return
    const keep = new Set(rows)
    this.keep = keep
    // 先読み範囲が変わり、キューから消える行を待ち続けない。
    for (const row of this.waiting.keys()) {
      if (!keep.has(row) && !this.inFlight.has(row)) this.settle(row, null)
    }
    for (const [row, bitmap] of this.bitmaps) {
      if (!keep.has(row)) { bitmap.close(); this.bitmaps.delete(row) }
    }
    const nextQueue: number[] = []
    const seen = new Set<number>()
    for (const row of rows) {
      if (seen.has(row) || this.bitmaps.has(row) || this.inFlight.has(row)) continue
      seen.add(row)
      nextQueue.push(row)
    }
    this.queue = nextQueue
    this.pumpAll()
  }

  // row の絵。作り終わるまで待つ。作れなければ null。
  get(row: number): Promise<ImageBitmap | null> {
    const ready = this.bitmaps.get(row)
    if (ready) return Promise.resolve(ready)
    if (this.disposed) return Promise.resolve(null)
    if (this.keep) this.keep.add(row)
    return new Promise((resolve) => {
      const list = this.waiting.get(row) ?? []
      // loadeddata や画像生成の完了が来ないときも、表の動画で再生を続ける。
      const timer = setTimeout(() => this.settle(row, null), CAPTURE_TIMEOUT_MS)
      list.push((bitmap) => {
        clearTimeout(timer)
        resolve(bitmap)
      })
      this.waiting.set(row, list)
      if (!this.inFlight.has(row) && !this.queue.includes(row)) {
        this.queue.unshift(row)
        this.pumpAll()
      }
    })
  }

  dispose(): void {
    this.disposed = true
    this.keep = null
    this.queue = []
    this.inFlight.clear()
    for (const bitmap of this.bitmaps.values()) bitmap.close()
    this.bitmaps.clear()
    for (const list of this.waiting.values()) for (const resolve of list) resolve(null)
    this.waiting.clear()
    for (const worker of this.workers) {
      worker.video.removeAttribute('src')
      worker.video.load()
    }
  }

  private pumpAll(): void {
    if (this.disposed || this.queue.length === 0) return
    for (const worker of this.workers) {
      if (!worker.busy && this.queue.length > 0) void this.pumpWorker(worker)
    }
  }

  private async pumpWorker(worker: DecoderWorker): Promise<void> {
    if (worker.busy) return
    worker.busy = true
    try {
      if (!(await worker.ready)) {
        if (this.workers.every((w) => !w.busy || w === worker)) {
          // 最後のワーカーも読み込めなかったときだけ待ちを落とす。
          const allFailed = await Promise.all(this.workers.map((w) => w.ready))
          if (allFailed.every((ok) => !ok)) this.failAll()
        }
        return
      }
      while (!this.disposed && this.queue.length > 0) {
        const row = this.queue.shift()!
        if (this.bitmaps.has(row)) { this.settle(row, this.bitmaps.get(row)!); continue }
        if (this.inFlight.has(row)) continue
        this.inFlight.add(row)
        const bitmap = await this.capture(worker.video, row).catch(() => null)
        this.inFlight.delete(row)
        if (this.disposed) { bitmap?.close(); return }
        if (bitmap) {
          if (this.keep !== null && !this.keep.has(row) && !this.waiting.has(row)) {
            bitmap.close()
            continue
          }
          if (!this.storeBitmap(row, bitmap)) continue
        }
        this.settle(row, bitmap)
      }
    } finally {
      worker.busy = false
    }
  }

  private async capture(v: HTMLVideoElement, row: number): Promise<ImageBitmap | null> {
    const target = this.targetOf(row)
    const limit = isFinite(v.duration) ? v.duration : Number.MAX_SAFE_INTEGER
    const clamped = Math.max(0, Math.min(target, limit))
    if (Math.abs(v.currentTime - clamped) > 1e-6) {
      const seeked = new Promise<boolean>((resolve) => {
        const timer = setTimeout(() => { v.removeEventListener('seeked', done); resolve(false) }, CAPTURE_TIMEOUT_MS)
        function done(): void { clearTimeout(timer); resolve(true) }
        v.addEventListener('seeked', done, { once: true })
      })
      v.currentTime = clamped
      if (!(await seeked)) return null
    }
    try {
      return await createImageBitmap(v)
    } catch (err) {
      console.warn('[frame-play] prefetch capture failed', err)
      return null
    }
  }

  // 解像度の変化や範囲外から遅れて届く絵にも、実寸で上限を適用する。
  private storeBitmap(row: number, bitmap: ImageBitmap): boolean {
    let bytes = bitmap.width * bitmap.height * 4
    for (const cached of this.bitmaps.values()) bytes += cached.width * cached.height * 4
    if (bytes > MAX_CACHE_BYTES) {
      bitmap.close()
      this.settle(row, null)
      return false
    }
    this.bitmaps.set(row, bitmap)
    return true
  }

  private settle(row: number, bitmap: ImageBitmap | null): void {
    const list = this.waiting.get(row)
    if (!list) return
    this.waiting.delete(row)
    for (const resolve of list) resolve(bitmap)
  }

  private failAll(): void {
    this.queue = []
    for (const list of this.waiting.values()) for (const resolve of list) resolve(null)
    this.waiting.clear()
  }
}

// row の次から ahead 行ぶん（ループするなら頭へ回る）。コマ再生で、これから絵が要る行の並び。
export function rowsAhead(row: number, total: number, ahead: number, loop: boolean): number[] {
  const out: number[] = []
  for (let k = 1; k <= ahead; k++) {
    const next = row + k
    if (next < total) out.push(next)
    else if (loop && total > 0) out.push(next % total)
    else break
  }
  return out
}

/**
 * 映像の実解像度から、メモリ上限（MAX_CACHE_BYTES）に収まるキャッシュ枚数を決める。
 * 解像度未取得（0）のときは 1080p 相当を仮定して安全側に収める。
 */
export function frameCacheBudget(width: number, height: number): number {
  const w = width > 0 ? width : 1920
  const h = height > 0 ? height : 1080
  const bytesPerFrame = w * h * 4
  return Math.min(MAX_CACHE_FRAMES, Math.floor(MAX_CACHE_BYTES / bytesPerFrame))
}

/**
 * 現在行 row の前後でキャッシュしておく行の優先順リスト（row 自身は末尾に含めて捨てないようにする）。
 *
 * - dir > 0（正方向送り）: row+1, row-1 を最優先し、残りは前 70% / 後 30% で積む。
 * - dir < 0（逆方向送り）: row-1, row+1 を最優先し、残りは後 70% / 前 30% で積む。
 * - dir === 0（停止直後）: row-1, row+1, row-2, row+2 ... と均等に広げる。
 */
export function rowsAround(row: number, total: number, dir: number, budget: number): number[] {
  if (total <= 0 || budget <= 0) return []
  const clamped = Math.max(0, Math.min(row, total - 1))
  const neighborBudget = Math.max(0, budget - 1)
  const out: number[] = []
  const seen = new Set<number>([clamped])
  const pushIfValid = (idx: number): boolean => {
    if (idx < 0 || idx >= total || seen.has(idx) || out.length >= neighborBudget) return false
    seen.add(idx)
    out.push(idx)
    return true
  }

  if (dir === 0) {
    for (let d = 1; out.length < neighborBudget; d++) {
      const a = pushIfValid(clamped - d)
      const b = pushIfValid(clamped + d)
      if (!a && !b) break
    }
  } else {
    const primary = dir > 0 ? 1 : -1
    const secondary = -primary
    // 次の 1 手（同方向・反転とも）を最優先
    pushIfValid(clamped + primary)
    pushIfValid(clamped + secondary)
    const primaryTarget = Math.max(1, Math.round(neighborBudget * 0.7))
    for (let d = 2; d <= primaryTarget && out.length < neighborBudget; d++) {
      if (!pushIfValid(clamped + primary * d)) break
    }
    for (let d = 2; out.length < neighborBudget; d++) {
      if (!pushIfValid(clamped + secondary * d)) break
    }
    // 片側が端に当たって枠が余ったら、反対側へ伸ばして予算を使い切る
    for (let d = primaryTarget + 1; out.length < neighborBudget; d++) {
      if (!pushIfValid(clamped + primary * d)) break
    }
  }

  out.push(clamped)
  return out
}

/**
 * 先読み重ね合わせ用 <canvas> の位置・大きさ・拡大変換を <video> の実描画矩形に一致させる。
 * <canvas> の CSS object-fit: contain は環境によって縦位置がずれることがあるため、
 * <video> の表示枠と実解像度から contain 後の実描画矩形を直接計算して配置する。
 */
export function syncFrameOverlayGeometry(canvas: HTMLCanvasElement, video: HTMLVideoElement): void {
  const st = canvas.style
  const hasTransform = Boolean(video.style.transform)
  const parent = video.offsetParent as HTMLElement | null
  let baseLeft = video.offsetLeft
  let baseTop = video.offsetTop
  let boxW = video.offsetWidth
  let boxH = video.offsetHeight
  if (!hasTransform && parent) {
    const vRect = video.getBoundingClientRect()
    const pRect = parent.getBoundingClientRect()
    if (vRect.width > 0 && vRect.height > 0) {
      baseLeft = vRect.left - pRect.left
      baseTop = vRect.top - pRect.top
      boxW = vRect.width
      boxH = vRect.height
    }
  }
  const natW = video.videoWidth || canvas.width
  const natH = video.videoHeight || canvas.height
  let drawW = boxW
  let drawH = boxH
  if (natW > 0 && natH > 0 && boxW > 0 && boxH > 0) {
    if (natW / natH > boxW / boxH) {
      drawW = boxW
      drawH = (boxW * natH) / natW
    } else {
      drawH = boxH
      drawW = (boxH * natW) / natH
    }
  }
  st.left = `${baseLeft + (boxW - drawW) / 2}px`
  st.top = `${baseTop + (boxH - drawH) / 2}px`
  st.width = `${drawW}px`
  st.height = `${drawH}px`
  st.transform = video.style.transform
  st.transformOrigin = video.style.transformOrigin || 'center'
}

/** キャッシュ済みの絵を <video> の真上へ重ねて即座に映す。 */
export function drawFrameOverlay(canvas: HTMLCanvasElement, video: HTMLVideoElement, bitmap: ImageBitmap): void {
  const targetW = video.videoWidth || bitmap.width
  const targetH = video.videoHeight || bitmap.height
  if (canvas.width !== targetW) canvas.width = targetW
  if (canvas.height !== targetH) canvas.height = targetH
  const ctx = canvas.getContext('2d')
  if (ctx) {
    ctx.clearRect(0, 0, targetW, targetH)
    ctx.drawImage(bitmap, 0, 0, targetW, targetH)
  }
  syncFrameOverlayGeometry(canvas, video)
  canvas.style.visibility = 'visible'
}
