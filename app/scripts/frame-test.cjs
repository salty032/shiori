// コマ送りの精度を確かめる道具。テスト動画を作る・配る・録画を採点する、をまとめてある。
// Usage: node scripts/frame-test.cjs <command> [...]
//   make [秒数=30]    各コマに答えを焼き込んだテスト動画を frame-test/ に作る
//   serve [port=8790] frame-test/ を http://localhost で配る（dev.bat が起動時に立ち上げる）
//   positions [port=8791] 同じ絵が続く区間にも採点用のコマ番号を追加し、専用ページを配る
//   saved <id> --db <path>  positions 素材の保存済みコマ表と録画下端の番号を比較する
//   score [クリップ id ...] [--prod | --db パス] [--hours N] [--rematch] [--no-thumbs]
//                     録画したテスト動画を、焼き込んだ答えで採点する
//   diag <dir|file.json> [...]
//                     録画時の対応検査（diagnoseCorrespondence）を、集めた診断ファイルの時刻列で採点する
//
// 拡張はリポジトリの extension/ をそのまま読み込めば localhost でも動く（manifest に入れてある）。
// 診断ファイル（frame-diag/）は dev.bat で起動すると録画ごとに書き出される。
const path = require('node:path')

// better-sqlite3 は Electron の ABI でビルドされているので、素の Node なら Electron で起動し直す。
// 出力はこちらで受けて書き直す。Electron がそのままコンソールへ書くと、PowerShell では日本語が化ける。
if (require.main === module && !process.versions.electron && !['make', 'positions'].includes(process.argv[2])) {
  const { spawn } = require('node:child_process')
  const electron = require('electron')
  const child = spawn(electron, [__filename, ...process.argv.slice(2)], {
    stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, ELECTRON_RUN_AS_NODE: '1' }
  })
  child.stdout.setEncoding('utf8').on('data', (s) => process.stdout.write(s))
  child.stderr.setEncoding('utf8').on('data', (s) => process.stderr.write(s))
  child.on('close', (code) => process.exit(code ?? 1))
  return
}

const fs = require('node:fs')
const { spawn } = require('node:child_process')
const appDir = path.join(__dirname, '..')
const outDir = path.join(appDir, '..', 'frame-test')
const ffmpeg = path.join(appDir, 'resources', 'ffmpeg.exe')
const diagDir = path.join(appDir, '..', 'frame-diag')

// アプリの .ts をそのまま読む（採点はアプリと同じ読み方・照合を使う）。その途中で読み込まれる、
// DB 接続と拡張との通信の部分だけを空にする（ここでは使わない）。
function loadAppModules() {
  const Module = require('node:module')
  const ts = require('typescript')
  require.extensions['.ts'] = (module, filename) => {
    const source = fs.readFileSync(filename, 'utf8')
    module._compile(ts.transpileModule(source, {
      compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
    }).outputText, filename)
  }
  const STUBS = [/[\\/]db-core$/, /[\\/]db$/, /[\\/]ws-server$/]
  const load = Module._load
  Module._load = function (request, parent, isMain) {
    if (STUBS.some((re) => re.test(request))) return { onExtensionMessage: () => () => {} }
    return load.call(this, request, parent, isMain)
  }
}

// ==== 答えの符号。make と score が同じものを読む。
//
// 各コマの上端に 32 個の白黒ブロックを並べ、そのコマが何であるかを焼き込む。
// 文字ではなくブロックにするのは、録画・再エンコード・縮小を経ても画素の平均だけで読めるから。
//
//   [fps 4bit][打ち方 4bit][番号 12bit][検査 12bit]
//
// 検査を 12 bit 取るのは、ふつうのアニメの絵がたまたま読めてしまわないため（4 bit では
// 実際に本物の録画 1 本をテスト動画と取り違えた）。
//
// 番号はその絵が出る最初のコマ番号（1 始まり。Shiori の画面の数え方と同じ）。打ち方 0 は毎コマ
// 絵が変わるので、番号はコマ番号そのもの。打ち方 1〜3 はアニメのコマ打ちを模した動画で、同じ絵が
// 何コマか続く。画面の数字は「13-14」のようにその絵が出るコマの範囲で書く——1 つの数字だけだと、
// 目で確かめる人が「コマが重複している」と読む（実際にそう読まれた）。
const BITS = 32
const BAND_HEIGHT_RATIO = 0.25

const FPS_CODES = [
  null,
  { label: '23.976', num: 24000, den: 1001 },
  { label: '29.97', num: 30000, den: 1001 },
  { label: '59.94', num: 60000, den: 1001 },
  { label: '24', num: 24, den: 1 },
  { label: '30', num: 30, den: 1 },
  { label: '60', num: 60, den: 1 },
]

// 打ち方。各絵が何コマ続くかを繰り返す並び。
const HOLDS = [
  { label: '1koma', cycle: [1] },
  { label: '2koma', cycle: [2] },
  { label: '3koma', cycle: [3] },
  { label: '2-3koma', cycle: [2, 3] },
  // 絵がほとんど動かない場面。手がかり（絵の変わり目）が少ないと、遅れの決め方がぶれて全体がずれうる。
  { label: '6-12-24koma', cycle: [6, 12, 24] },
]

// コマ番号（1 始まり）が属する絵の、最初と最後のコマ番号。
function drawingOf(hold, frameNo) {
  const { cycle } = HOLDS[hold]
  let start = 1
  for (let i = 0; ; i++) {
    const len = cycle[i % cycle.length]
    if (frameNo < start + len) return { first: start, last: start + len - 1 }
    start += len
  }
}

function checksum(header, number) {
  let h = 0x9e3 ^ header
  for (let i = 0; i < 3; i++) h = (h * 31 + ((number >> (i * 6)) & 0x3f) + 7) % 4093
  return h
}

function encode(fpsCode, number, hold = 0) {
  if (number < 0 || number > 0xfff) throw new Error(`number out of range: ${number}`)
  const header = fpsCode
  const field = (hold << 12) | number
  return [...toBits(header, 4), ...toBits(field, 16), ...toBits(checksum(header, field), 12)]
}

