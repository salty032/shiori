// 素材のコマを追う部分（rVFC で「いまどのコマが出ているか」を測る）と、録画中にアプリへ送るコマ通知。
// 拡張の content_scripts は manifest.json の順に同じ isolated world で読み込まれ、関数と変数を共有する
// （分ける前は content.js 1 本だった。読み込んだ瞬間に動く処理は content.js の末尾に置く）。

// 自動検出時はフレーム間隔（秒, float）を直接保持し、整数fps丸めによる
// 23.976/29.97 などのドリフトを避ける
let measuredFrameDur = null
// コマ送りの探索が「隣り合うコマの間隔」として確定させた実測値（直近数手のリングバッファ）。
// 再生中の実測（上）が溜まっていない場面（読み込み直後・一時停止のまま操作）でも、1手目の探索で埋まる。
// 単一の永久最小値にすると VFR で一瞬短いコマを踏んだだけで以降ずっとシーク回数が増えるため、直近だけ見る。
let stepMeasuredDur = null
let stepFrameDiffs = []
let directStepCooldown = 0

// 実測フレーム間隔を採用するのに要るサンプル数。中央値を取るので外れ値1つは無害な一方、
// 溜まるまでは推定値（1/STEP_FALLBACK_FPS = 24fps）で動くため、60fps 素材だと刻みが 2.5 倍になる。
// 少ないほどその窓が短くなる（3サンプル＝24fpsで0.125秒・60fpsで0.05秒の再生）。
const MIN_FRAME_SAMPLES = 3

// rVFC で常時トラッキングする「現在表示中フレーム」の mediaTime（秒）。
// 再生中は毎フレーム更新され、一時停止した瞬間の値＝表示中フレームの開始時刻になる。
// フレームステップはこれを基準にするため、停止直後の1ステップ目から正確に1フレーム動ける。
let lastFrameTime = null
// lastFrameTime が rVFC の実測ではなくコマ送りの楽観更新（推定）で入った値か。
// 推定値は実コマの先頭とは限らないため、コマ長の実測にも着地判定にも使わない。
let lastFrameTimeEstimated = false
// **rVFC が実際に返した最後の mediaTime。画面の読み取り表示に出してよい唯一の値。**
// lastFrameTime はコマ送り中だけ楽観更新（推定）で上書きされるため、そのまま出すと
// 「押したが動かなかった」ときにも数字が動いてしまい、動いた証拠として使えない。
let confirmedFrameTime = null
// いま進行中の1手が始まった時点の confirmedFrameTime（終わりに動いたかを比べる）。
let stepStartedFrom = null

// 常時 rVFC ループ: lastFrameTime の追従と、再生中のフレーム間隔の実測を兼ねる
let frameTrackId = null
let frameTrackVideo = null
// 番号を毎回添える。シーク直後の通知が落ちても次の通知で境界が分かる。
let frameSeekId = 0
let pendingFrameSeek = null
function onFrameSeeking(event) {
  pendingFrameSeek = { from: confirmedFrameTime, to: event.currentTarget.currentTime }
}