function toBits(value, width) {
  const bits = []
  for (let i = width - 1; i >= 0; i--) bits.push((value >> i) & 1)
  return bits
}

function fromBits(bits) {
  return bits.reduce((v, b) => v * 2 + b, 0)
}

// 各ブロックの明るさ（0-255）から読む。検査が合わなければ null（読めない）。
function decode(levels) {
  const bits = levels.map((level) => (level >= 128 ? 1 : 0))
  const header = fromBits(bits.slice(0, 4))
  const field = fromBits(bits.slice(4, 20))
  if (fromBits(bits.slice(20)) !== checksum(header, field)) return null
  const fpsCode = header
  const hold = field >> 12
  if (!FPS_CODES[fpsCode] || !HOLDS[hold]) return null
  return { fpsCode, fps: FPS_CODES[fpsCode], hold, number: field & 0xfff }
}

// 読むときは全コマをこの大きさのグレーへ縮めてからブロックの中央を平均する。
// 1 ブロック 10 画素なので、録画の切り抜きが左右に数画素ずれても中央はブロックの内側に残る。
const SAMPLE_W = BITS * 10
const SAMPLE_H = 135

function readBand(gray) {
  const bandH = Math.floor(SAMPLE_H * BAND_HEIGHT_RATIO)
  const y0 = Math.floor(bandH * 0.25)
  const y1 = Math.ceil(bandH * 0.75)
  const levels = []
  for (let b = 0; b < BITS; b++) {
    let sum = 0
    let n = 0
    for (let y = y0; y < y1; y++) {
      for (let x = b * 10 + 3; x < b * 10 + 7; x++) { sum += gray[y * SAMPLE_W + x]; n++ }
    }
    levels.push(sum / n)
  }
  return decode(levels)
}

// ファイル内の実フレームを 1 枚ずつ読む。-fps_mode passthrough が無いと、可変フレームレートの
// 録画で ffmpeg がフレームを複製し、添字がファイル内のフレーム番号とずれる（ffmpeg.ts と同じ理由）。
function readBands(ffmpegPath, file, bottom = false) {
  return new Promise((resolve, reject) => {
    const frameBytes = SAMPLE_W * SAMPLE_H
    const out = []
    let pending = Buffer.alloc(0)
    let stderr = ''
    const proc = spawn(ffmpegPath, [
      '-hide_banner', '-loglevel', 'error', '-i', file, '-an', '-fps_mode', 'passthrough',
      '-vf', `${bottom ? 'crop=iw:ih*0.06:0:ih*0.925,' : ''}scale=${SAMPLE_W}:${SAMPLE_H}:flags=area,format=gray`, '-f', 'rawvideo', '-'
    ])
    proc.stdout.on('data', (chunk) => {
      pending = pending.length ? Buffer.concat([pending, chunk]) : chunk
      while (pending.length >= frameBytes) {
        out.push(readBand(pending.subarray(0, frameBytes)))
        pending = pending.subarray(frameBytes)
      }
    })
    proc.stderr.on('data', (d) => { stderr += d })
    proc.on('error', reject)
    proc.on('close', (code) => code === 0 ? resolve(out) : reject(new Error(`ffmpeg exited ${code}: ${stderr}`)))
  })
}

// ==== make
const W = 1280
const H = 720

// 実際のアニメ配信に多い 23.976 を軸に、供給が足りなくなる 29.97・59.94 も並べる
// （docs/ANIME-FRAMES.md「供給レートと素材 fps の関係」）。
// コマ打ち（同じ絵が 2〜3 コマ続く）の動画はアニメに合わせて 23.976 だけ。絵がほとんど動かない動画は、
// 60Hz の画面で外れが集まる 29.97 にも置く。
const VIDEOS = [
  { fpsCode: 1, hold: 0 }, { fpsCode: 2, hold: 0 }, { fpsCode: 3, hold: 0 },
  { fpsCode: 1, hold: 1 }, { fpsCode: 1, hold: 2 }, { fpsCode: 1, hold: 3 },
  { fpsCode: 1, hold: 4 }, { fpsCode: 2, hold: 4 },
]

// 7 セグメントの数字。人が目でコマ送りしたときに読むためのもので、採点には使わない。
const SEGMENTS = ['abcdef', 'bc', 'abged', 'abgcd', 'fgbc', 'afgcd', 'afgedc', 'abc', 'abcdefg', 'abcdfg']

function fillRect(buf, x, y, w, h, v) {
  for (let yy = Math.max(0, y); yy < Math.min(H, y + h); yy++) buf.fill(v, yy * W + Math.max(0, x), yy * W + Math.min(W, x + w))
}

function drawDigit(buf, d, x, y, dw, dh, t) {
  const half = Math.floor(dh / 2)
  const seg = {
    a: [x, y, dw, t], g: [x, y + half - t / 2, dw, t], d: [x, y + dh - t, dw, t],
    f: [x, y, t, half], b: [x + dw - t, y, t, half],
    e: [x, y + half, t, half], c: [x + dw - t, y + half, t, half],
  }
  for (const s of SEGMENTS[d]) fillRect(buf, ...seg[s].map(Math.round), 235)
}

// 数字と「-」だけを書く。長いときは横幅に収まるまで縮める。
function drawNumber(buf, text, cy) {
  const scale = Math.min(1, (W - 80) / (text.length * 150 - 40))
  const dw = 110 * scale, dh = 200 * scale, gap = 40 * scale, t = 24 * scale
  const total = text.length * dw + (text.length - 1) * gap
  let x = Math.floor((W - total) / 2)
  for (const ch of text) {
    if (ch === '-') fillRect(buf, Math.round(x), Math.round(cy - t / 2), Math.round(dw), Math.round(t), 235)
    else drawDigit(buf, Number(ch), x, cy - dh / 2, dw, dh, t)
    x += dw + gap
  }
}

// 数字はコマ番号（1 始まり）。Shiori で取り込んだ動画をコマ送りすると、画面のコマ番号と同じ数字が出る。
// コマ打ちの動画は「その絵が出るコマ番号の範囲」を書く（13-14 なら、13 コマ目と 14 コマ目がこの絵）。
function renderFrame(buf, fpsCode, hold, sourceFrame) {
  const { first, last } = drawingOf(hold, sourceFrame + 1)
  const number = first
  buf.fill(64)
  const bandH = Math.floor(H * BAND_HEIGHT_RATIO)
  const bits = encode(fpsCode, number, hold)
  for (let b = 0; b < BITS; b++) {
    const x0 = Math.round((b * W) / BITS)
    const x1 = Math.round(((b + 1) * W) / BITS)
    fillRect(buf, x0, 0, x1 - x0, bandH, bits[b] ? 255 : 0)
  }
  drawNumber(buf, first === last ? String(first) : `${first}-${last}`, Math.floor(bandH + (H - bandH) / 2))
}

function fileName({ fpsCode, hold, positions }) {
  if (positions) return `positions-${FPS_CODES[fpsCode].label}fps${hold === 0 ? '-1koma' : ''}.webm`
  return hold === 0
    ? `frames-${FPS_CODES[fpsCode].label}fps.mp4`
    : `frames-${FPS_CODES[fpsCode].label}fps-${HOLDS[hold].label}.mp4`
}

async function makeVideo(video, seconds, directory = outDir) {
  const { num, den } = FPS_CODES[video.fpsCode]
  const frames = Math.round((seconds * num) / den)
  const out = path.join(directory, fileName(video))
  // -allow_skip_frames 0: openh264 は既定でレート制御のためにフレームを捨てる。捨てられると
  // 答えのコマ自体が動画に無くなる。
  const proc = spawn(ffmpeg, [
    '-hide_banner', '-loglevel', 'error', '-y',
    '-f', 'rawvideo', '-pix_fmt', 'gray', '-s', `${W}x${H}`, '-framerate', `${num}/${den}`, '-i', '-',
    ...(video.positions
      ? ['-c:v', 'libvpx-vp9', '-deadline', 'realtime', '-cpu-used', '6', '-crf', '12', '-b:v', '0', '-g', '30']
      : ['-c:v', 'libopenh264', '-b:v', '8M', '-allow_skip_frames', '0', '-movflags', '+faststart']),
    '-pix_fmt', 'yuv420p', out
  ], { stdio: ['pipe', 'inherit', 'inherit'] })
  const closed = new Promise((resolve, reject) => {
    proc.on('error', reject)
    proc.on('close', (code) => code === 0 ? resolve() : reject(new Error(`ffmpeg exited ${code}`)))
  })
  for (let i = 0; i < frames; i++) {
    const buf = Buffer.alloc(W * H)
    renderFrame(buf, video.fpsCode, video.hold, i)
    if (video.positions) {
      const bits = encode(video.fpsCode, i + 1)
      bits.forEach((bit, x) => fillRect(buf, x * W / BITS, H - 64, W / BITS, 64, bit ? 255 : 0))
    }
    if (!proc.stdin.write(buf)) await new Promise((resolve) => proc.stdin.once('drain', resolve))
  }
  proc.stdin.end()
  await closed

  const bands = await readBands(ffmpeg, out)
  if (bands.length !== frames) throw new Error(`${out}: ${bands.length} frames decoded, expected ${frames}`)
  bands.forEach((band, i) => {
    const want = drawingOf(video.hold, i + 1).first
    if (!band || band.number !== want || band.fpsCode !== video.fpsCode || band.hold !== video.hold) {
      throw new Error(`${out}: frame ${i} reads ${JSON.stringify(band)}, expected ${want}`)
    }
  })
  if (video.positions) {
    const positions = await readBands(ffmpeg, out, true)
    if (positions.length !== frames || positions.some((r, i) =>
      !r || r.number !== i + 1 || r.hold !== 0 || r.fpsCode !== video.fpsCode)) {
      throw new Error(`${out}: invalid position markers`)
    }
  }
  console.log(`${fileName(video)}: ${frames} frames, all readable`)
}

function writePage(videos = VIDEOS, directory = outDir) {
  const items = videos.map((v) => `<button data-src="${fileName(v)}">${fileName(v)}</button>`).join('\n    ')
  // コントロールは映像の外に置く。映像に重なる UI は録画に写り込み、帯の読み取りを邪魔する。
  fs.writeFileSync(path.join(directory, 'index.html'), `<!doctype html>
<html lang="ja">
<head>
<meta charset="utf-8">
<title>Shiori frame test</title>
<style>
  body { margin: 0; background: #111; color: #ddd; font: 14px sans-serif; }
  nav { padding: 8px; display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
  video { display: block; width: 100%; max-height: calc(100vh - 48px); background: #000; }
</style>
</head>
<body>
  <nav>
    ${items}
    <button id="toggle">再生 / 一時停止</button>
    <button id="jank">詰まり: オフ</button>
    <span id="now"></span>
  </nav>
  <video id="v" muted playsinline preload="auto" ${videos[0].positions ? 'loop' : ''}></video>
<script>
  const v = document.getElementById('v')
  for (const b of document.querySelectorAll('button[data-src]')) {
    b.onclick = () => { v.src = b.dataset.src; document.getElementById('now').textContent = b.dataset.src; v.play() }
  }
  document.getElementById('toggle').onclick = () => v.paused ? v.play() : v.pause()
  // YouTube のページを模して、ときどき処理を 40〜60ms 詰まらせる。その間に出たコマの知らせを
  // ブラウザが飛ばし、表に抜けができる（枚数が確定した抜けの数え方を、正解付きで確かめるため）。
  let jankTimer = null
  const jank = document.getElementById('jank')
  const busy = (ms) => { const end = performance.now() + ms; while (performance.now() < end) {} }
  const tick = () => { busy(40 + Math.random() * 20); jankTimer = setTimeout(tick, 300 + Math.random() * 1200) }
  jank.onclick = () => {
    if (jankTimer) { clearTimeout(jankTimer); jankTimer = null; jank.textContent = '詰まり: オフ' }
    else { tick(); jank.textContent = '詰まり: オン' }
  }
  // ?play=ファイル名 で開くとその動画を自動で再生する（録画を自動で回すとき用）。
  const auto = new URLSearchParams(location.search).get('play')
  if (auto) { v.src = auto; document.getElementById('now').textContent = auto; v.play() }
</script>
</body>
</html>
`)
}