// seeking の後に、直前の絵の rVFC が遅れて届くことがある。
// シーク先に近いコマを受け取るまで、直前の区間の番号を使う。
function advanceFrameSeek(mediaTime) {
  if (!pendingFrameSeek) return
  const { from, to } = pendingFrameSeek
  if (from != null && Math.abs(mediaTime - to) > (measuredFrameDur ?? 0.05) &&
      Math.abs(mediaTime - from) < Math.abs(mediaTime - to)) return
  pendingFrameSeek = null
  frameSeekId++
}
let frameDiffs = []
function stopFrameTracker() {
  pendingFrameSeek = null
  frameTrackVideo?.removeEventListener('seeking', onFrameSeeking)
  if (frameTrackVideo && frameTrackId !== null) {
    try { frameTrackVideo.cancelVideoFrameCallback(frameTrackId) } catch {}
    // 録画中にここで止まる＝その瞬間からコマ通知が途切れる。黙って穴を開けると、
    // フレーム表が録画の途中で終わり「後半だけ素材のコマと対応しないクリップ」になる
    // （main 側は範囲外として静かに落とすだけで、ユーザーには何も見えない）。
    if (reportingFrames) reportFrameGap()
  }
  frameTrackId = null
  frameTrackVideo = null
  frameDiffs = []
}
function resetFrameTracking() {
  measuredFrameDur = null
  stepMeasuredDur = null
  stepFrameDiffs = []
  directStepCooldown = 0
  lastFrameTime = null
  lastFrameTimeEstimated = false
  confirmedFrameTime = null
  // 動画差し替え（広告切替・画質変更等）で進行中のステップが残らないよう即座に畳む。
  if (typeof abortStepAttempt === 'function') abortStepAttempt()
  stepping = false
  pendingSteps = 0
  droppedSteps = 0
  frameDiffs = []
}
function startFrameTracker(video) {
  if (!video || !('requestVideoFrameCallback' in video)) return
  if (frameTrackVideo === video) return
  stopFrameTracker()
  frameTrackVideo = video
  video.addEventListener('seeking', onFrameSeeking)
  let prev = null
  const onFrame = (now, meta) => {
    if (frameTrackVideo !== video || !document.contains(video)) { stopFrameTracker(); return }
    // 次の rVFC を最初に登録する。後ろの通知処理でわずかに時間がかかっても次の合成フレームを逃さない。
    frameTrackId = video.requestVideoFrameCallback(onFrame)
    advanceFrameSeek(meta.mediaTime)
    lastFrameTime = meta.mediaTime
    lastFrameTimeEstimated = false
    confirmedFrameTime = meta.mediaTime
    reportFrame(now, meta, video)
    // フレーム間隔は連続再生中のみ計測（ステップ中のシーク差分で汚さない）
    if (prev !== null && !video.paused) {
      const d = meta.mediaTime - prev
      if (d > 0.005 && d < 0.12) {
        frameDiffs.push(d)
        if (frameDiffs.length > 60) frameDiffs.shift()
        if (frameDiffs.length >= MIN_FRAME_SAMPLES) {
          const sorted = [...frameDiffs].sort((a, b) => a - b)
          const median = sorted[Math.floor(sorted.length / 2)]
          const fps = 1 / median
          if (fps >= 10 && fps <= 120) measuredFrameDur = median
        }
      }
    }
    prev = meta.mediaTime
  }
  frameTrackId = video.requestVideoFrameCallback(onFrame)
}

// 録画中だけ、素材のコマが1つ進むたびに main へ通知する。
//
// この通知が必要な理由：録画側（recorder.ts）が rVFC を回しているのは「画面キャプチャ
// ストリーム」の video であって、その mediaTime はキャプチャ側の時計なので、素材の絵が
// 同じでも必ず別の値になる。結果、素材が 24fps でも 37fps 分のフレームが記録され、
// コマ送りが素材のコマと対応しない。素材の実コマを知っているのはこちら側だけ。
//
// 送るのは素材自身のタイムライン上の時刻(mediaTime)と、そのコマが画面に出る絶対時刻。
// expectedDisplayTime は「実際に表示される時刻」で、コールバック実行時刻(now)より
// 素材の提示タイミングに近いため優先する。epoch 基準に直すことで、別プロセスである
// main 側の時計と比較できるようにする。
//
// 原点は録画を始めた時点の `Date.now() - performance.now()`。**performance.timeOrigin は使わない。**
// timeOrigin はページを開いた時刻で固定され、その後に Windows が時計を補正するとその幅だけずれる。
// アプリのレコーダー（frame-sink.ts）も録画ごとに同じ取り方をしており、片側だけずれると
// 表の全行がずれて、撮れているコマを撮り逃しと数える（2026-11-02 実測：時計の補正 1.86 秒で 158 コマ）。
let reportingFrames = false
let epochBase = 0
// ==== ここから自動生成: frame-watchdog ====
// 以下は app/src/shared/wire-limits.ts が原本。**手で書き換えない**（verify が落とす）。
// 直すときは wire-limits.ts を変えてから app/ で `npm run ext:limits` を実行する。
// 録画中だけ回す復帰用のウォッチドッグ間隔（ミリ秒）。
//
// rVFC ループは <video> が差し替わる（広告挿入・画質切替）と自分で止まる。復帰が
// タイムコードの定期送信（TIMECODE_POLL_MS）の中の observeVideo 頼みだと、
// **最大 5 秒コマ通知が途切れる**——30 秒クリップなら 1/6 が対応不明になる。録画中だけは
// 短い間隔で生存を確かめる（startFrameTracker は冪等なので、回っていれば何もしない）。
const FRAME_WATCHDOG_MS = 500
// ==== ここまで自動生成: frame-watchdog ====
let frameWatchdog = null
function startFrameReporting() {
  epochBase = Date.now() - performance.now()
  reportingFrames = true
  const video = getVideo()
  if (video) startFrameTracker(video)   // 冪等。録画開始時にループが止まっていても確実に回す
  clearInterval(frameWatchdog)
  frameWatchdog = setInterval(() => {
    const v = getVideo()
    if (v) startFrameTracker(v)
  }, FRAME_WATCHDOG_MS)
}
function stopFrameReporting() {
  reportingFrames = false
  clearInterval(frameWatchdog)
  frameWatchdog = null
}
// コマ通知が途切れたことを 1 回知らせる。**穴が空いたこと自体は隠さない** — 通知が
// 届かなかった区間のコマは、撮り逃しですらなく最初から表に存在しないため、
// 枚数からも割合からも見えない。
function reportFrameGap() {
  if (!port) return
  try { port.postMessage({ type: 'frame-gap' }) } catch {}
}
// presentedFrames は rVFC が返す「合成へ送られたコマの累積数」。**通知が飛んでも、この数は
// 飛んだぶんだけ増えている。** 前後の差から 1 を引けば、通知が来なかったコマ数が推定ではなく
// 実数で出る（app 側 frameGaps）。
//
// 従来は「前後の mediaTime の差 ÷ 間隔の中央値」で数えていた。これは**欠けた区間の刻みが
// 残っている区間と同じ**という仮定の上に乗っており、欠けたコマからは検算できない。1 枚
// 違うだけで、その下のコマ番号が全部ずれる（タイムシートは通し番号を記録している）。
//
// **この値で分かるのは「合成へ送られた」ぶんだけ。** ブラウザがそもそも描かなかったコマは
// ここにも入らないので、その場合は従来の割り算に落ちる。ただし**どちらだったかは区別できる**
// ——差が増えていれば「映っていたが通知が落ちた」で枚数は確定、増えていなければ
// 「そもそも描かれていない」で枚数は推定のまま。app 側はこの区別を measured として持つ（frameGaps）。
//
// 古いブラウザ・古い実装では undefined になりうるので、その場合は送らない（app 側は
// 従来の数え方へ落ちる）。旧版の拡張から届く通知も同じ扱いになる。
//
// thumb はそのコマの絵を 32x32 の白黒（1024 バイト、base64）に縮めたもの。app は録画の画像と絵で照合して、
// どの画像がこのコマかを決める（時刻だけだと、絵が切り替わる境目で隣のコマの画像を選ぶ）。
// DRM の動画は真っ黒にしか読めないので送らない（app は時刻だけで決める）。
let thumbCanvas = null
let thumbCtx = null
let thumbGray = null
let thumbChain = Promise.resolve()
let pendingThumbs = 0
const MAX_PENDING_THUMBS = 8