// frame-test/ には撮り直せない実測データもある。今回の出力名だけを置き換える。
// 検証中の動画は配信せず、生成に失敗したら前回の動画とページを残す。
async function generate(directory, videos, seconds, render = makeVideo) {
  fs.mkdirSync(directory, { recursive: true })
  const staging = fs.mkdtempSync(path.join(directory, '.generating-'))
  const files = [...videos.map(fileName), 'index.html']
  try {
    for (const video of videos) await render(video, seconds, staging)
    writePage(videos, staging)
    for (const name of files) fs.renameSync(path.join(staging, name), path.join(directory, name))
  } finally {
    for (const name of files) fs.rmSync(path.join(staging, name), { force: true })
    fs.rmdirSync(staging)
  }
}

async function make(argv) {
  // 30 秒を超えると Shiori に取り込めない（MAX_IMPORT_VIDEO_SECONDS。著作権対策で緩めない）。
  const seconds = Number(argv[0] ?? 30)
  await generate(outDir, VIDEOS, seconds)
  console.log(`\n出力先: ${outDir}`)
}

// ==== serve
// file:// で開かないのは、拡張の content script が http://localhost にしか足していないため。
// Range に応じるのは、応じないと Chrome がシークできず、頭から再生し直すしかなくなるため。
async function positions(argv) {
  const directory = path.join(outDir, 'positions')
  const videos = [
    { fpsCode: 1, hold: 3, positions: true },
    { fpsCode: 2, hold: 4, positions: true },
    { fpsCode: 1, hold: 0, positions: true },
  ]
  await generate(directory, videos, 30)
  serve([argv[0] ?? 8791], directory, videos)
}

const TYPES = { '.html': 'text/html; charset=utf-8', '.mp4': 'video/mp4', '.webm': 'video/webm' }

function serve(argv, directory = outDir, videos = VIDEOS) {
  const port = Number(argv[0] ?? 8790)
  if (!fs.existsSync(outDir)) {
    console.error(`${outDir} がありません。先に node scripts/frame-test.cjs make を実行してください。`)
    process.exit(1)
  }
  const allowed = new Set(['index.html', ...videos.map(fileName)])
  require('node:http').createServer((req, res) => {
    const name = req.url.split('?')[0].slice(1) || 'index.html'
    const file = path.join(directory, name)
    if (!allowed.has(name) || !fs.existsSync(file) || !fs.lstatSync(file).isFile()) {
      res.writeHead(404).end()
      return
    }
    const size = fs.statSync(file).size
    const headers = { 'Content-Type': TYPES[path.extname(file)] ?? 'application/octet-stream', 'Accept-Ranges': 'bytes' }
    const range = /^bytes=(\d*)-(\d*)$/.exec(req.headers.range ?? '')
    if (range && (range[1] || range[2])) {
      const start = range[1] ? Number(range[1]) : size - Number(range[2])
      const end = range[1] && range[2] ? Math.min(Number(range[2]), size - 1) : size - 1
      if (start > end || start >= size) {
        res.writeHead(416, { 'Content-Range': `bytes */${size}` }).end()
        return
      }
      res.writeHead(206, { ...headers, 'Content-Range': `bytes ${start}-${end}/${size}`, 'Content-Length': end - start + 1 })
      fs.createReadStream(file, { start, end }).pipe(res)
      return
    }
    res.writeHead(200, { ...headers, 'Content-Length': size })
    fs.createReadStream(file).pipe(res)
  })
    // dev.bat を開き直すと前の配信がまだ残っていることがある。落とさずに一行だけ出す。
    .on('error', (err) => {
      console.log(`[frame-test] serve: ${err.message}`)
      if (directory !== outDir) process.exitCode = 1
    })
    .listen(port, '127.0.0.1', () => {
      console.log(`[frame-test] http://localhost:${port}/`)
      // 配れているときだけ控える。前の配信が残っていて listen に失敗した側は、控えも前の側に任せる
      // （2 つ動くと同じ録画を 2 回読む）。
      if (directory === outDir) keepAnswers()
    })
}

// ==== 正解の控え（serve が録画のたびに自動でやる）
// テスト動画の録画は、各画像に焼き込まれた番号が正解。**録画を消すと正解も消える**ので、診断ファイル
// （frame-diag/）が書かれるたびに録画を読んで、画像ごとの番号を frame-diag/answers/ に控える。
// 2026-11-15、枚数の合わない録画 6 本のうち答え合わせができたのは 1 本だけだった（残りは録画が
// 消えていたか、テスト動画でなかった）。
//
// 控えの中身：numbers[i] がファイルの i 枚目に焼き込まれた番号（読めなければ null）。番号の意味は上の「答えの符号」。
// テスト動画でない録画は notTest だけを書く（次に起動したとき読み直さないため）。
const answersDir = path.join(diagDir, 'answers')

async function keepAnswersOf(name) {
  if (!/^frame-\d+-.*\.json$/.test(name)) return
  const out = path.join(answersDir, name)
  if (fs.existsSync(out)) return
  let diagFile
  try {
    diagFile = JSON.parse(fs.readFileSync(path.join(diagDir, name), 'utf8'))
  } catch {
    return   // 書きかけ。次の知らせか、次の起動で読む
  }
  // 録画ファイルの場所は 2026-11-15 から診断ファイルに入っている。それより前のものには無い。
  const videoPath = diagFile.videoPath
  if (typeof videoPath !== 'string' || !fs.existsSync(videoPath)) return
  const bands = await readBands(ffmpeg, videoPath)
  const readable = bands.filter(Boolean)
  // 半分も読めないものはテスト動画ではないとみなす（score と同じ線）。
  const answers = readable.length < bands.length / 2
    ? { imageId: diagFile.imageId, notTest: true }
    : {
        imageId: diagFile.imageId, createdAt: diagFile.createdAt,
        fps: FPS_CODES[mode(readable.map((b) => b.fpsCode))].label,
        hold: HOLDS[mode(readable.map((b) => b.hold))].label,
        numbers: bands.map((b) => (b ? b.number : null))
      }
  fs.mkdirSync(answersDir, { recursive: true })
  fs.writeFileSync(out, JSON.stringify(answers))
  if (!answers.notTest) console.log(`[frame-test] answers kept: image ${diagFile.imageId} (${bands.length} frames)`)
}

function keepAnswers() {
  fs.mkdirSync(diagDir, { recursive: true })
  // 1 本ずつ読む（録画直後はアプリも同じファイルを読んでいる）。
  let queue = Promise.resolve()
  const enqueue = (name) => {
    queue = queue.then(() => keepAnswersOf(name)).catch((err) => console.log(`[frame-test] answers: ${name}: ${err.message}`))
  }
  for (const name of fs.readdirSync(diagDir)) enqueue(name)
  const pending = new Map()
  fs.watch(diagDir, (_event, name) => {
    if (!name) return
    // 書き終わるのを待つ。知らせは 1 つのファイルに何度か来るので、最後の知らせから数える。
    clearTimeout(pending.get(name))
    pending.set(name, setTimeout(() => { pending.delete(name); enqueue(name) }, 1500))
  })
}

// ==== score
// 見るのは 2 つ。
//   絵   … 表の各行が指すファイル内フレームに、その素材コマの絵が写っているか。
//          間違っている行は「画面に注記が出る行」と「出ない行」に分ける。後者が黙って間違える行。
//   番号 … ビューアに出るコマ番号が、素材の先頭からの実際のコマ数と合っているか。
// id を省くと、直近 N 時間（既定 24）の録画をすべて見る。テスト動画でないものは飛ばす。
// --prod で製品版のライブラリを見る（既定は開発版 dev.bat のライブラリ）。
// --rematch で、保存済みの表ではなく今のコードで作り直した表を採点する。材料は診断ファイル（frame-diag/）と
// 録画ファイルの絵。録画直後の処理（verify-clip.ts）と同じく、ファイルの枚数が撮影時刻の数と合うときだけ
// 作り直す。照合を変えたら、撮り直さずに過去の録画すべてで外れが増えていないかをこれで確かめる。
// --no-thumbs で、控えの絵を無いものとして作り直す（--rematch を含む）。テスト動画は DRM ではないので控えがあり、
// そのままでは DRM の配信の決め方（frame-align.ts）が採点されない。
//
// 素材コマの正解は mediaTime × fps から出す。mediaTime はブラウザが表示したコマの時刻そのもの
// なので、ここが合っていれば「どのコマを見せたか」の記録は正しい。
function parseArgs(argv) {
  const ids = []
  let prod = false
  let hours = 24
  let db = null
  let rematch = false
  let noThumbs = false
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--prod') prod = true
    else if (argv[i] === '--hours') hours = Number(argv[++i])
    else if (argv[i] === '--db') db = argv[++i]
    else if (argv[i] === '--rematch') rematch = true
    else if (argv[i] === '--no-thumbs') rematch = noThumbs = true
    else ids.push(Number(argv[i]))
  }
  return { ids, prod, hours, db, rematch, noThumbs }
}

// getFrameSignatures（ffmpeg.ts）と同じ取り出し方。
// 一辺は ffmpeg.ts の SIGNATURE_GRID と同じ原本（wire-limits.ts）から読む。違うと録画直後とは別の
// 「絵が変わった」で作り直すことになる。ffmpeg.ts は electron を読み込むのでここからは読めない。
// loadAppModules() の後でしか呼ばれない（.ts を読む仕掛けがそこで入る）。
function readSignatures(file) {
  const { FRAME_THUMB_SIZE: SIGNATURE_GRID } = require('../src/shared/wire-limits.ts')
  const bytes = SIGNATURE_GRID * SIGNATURE_GRID
  return new Promise((resolve, reject) => {
    const chunks = []
    let stderr = ''
    const proc = spawn(ffmpeg, [
      '-hide_banner', '-loglevel', 'error', '-i', file, '-an', '-fps_mode', 'passthrough',
      '-vf', `scale=${SIGNATURE_GRID}:${SIGNATURE_GRID}:flags=area,format=gray`, '-f', 'rawvideo', '-'
    ])
    proc.stdout.on('data', (c) => chunks.push(c))
    proc.stderr.on('data', (d) => { stderr += d })
    proc.on('error', reject)
    proc.on('close', (code) => {
      if (code !== 0) return reject(new Error(`ffmpeg exited ${code}: ${stderr}`))
      const all = Buffer.concat(chunks)
      const out = []
      for (let k = 0; k + bytes <= all.length; k += bytes) out.push(new Uint8Array(all.subarray(k, k + bytes)))
      resolve(out)
    })
  })
}

// 今のコードで表を作り直す。作り直せないときは理由を返す（採点は保存済みの表で続ける）。
async function rematchTable(row, stored, noThumbs) {
  const { rematchFromPictures } = require('../src/main/video/frame-rematch.ts')
  const name = fs.existsSync(diagDir)
    ? fs.readdirSync(diagDir).filter((f) => f.startsWith(`frame-${row.id}-`)).sort().pop()
    : null
  if (!name) return { reason: '診断ファイルが無い' }
  const diag = JSON.parse(fs.readFileSync(path.join(diagDir, name), 'utf8'))
  if (!diag.source?.length) return { reason: '診断ファイルに素材のコマ通知が無い' }
  const signatures = await readSignatures(row.filepath)
  if (signatures.length !== diag.drawnAt.length) {
    return { reason: `ファイル ${signatures.length} 枚・撮影時刻 ${diag.drawnAt.length} 個で合わない` }
  }
  // 録画直後の処理（verify-clip.ts）と同じ手順を呼ぶ（frame-rematch.ts）。
  const result = rematchFromPictures(
    diag.source.map((f) => ({ ...f, receivedAt: NaN })), diag.drawnAt, signatures, { useThumbs: !noThumbs }
  )
  if (!result) return { reason: '照合が表を返さなかった' }
  // 診断ファイルは presentedFrames を持たない。保存済みの表の値（重複を畳んだ後の値）を同じコマへ写す。
  // 番号の採点（抜けの数え方）にだけ効く。
  const presented = new Map(stored.map((f) => [f.mediaTime, f.presentedFrames]))
  const table = result.matches.map((m) => ({ ...m, presentedFrames: presented.get(m.mediaTime) ?? null }))
  return { table, offsetMs: result.offsetMs }
}