function bitmapToThumb(bmp) {
  try {
    thumbCanvas ??= new OffscreenCanvas(THUMB_SIZE, THUMB_SIZE)
    thumbCtx ??= thumbCanvas.getContext('2d', { willReadFrequently: true })
    if (!thumbCtx) return null
    thumbGray ??= new Uint8Array(THUMB_SIZE * THUMB_SIZE)
    thumbCtx.drawImage(bmp, 0, 0, THUMB_SIZE, THUMB_SIZE)
    const rgba = thumbCtx.getImageData(0, 0, THUMB_SIZE, THUMB_SIZE).data
    let lit = 0
    for (let i = 0; i < thumbGray.length; i++) {
      const o = i * 4
      const v = Math.round(0.299 * rgba[o] + 0.587 * rgba[o + 1] + 0.114 * rgba[o + 2])
      thumbGray[i] = v
      if (v > 8) lit++
    }
    if (lit === 0) return null
    return btoa(String.fromCharCode(...thumbGray))
  } catch {
    return null
  }
}

// 明るさの面だけを写し取り、アプリが録画の絵を縮めるとき（compute_bgra_signature_32x32）と**同じ位置の点**を読む。
// 絵を 1 枚まるごと RGB に直す createImageBitmap は、1080p で 1 コマ 6〜7ms ブラウザを止め、ページが重いと
// 次の rVFC に間に合わず通知が抜ける。こちらは 0.5ms ほど。同じ位置を読むので、細かい模様でも録画の絵とよく合う
// （点を増やすと位置がそろわず、かえって似なくなる）。
const LUMA_FIRST_FORMATS = new Set(['I420', 'I420A', 'NV12', 'I422', 'I444'])
const THUMB_SAMPLES = 4
const spareLumaBuffers = []

function thumbSampleOffsets(size) {
  const out = []
  for (let cell = 0; cell < THUMB_SIZE; cell++) {
    const from = Math.floor((cell * size) / THUMB_SIZE)
    const width = Math.max(1, Math.floor(((cell + 1) * size) / THUMB_SIZE) - from)
    for (let s = 0; s < THUMB_SAMPLES; s++) {
      out.push(Math.min(size - 1, from + Math.floor(((2 * s + 1) * width) / (2 * THUMB_SAMPLES))))
    }
  }
  return out
}