function mode(values) {
  const counts = new Map()
  for (const v of values) counts.set(v, (counts.get(v) ?? 0) + 1)
  return [...counts].sort((a, b) => b[1] - a[1])[0]?.[0]
}

function ranges(indices) {
  const out = []
  for (const i of indices) {
    const last = out[out.length - 1]
    if (last && last[1] === i - 1) last[1] = i
    else out.push([i, i])
  }
  const text = out.slice(0, 8).map(([a, b]) => (a === b ? `${a}` : `${a}-${b}`)).join(', ')
  return out.length > 8 ? `${text} ほか ${out.length - 8} か所` : text
}

async function scoreClip(row, rematch, noThumbs) {
  const { decodeFrames, readUnusableFrames } = require('../src/main/db/db-video-frames.ts')
  const { findClipGaps } = require('../src/main/video/frame-gaps.ts')
  const { buildGapIndex, sourceFrameNo } = require('../src/renderer/src/video/frameReadout.ts')
  let table = decodeFrames(row.data)
  if (!table) {
    return { skip: readUnusableFrames(row.data) ? '表は「使えない」と判定済み（コマ送りはファイル単位）' : '表が無い' }
  }
  let rematchNote = null
  if (rematch) {
    const r = await rematchTable(row, table, noThumbs)
    if (r.table) { table = r.table; rematchNote = `今のコードで作り直した表（遅れ ${r.offsetMs}ms${noThumbs ? '・控えの絵を使わない' : ''}）` }
    else rematchNote = `保存済みの表のまま（${r.reason}）`
  }
  const bands = await readBands(ffmpeg, row.filepath)
  // 半分も読めないものはテスト動画ではないとみなす。ふつうの絵でもまれに検査が通るので、
  // 1 枚でも読めたら採点する形にすると、本物の録画を「全部間違い」と採点してしまう。
  const readable = bands.filter(Boolean)
  if (readable.length < bands.length / 2) return { notTest: true }
  const fps = mode(readable.map((b) => b.fpsCode))
  const { num, den, label } = readable.find((b) => b.fpsCode === fps).fps
  const srcOf = (mediaTime) => Math.round((mediaTime * num) / den)
  // 焼き込んだ数字は、その絵が出る最初のコマ番号（1 始まり）。コマ打ちの動画では同じ絵の
  // どのコマも同じ数字を持つので、そのコマが属する絵の最初のコマ番号と比べる。
  const hold = mode(readable.map((b) => b.hold))
  const answerOf = (src) => drawingOf(hold, src + 1).first

  // ビューアと同じく、ファイル内に実在するフレームを指す行だけを使う（ipc-video の buildClipFrames）。
  const usable = table.filter((f) => f.frameIndex >= 0 && f.frameIndex < bands.length)
  const clipRed = usable.some((f) => f.misaligned)
  const result = {
    fps: label, rows: usable.length, outside: table.length - usable.length,
    correct: 0, unreadable: [], wrongWarned: [], wrongSilent: [], offsets: [], numberWarned: [], numberSilent: [],
  }

  usable.forEach((f, i) => {
    const band = bands[f.frameIndex]
    if (!band) { result.unreadable.push(i); return }
    const diff = band.number - answerOf(srcOf(f.mediaTime))
    if (diff === 0) { result.correct++; return }
    result.offsets.push(diff)
    // 流用の行は「要確認」、ずれの印が 1 つでもあればクリップ全体が赤く出る（frameReadout）。
    if (!f.captured || clipRed) result.wrongWarned.push(i)
    else result.wrongSilent.push(i)
  })

  const index = buildGapIndex({ pts: usable.map(() => 0), quality: [], sourceBased: true, gaps: findClipGaps(usable) })
  // 抜けの枚数を推定できなかった場所は、画面に「抜け 不明」と出る。そこより後ろの番号は
  // 合わなくても注記ありの扱い。
  const unknownGaps = [...index.gaps].filter(([, g]) => !g.known).map(([at]) => at)
  const firstUnknown = unknownGaps.length ? Math.min(...unknownGaps) : Infinity
  // 素材時刻はシークで飛ぶ。絵は元の時刻で照合し、番号は区間ごとの尺を足す。
  let offset = -srcOf(usable[0].mediaTime)
  const srcs = []
  usable.forEach((f, i) => {
    const src = srcOf(f.mediaTime)
    if (i && (f.afterSeek || f.mediaTime < usable[i - 1].mediaTime)) {
      offset = srcs[i - 1] + 1 - src
    }
    srcs.push(src + offset)
    if (sourceFrameNo(i, index.gapBefore) === srcs[i] + 1) return
    if (i > firstUnknown) result.numberWarned.push(i)
    else result.numberSilent.push(i)
  })

  result.span = srcs[srcs.length - 1] + 1
  result.noRow = result.span - new Set(srcs).size
  result.duplicated = srcs.length - new Set(srcs).size
  result.clipRed = clipRed
  result.rematchNote = rematchNote
  return result
}