// 読めない形式・失敗は null（呼び出し側が createImageBitmap に切り替える）。真っ黒（DRM）は ''。
async function lumaToThumb(vf) {
  if (!LUMA_FIRST_FORMATS.has(vf.format) || !vf.visibleRect) return null
  const size = vf.allocationSize()
  let buf = spareLumaBuffers.pop()
  if (!buf || buf.byteLength !== size) buf = new Uint8Array(size)
  const [{ offset, stride }] = await vf.copyTo(buf)
  const xs = thumbSampleOffsets(vf.visibleRect.width)
  const ys = thumbSampleOffsets(vf.visibleRect.height)
  const gray = new Uint8Array(THUMB_SIZE * THUMB_SIZE)
  const full = vf.colorSpace?.fullRange === true
  let lit = 0
  for (let gy = 0; gy < THUMB_SIZE; gy++) {
    for (let gx = 0; gx < THUMB_SIZE; gx++) {
      let sum = 0
      for (let j = 0; j < THUMB_SAMPLES; j++) {
        const row = offset + ys[gy * THUMB_SAMPLES + j] * stride
        for (let i = 0; i < THUMB_SAMPLES; i++) sum += buf[row + xs[gx * THUMB_SAMPLES + i]]
      }
      const y = sum / (THUMB_SAMPLES * THUMB_SAMPLES)
      // 動画の明るさは普通 16〜235。0〜255 に直してから、真っ黒かどうかを見る。
      const v = Math.max(0, Math.min(255, Math.round(full ? y : ((y - 16) * 255) / 219)))
      gray[gy * THUMB_SIZE + gx] = v
      if (v > 8) lit++
    }
  }
  if (spareLumaBuffers.length < 2) spareLumaBuffers.push(buf)
  return lit === 0 ? '' : btoa(String.fromCharCode(...gray))
}

async function frameToThumb(vf) {
  try {
    const thumb = await lumaToThumb(vf)
    if (thumb !== null) return thumb
  } catch { /* 下の読み方に切り替える */ }
  let bmp = null
  try {
    bmp = await createImageBitmap(vf, {
      resizeWidth: THUMB_SIZE,
      resizeHeight: THUMB_SIZE,
      // 'low' は点を飛ばして拾うので、細い線や模様の多い絵が別の絵になり、撮れているコマまで撮り逃しになる。
      resizeQuality: 'medium',
    })
    return bitmapToThumb(bmp)
  } catch {
    return null
  } finally {
    try { bmp?.close() } catch {}
  }
}

function postFrameMsg(msg) {
  if (!port) return
  try {
    port.postMessage(msg)
  } catch {
    reportingFrames = false   // 拡張コンテキスト無効化。次の録画で張り直る
  }
}

function reportFrame(now, meta, video) {
  if (!reportingFrames || !port) return
  const display = Number.isFinite(meta.expectedDisplayTime) ? meta.expectedDisplayTime : now
  const msg = { type: 'frame', seekId: frameSeekId, mediaTime: meta.mediaTime, displayAt: epochBase + display }
  if (Number.isFinite(meta.presentedFrames)) msg.presentedFrames = meta.presentedFrames
  // 表示予定の時刻（expectedDisplayTime）は 60Hz の画面で書き換えの刻みと合わなかった。どの時刻が
  // 実際に画面へ出た時刻に近いかを比べるため、合成へ回した時刻とコールバックの時刻も送る（診断用）。
  if (Number.isFinite(meta.presentationTime)) msg.presentedAt = epochBase + meta.presentationTime
  if (Number.isFinite(now)) msg.calledAt = epochBase + now

  // 60fps 再生中にメインスレッドで同期 drawImage + getImageData を行うと rVFC コールバック自体が
  // 飛ぶ（unreported_frames）。VideoFrame のゼロコピー参照だけ即時取得し、32x32 縮小は
  // frameToThumb に任せて、送信順だけ Promise チェーンで FIFO 維持する。
  let vf = null
  if (pendingThumbs < MAX_PENDING_THUMBS && typeof VideoFrame === 'function' && typeof createImageBitmap === 'function') {
    try {
      vf = new VideoFrame(video)
    } catch {
      vf = null
    }
  }

  if (!vf) {
    thumbChain = thumbChain.then(() => postFrameMsg(msg))
    return
  }

  pendingThumbs++
  const thumbPromise = frameToThumb(vf).finally(() => {
    try { vf.close() } catch {}
  })

  thumbChain = thumbChain.then(async () => {
    try {
      const thumb = await thumbPromise
      if (thumb) msg.thumb = thumb
    } finally {
      pendingThumbs = Math.max(0, pendingThumbs - 1)
    }
    postFrameMsg(msg)
  })
}