function report(row, r) {
  const when = new Date(row.captured_at).toLocaleString('ja-JP')
  console.log(`\n■ id ${row.id}  ${when}  ${r.fps}fps${r.clipRed ? '  （画面ではクリップ全体が要注意）' : ''}`)
  if (r.rematchNote) console.log(`  ${r.rematchNote}`)
  console.log(`  素材 ${r.span} コマ / 表 ${r.rows} 行（表に無い素材コマ ${r.noRow}、同じ素材コマを指す行 ${r.duplicated}）`)
  if (r.outside) console.log(`  ファイルに無いフレームを指す行 ${r.outside}（ビューアは使わない）`)
  console.log(`  絵: 正しい ${r.correct} / 違う・注記あり ${r.wrongWarned.length} / 違う・注記なし ${r.wrongSilent.length} / 読めない ${r.unreadable.length}`)
  if (r.wrongSilent.length) console.log(`    ！注記なしで違う絵（表の行）: ${ranges(r.wrongSilent)}`)
  if (r.wrongWarned.length) console.log(`    注記ありで違う絵（表の行）: ${ranges(r.wrongWarned)}`)
  if (r.unreadable.length) console.log(`    読めない（表の行）: ${ranges(r.unreadable)}`)
  if (r.offsets.length) {
    const counts = {}
    for (const d of r.offsets) counts[d] = (counts[d] ?? 0) + 1
    console.log(`    ずれ（コマ）: ${Object.entries(counts).map(([d, n]) => `${d > 0 ? '+' : ''}${d}: ${n}`).join(', ')}`)
  }
  const numberOk = r.rows - r.numberWarned.length - r.numberSilent.length
  console.log(`  番号: 合う ${numberOk} / 違う・注記あり ${r.numberWarned.length} / 違う・注記なし ${r.numberSilent.length}`)
  if (r.numberSilent.length) console.log(`    ！注記なしで番号違い（表の行）: ${ranges(r.numberSilent)}`)
  if (r.numberWarned.length) console.log(`    「抜け 不明」より後ろで番号違い（表の行）: ${ranges(r.numberWarned)}`)
}

async function score(argv) {
  loadAppModules()
  const Database = require('better-sqlite3')
  const { ids, prod, hours, db: dbArg, rematch, noThumbs } = parseArgs(argv)
  const appData = process.env.APPDATA
  const dbPath = dbArg ?? path.join(appData, prod ? 'Shiori' : 'Shiori-dev', 'Shiori.db')
  const db = new Database(dbPath, { readonly: true, fileMustExist: true })
  const base = `SELECT i.id, i.filepath, i.captured_at, v.data FROM images i JOIN video_frames v ON v.image_id = i.id
    WHERE i.media_type = 'video'`
  const rows = ids.length
    ? db.prepare(`${base} AND i.id IN (${ids.map(() => '?').join(',')}) ORDER BY i.id`).all(...ids)
    : db.prepare(`${base} AND i.captured_at >= ? ORDER BY i.id`).all(Date.now() - hours * 3600_000)
  console.log(`${dbPath}: ${rows.length} 本`)

  const total = { clips: 0, rows: 0, correct: 0, wrongWarned: 0, wrongSilent: 0, unreadable: 0, numberWarned: 0, numberSilent: 0 }
  let notTest = 0
  for (const row of rows) {
    if (!fs.existsSync(row.filepath)) { console.log(`\n■ id ${row.id}: ファイルが無い（${row.filepath}）`); continue }
    const r = await scoreClip(row, rematch, noThumbs)
    if (r.notTest) { notTest++; continue }
    if (r.skip) { console.log(`\n■ id ${row.id}: ${r.skip}`); continue }
    report(row, r)
    total.clips++
    total.rows += r.rows
    total.correct += r.correct
    total.wrongWarned += r.wrongWarned.length
    total.wrongSilent += r.wrongSilent.length
    total.unreadable += r.unreadable.length
    total.numberWarned += r.numberWarned.length
    total.numberSilent += r.numberSilent.length
  }
  if (notTest) console.log(`\n（テスト動画でない録画 ${notTest} 本は飛ばした）`)
  if (total.clips > 1) {
    console.log(`\n=== 合計 ${total.clips} 本・${total.rows} 行 ===`)
    console.log(`絵: 正しい ${total.correct} / 違う・注記あり ${total.wrongWarned} / 違う・注記なし ${total.wrongSilent} / 読めない ${total.unreadable}`)
    console.log(`番号: 違う・注記あり ${total.numberWarned} / 違う・注記なし ${total.numberSilent}`)
  }
}

// ==== diag
// 正解が分かるのは「枚数が合った録画」だけなので、その実際の時刻の揺らぎの上で欠落を作って測る：
// - 末尾で 1 枚欠いたもの → 候補になれば誤検出（正常な対応に印が付く形）
// - 途中で 1 枚抜いたもの → 抜いた位置を候補に含めば検出、含まない候補は位置違い（誤った印）
// - 欠落なしで段差が出たもの → 「時刻だけがずれる」実例（時刻だけでは欠落と区別できない形）
// 実際に枚数が足りなかった録画は正解が無いので、判定の内訳だけ出す。
const TOLERANCES = [3, 5, 8, 10, 12, 15]
const MID_FRACTIONS = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9]

function collect(args) {
  const files = []
  for (const arg of args) {
    const stat = fs.statSync(arg)
    if (stat.isDirectory()) {
      for (const name of fs.readdirSync(arg)) if (name.endsWith('.json')) files.push(path.join(arg, name))
    } else files.push(arg)
  }
  return files
}

const increasing = (values) => values.every((v, i) => Number.isFinite(v) && (i === 0 || v > values[i - 1]))


function diag(argv) {
  if (argv.length === 0) {
    console.error('Usage: node scripts/frame-test.cjs diag <dir|file.json> [...]')
    process.exit(1)
  }
  loadAppModules()
  const { diagnoseCorrespondence } = require('../src/main/video/frame-correspondence-diag.ts')
  const { findFrameDivergence } = require('../src/main/video/frame-verify.ts')
  const recordings = []
  const invalid = []
  for (const file of collect(argv)) {
    try {
      const data = JSON.parse(fs.readFileSync(file, 'utf8'))
      if (data.schemaVersion !== 1 || !Array.isArray(data.drawnAt) || !Array.isArray(data.pts)) {
        throw new Error('unsupported format')
      }
      const reasons = []
      if (!data.drawnAt.length || !data.pts.length) reasons.push('empty')
      if (!increasing(data.drawnAt)) reasons.push('drawnAt not increasing')
      if (!increasing(data.pts)) reasons.push('pts not increasing')
      if (reasons.length) invalid.push({ imageId: data.imageId, reasons })
      else recordings.push({ imageId: data.imageId, drawnAt: data.drawnAt, pts: data.pts })
    } catch (error) {
      invalid.push({ imageId: path.basename(file), reasons: [error.message] })
    }
  }

  const exact = recordings.filter((r) => r.drawnAt.length === r.pts.length)
  const short = recordings.filter((r) => r.drawnAt.length > r.pts.length)
  const longer = recordings.filter((r) => r.drawnAt.length < r.pts.length)

  console.log(`録画 ${recordings.length + invalid.length} 本: 枚数一致 ${exact.length} / 不足 ${short.length}` +
    ` / ファイルが多い ${longer.length} / 判定不能 ${invalid.length}`)
  for (const r of invalid) console.log(`  判定不能 image ${r.imageId}: ${r.reasons.join(', ')}`)

  const shifted = exact.filter((r) => findFrameDivergence([...r.drawnAt], [...r.pts]) < r.pts.length)
  console.log(`\n欠落なしで段差が出た録画（時刻だけのずれ）: ${shifted.length} / ${exact.length}`)
  for (const r of shifted) {
    console.log(`  image ${r.imageId}: 段差 ${findFrameDivergence([...r.drawnAt], [...r.pts])} 枚目 / ${r.pts.length}`)
  }

  console.log('\n許容幅ごとの採点（枚数一致の録画に欠落を作ったもの）')
  console.log('許容ms | 末尾欠落の誤検出 | 途中欠落の検出 | 位置違いの候補 | 欠落なしで候補')
  for (const tol of TOLERANCES) {
    let tailFalse = 0
    let midHit = 0
    let midWrong = 0
    let midTotal = 0
    let noLossCandidate = 0
    for (const r of exact) {
      if (diagnoseCorrespondence(r.drawnAt, r.pts.slice(0, -1), tol).status === 'candidate') tailFalse++
      // 欠落なしの録画を、末尾 1 枚を抜いた上で「時刻だけのずれ」を持つものとして判定したとき
      if (shifted.includes(r) && diagnoseCorrespondence(r.drawnAt, r.pts.slice(0, -1), tol).status === 'candidate') {
        noLossCandidate++
      }
      const positions = new Set(MID_FRACTIONS.map((f) => Math.floor(r.pts.length * f)).filter((k) => k >= 5 && k <= r.pts.length - 6))
      for (const k of positions) {
        const pts = r.pts.slice()
        pts.splice(k, 1)
        const d = diagnoseCorrespondence(r.drawnAt, pts, tol)
        midTotal++
        if (d.status !== 'candidate') continue
        if (d.candidateStart <= k && k <= d.candidateEnd) midHit++
        else midWrong++
      }
    }
    console.log(`${String(tol).padStart(6)} | ${tailFalse} / ${exact.length} | ${midHit} / ${midTotal}` +
      ` | ${midWrong} | ${noLossCandidate} / ${shifted.length}`)
  }

  if (short.length) {
    console.log('\n実際に枚数が足りなかった録画（正解なし・判定の内訳だけ）')
    for (const r of short) {
      const verdicts = TOLERANCES.map((tol) => {
        const d = diagnoseCorrespondence(r.drawnAt, r.pts, tol)
        return d.status === 'candidate' ? `${tol}ms:候補 ${d.candidateStart}-${d.candidateEnd}` : `${tol}ms:${d.status}`
      })
      console.log(`  image ${r.imageId}（${r.drawnAt.length - r.pts.length} 枚不足 / ${r.drawnAt.length}）: ${verdicts.join(' ')}`)
    }
  }
}

// Unlike score, compare individual positions even inside a held drawing.
// A row reusing another picture is not evidence that the position was captured.
function savedPositions(table, bands) {
  const code = bands[0]?.fpsCode
  if (![1, 2].includes(code) || bands.some(b =>
    !b || b.fpsCode !== code || b.hold !== 0 || b.number < 1)) {
    throw new Error('採点不能：録画全体で positions の下の帯を読み取れません')
  }
  const { num, den, label } = FPS_CODES[code]
  const counts = { correct: 0, wrong: 0, missing: 0, outside: 0 }
  const rows = table.map(({ mediaTime, frameIndex, captured, afterSeek }, i) => {
    const expected = Math.round(mediaTime * num / den) + 1
    const actual = bands[frameIndex]?.number ?? null
    const status = actual === null ? 'outside' : !captured ? 'missing' : actual === expected ? 'correct' : 'wrong'
    counts[status]++
    return { row: i + 1, mediaTime, frameIndex, afterSeek: !!afterSeek, expected, actual, status }
  })
  // Count each consecutive run once, including a repeated visit after a seek.
  const used = new Set(table.filter(f => f.captured).map(f => f.frameIndex))
  const unselected = []
  for (let i = 0; i < bands.length;) {
    const first = i
    let selected = false
    while (i < bands.length && bands[i].number === bands[first].number) {
      if (used.has(i)) selected = true
      i++
    }
    if (!selected) unselected.push({ frameIndex: first, number: bands[first].number })
  }
  return { fps: label, pictures: bands.length, ...counts, unselected, rows }
}

async function saved([id, flag, dbPath, ...extra]) {
  if (!/^[1-9]\d*$/.test(id) || !Number.isSafeInteger(Number(id)) || flag !== '--db' || !dbPath || extra.length) {
    throw new Error('saved <id> --db <path>')
  }
  loadAppModules()
  const Database = require('better-sqlite3')
  const { decodeFrames } = require('../src/main/db/db-video-frames.ts')
  const db = new Database(dbPath, { readonly: true, fileMustExist: true })
  let clip
  try {
    clip = db.prepare(`SELECT i.filepath, v.data FROM images i JOIN video_frames v ON v.image_id = i.id
      WHERE i.media_type = 'video' AND i.id = ?`).get(Number(id))
  } finally {
    db.close()
  }
  const table = clip && decodeFrames(clip.data)
  if (!table?.length) throw new Error('採点不能：保存済みのコマ表がありません')
  const result = savedPositions(table, await readBands(ffmpeg, clip.filepath, true))
  console.log(JSON.stringify({ id: Number(id), ...result }))
}

module.exports = { generate, savedPositions }
if (require.main !== module) return
const COMMANDS = { make, serve, positions, saved, score, diag }
const [command, ...rest] = process.argv.slice(2)
if (!COMMANDS[command]) {
  console.error('Usage: node scripts/frame-test.cjs <make|serve|positions|saved|score|diag> [...]')
  process.exit(1)
}
Promise.resolve(COMMANDS[command](rest)).catch((err) => { console.error(err); process.exit(1) })
