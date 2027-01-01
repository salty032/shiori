// Render the real UI in an off-screen Electron window, using generated media and the demo API.
// No installed-app data, browser extension, or streaming service is accessed.
const { spawnSync, execFileSync } = require('node:child_process')
const { createServer } = require('node:http')
const { readFileSync, mkdtempSync, unlinkSync, rmdirSync } = require('node:fs')
const { join, resolve, extname } = require('node:path')
const { tmpdir } = require('node:os')

if (!process.versions.electron) {
  const env = { ...process.env }
  delete env.ELECTRON_RUN_AS_NODE
  const result = spawnSync(require('electron'), [__filename], { env, stdio: 'inherit', windowsHide: true })
  if (result.error) throw result.error
  process.exit(result.status ?? 1)
}

const { app, BrowserWindow } = require('electron')
const base = resolve(__dirname, '..')
const mediaDir = mkdtempSync(join(tmpdir(), 'shiori-renderer-'))
const mediaPath = join(mediaDir, 'clip.webm')
app.setPath('userData', mediaDir)
app.commandLine.appendSwitch('disable-gpu-shader-disk-cache')
// 画面の外の窓を「隠れている」と判断させない（下の showInactive の注記）。
app.commandLine.appendSwitch('disable-features', 'CalculateNativeWinOcclusion')
let server
let win

async function run() {
  execFileSync(join(base, 'resources', 'ffmpeg.exe'), [
    // コマごとに明るさを変え、見えている絵が何枚目かを読めるようにする。
    '-hide_banner', '-loglevel', 'error', '-f', 'lavfi', '-i',
    'color=c=black:s=320x180:r=24,format=yuv420p,geq=lum=20+9*N:cb=128:cr=128',
    '-t', '1', '-c:v', 'libvpx-vp9', mediaPath,
  ], { windowsHide: true })
  const manifest = { items: [{ file: 'clip.webm', mediaType: 'video', title: 'Renderer smoke clip',
    host: 'example.test', url: null, currentTime: 0, capturedAt: 1000, duration: 1, fps: 24,
    memo: '', tags: [] }] }
  const root = join(base, 'dist-web')
  server = createServer((req, res) => {
    try {
      const path = new URL(req.url, 'http://localhost').pathname
      if (path === '/shiori/manifest.json') {
        res.setHeader('Content-Type', 'application/json')
        res.end(JSON.stringify(manifest)); return
      }
      if (path === '/shiori/clip.webm') {
        // 途中から読む要求（Range）に応える。応えないと Chromium はシークできず、コマ送りが 0 秒に戻る。
        const body = readFileSync(mediaPath)
        res.setHeader('Content-Type', 'video/webm')
        res.setHeader('Accept-Ranges', 'bytes')
        const range = /^bytes=(\d*)-(\d*)$/.exec(req.headers.range ?? '')
        if (range) {
          const start = range[1] ? Number(range[1]) : 0
          const end = range[2] ? Math.min(Number(range[2]), body.length - 1) : body.length - 1
          res.writeHead(206, { 'Content-Range': `bytes ${start}-${end}/${body.length}` })
          res.end(body.subarray(start, end + 1)); return
        }
        res.end(body); return
      }
      const relative = decodeURIComponent(path.replace(/^\/shiori\//, '')) || 'index.html'
      const target = resolve(root, relative)
      if (!target.startsWith(root + require('node:path').sep)) { res.writeHead(403).end(); return }
      const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' }
      res.setHeader('Content-Type', types[extname(target)] ?? 'application/octet-stream')
      res.end(readFileSync(target))
    } catch { res.writeHead(404).end() }
  })
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
  await app.whenReady()
  // 画面の外に、前面を奪わずに出す。隠したままだと、再生中に絵が映った知らせ（requestVideoFrameCallback）が
  // 飛び飛びになり、止めた位置の確認が実際の画面と違う結果になる。
  win = new BrowserWindow({ show: false, x: -4000, y: 0, focusable: false, skipTaskbar: true, width: 1280, height: 800,
    webPreferences: { sandbox: true, contextIsolation: true, backgroundThrottling: false } })
  win.showInactive()
  const errors = []
  win.webContents.on('console-message', (event) => { if (event.level === 'error') errors.push(event.message) })
  await win.loadURL(`http://127.0.0.1:${server.address().port}/shiori/`)
  async function evaluate(code) {
    try { return await win.webContents.executeJavaScript(code) } catch (error) { throw new Error(`${error.message}
  in: ${code.slice(0, 200)}`) }
  }
  async function until(code) {
    const limit = Date.now() + 10000
    while (!(await evaluate(code))) {
      if (Date.now() > limit) throw new Error(`Timed out: ${code}`)
      await new Promise((resolve) => setTimeout(resolve, 30))
    }
  }
  await until(`Boolean(document.querySelector('[data-img-id="1"]'))`)
  await new Promise((resolve) => setTimeout(resolve, 500))
  await evaluate(`document.querySelector('[data-img-id="1"]').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))`)
  await until(`Boolean(document.querySelector('video'))`)
  await evaluate(`document.querySelector('video').volume = 0.5`)
  await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true }))`)
  await until(`Math.abs(document.querySelector('video').volume - 0.55) < 0.001`)
  await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))`)
  await until(`Math.abs(document.querySelector('video').volume - 0.5) < 0.001`)
  await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))`)
  await new Promise((resolve) => setTimeout(resolve, 180))
  async function click(label) {
    await evaluate(`(() => {
      const button = [...document.querySelectorAll('button')].find(el => el.textContent.trim() === ${JSON.stringify(label)})
      if (!button) throw new Error('Button missing: ' + ${JSON.stringify(label)})
      button.click()
    })()`)
  }
  async function mouseClick(selector) {
    const { x, y } = await evaluate(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) } })()`)
    win.webContents.sendInputEvent({ type: 'mouseDown', x, y, button: 'left', clickCount: 1 })
    win.webContents.sendInputEvent({ type: 'mouseUp', x, y, button: 'left', clickCount: 1 })
  }
  await checkFrameStepping(evaluate, until, click, mouseClick)
  await evaluate(`void (window.api.getStorageInfo = async () => ({
    captureDir: 'renderer-smoke', captureBytes: 0, thumbnailBytes: 0, dbBytes: 0,
    modelBytes: 0, imageCount: 0, videoCount: 1
  }))`)
  await click('設定')
  await until(`Boolean(document.querySelector('[data-modal]'))`)
  await click('データ')
  await until(`document.body.textContent.includes('ライブラリをエクスポート...')`)
  await until(`document.body.textContent.includes('保存解像度の上限') &&
    ['自動', '1080pまで', '1080pまで（推奨）', '720pまで'].every(label =>
      [...document.querySelectorAll('[data-modal] button')].some(b => b.textContent.trim() === label))`)
  const videoGroup = '[role="group"][aria-label="録画・リプレイ"]'
  await evaluate(`document.querySelector('${videoGroup} button').click()`)
  await until(`document.querySelector('${videoGroup} [role="status"]')?.textContent.includes('コマが欠ける')`)
  await click('1080pまで（推奨）')
  await until(`!document.querySelector('${videoGroup} [role="status"]')`)
  await evaluate(`void (window.api.shareExport = () => new Promise(resolve => { window.finishSmokeExport = resolve }))`)
  await click('ライブラリをエクスポート...')
  await until(`document.body.textContent.includes('エクスポート中...')`)
  await click('情報')
  await evaluate(`window.finishSmokeExport({ canceled: false, count: 1 })`)
  await click('データ')
  await until(`document.body.textContent.includes('1枚をエクスポート')`)
  if (errors.length) throw new Error(errors.join('\n'))
  console.log('Electron renderer: video volume keys, frame stepping, timesheet entry and settings tab lifecycle passed.')
}

// コマ送りを、ビューアとトリミング画面の実画面で押して確かめる。2 つは同じ計算（frameStep.ts）を使い、
// 違うのは抜けで止まるかだけ。ビューアは抜けでも止まって番号に数え、トリミング画面は絵のある行だけを
// 渡る（抜けから切っても ffmpeg は手前の絵を捨て、表の引き継ぎもずれる。docs/SPEC.md「切り出し」）。
//
// 表は 24fps・1 秒の動画（全 24 枚）に対する作り物。6 行目は撮り逃し（5 行目と同じ絵・同じ時刻）、
// 10 行目（9 枚目）の後ろに 2 コマの抜けがあることにする（10・11 枚目は表に出てこない）。
//
// トリミング画面は、押すたびに動画の位置が何枚目かを記録する（シーク先は各コマの真ん中）。
// ビューアは先読みした絵を <canvas> で先に見せ、動画の位置は手が止まってから合わせる（VideoPlayer.tsx の
// VIDEO_SYNC_DEBOUNCE_MS）。押した直後の動画の位置は古いままで正しいので、**見えている絵**を読み、
// 動画の位置は手を止めた後に 1 回だけ確かめる。
async function checkFrameStepping(evaluate, until, click, mouseClick) {
  await evaluate(`void (window.api.saveClipStill = async (id, sec, row) => {
    window.stillRequest = [id, Math.floor(sec * 24), row]
    return true
  })`)
  const rows = [0, 1, 2, 3, 4, 5, 5, 6, 7, 8, 9, ...Array.from({ length: 12 }, (_, i) => 12 + i)]
  await evaluate(`void (window.api.getClipFrames = async () => ({
    pts: ${JSON.stringify(rows)}.map(f => f / 24),
    dur: ${JSON.stringify(rows)}.map(() => 1 / 24),
    sourceBased: true,
    quality: ${JSON.stringify(rows)}.map((_, i) => i === 6 ? 1 : 0),
    gaps: [{ afterIndex: 10, missing: 2, measured: true, animeMissing: 2 }],
  }))`)
  // 読むのはいちばん大きい動画（開いたビューア・トリミング画面。詳細パネルにも同じクリップの小さい動画がある）。
  // 押した後、シークが落ち着いてから位置を読む（人の押す速さ。連打はここでは見ない）。
  const video = `[...document.querySelectorAll('video')].sort((a, b) => b.clientWidth - a.clientWidth)[0]`
  const shownFrame = `Math.round((${video}.currentTime - 1 / 48) * 24)`
  async function press(action, times) {
    const seen = []
    for (let i = 0; i < times; i++) {
      await evaluate(action)
      await until(`!${video}.seeking`)
      await new Promise((resolve) => setTimeout(resolve, 60))
      seen.push(await evaluate(shownFrame))
    }
    return seen
  }
  // 見えている絵（<canvas> が出ていればそれ、無ければ動画）の明るさ。
  const brightness = `(() => {
    const v = ${video}
    const overlay = v.parentElement.querySelector('canvas')
    const shown = overlay && overlay.width > 0 && getComputedStyle(overlay).visibility !== 'hidden' ? overlay : v
    const probe = document.createElement('canvas')
    probe.width = probe.height = 8
    const context = probe.getContext('2d')
    context.drawImage(shown, 0, 0, 8, 8)
    return context.getImageData(4, 4, 1, 1).data[0]
  })()`
  async function pressVisible(action, times, levels) {
    const seen = []
    for (let i = 0; i < times; i++) {
      await evaluate(action)
      await until(`!${video}.seeking`)
      await new Promise((resolve) => setTimeout(resolve, 60))
      const level = await evaluate(brightness)
      seen.push(levels.reduce((best, l, f) => (Math.abs(l - level) < Math.abs(levels[best] - level) ? f : best), 0))
    }
    return seen
  }
  async function expectSettled(what, frame) {
    await new Promise((resolve) => setTimeout(resolve, 500))
    await until(`!${video}.seeking`)
    expectFrames(what, [await evaluate(shownFrame)], [frame])
  }
  function expectFrames(what, actual, expected) {
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
      throw new Error(`${what}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
    }
  }
  // 流れている動画を、映った絵 f（何枚目か）が条件に合った瞬間に止め、f を返す。
  const playUntil = (condition) => `new Promise((resolve, reject) => {
    const v = ${video}
    const timer = setTimeout(() => reject(new Error('no matching picture')), 5000)
    const tick = (_now, meta) => {
      const f = Math.round(meta.mediaTime * 24)
      if (${condition}) { v.pause(); clearTimeout(timer); resolve(f) } else v.requestVideoFrameCallback(tick)
    }
    v.requestVideoFrameCallback(tick)
  })`
  const key = (target, k) => `${target}.dispatchEvent(new KeyboardEvent('keydown', { key: '${k}', bubbles: true }))`

  // タイムシート：再生中に打つと、止まって、見えている絵のコマに入る（再生を始めたコマではない）。
  // 7 枚目は撮り逃し（6 枚目と同じ絵）。前からある記入を消せるが、新しくは打てない。18 枚目は抜け。
  async function checkTimesheet() {
    const send = (k, init = '') => evaluate(`void document.body.dispatchEvent(new KeyboardEvent('keydown', { key: '${k}', ${init} bubbles: true, cancelable: true }))`)
    await evaluate(`void (() => {
      window.smokeSheetApi = { frames: window.api.getClipFrames, get: window.api.getTimesheet, save: window.api.saveTimesheet }
      const f = Array.from({ length: 24 }, (_, i) => i).filter(i => i !== 18)
      window.api.getClipFrames = async () => ({ pts: f.map(i => (i === 7 ? 6 : i) / 24), dur: f.map(() => 1 / 24),
        sourceBased: true, quality: f.map(i => i === 7 ? 1 : 0), gaps: [{ afterIndex: 17, missing: 1, measured: true, animeMissing: 1 }] })
      window.api.getTimesheet = async () => '[[2,"5"],[7,"9"]]'
      window.api.saveTimesheet = async (_id, data) => { window.smokeSheet = JSON.parse(data) }
      window.smokeSheet = [[2, '5'], [7, '9']]
    })()`)
    const sheet = () => evaluate(`window.smokeSheet.map(m => m[0] + ':' + (m[1] ?? ''))`)
    const toggle = `document.querySelector('button[title="タイムシートの表示を切り替える"]')`
    await evaluate(`document.querySelector('[data-img-id="1"]').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))`)
    await until(`document.querySelectorAll('video').length === 2 && Boolean(${toggle})`)
    await evaluate(`void (${video}.pause(), ${video}.currentTime = 2.5 / 24)`)
    await until(`!${video}.seeking`)
    await new Promise((resolve) => setTimeout(resolve, 200))
    await evaluate(`${toggle}.click()`)
    await until(`Boolean(document.querySelector('[data-timesheet]'))`)
    // 実測は23行。抜けの空欄を含む24コマが見出しにも出る。
    const count = await evaluate(`[...document.querySelectorAll('[data-timesheet] span')].find(e => e.textContent.includes(' 枚 / '))?.textContent`)
    if (count !== '2 枚 / 24 コマ') throw new Error(`timesheet count including gap: ${count}`)
    // 記入のあるコマの Enter は進むだけ。押しっぱなしでも打たない。
    await send('Enter')
    for (let i = 0; i < 3; i++) await send('Enter', 'repeat: true,')
    expectFrames('sheet Enter on a typed cell', await sheet(), ['2:5', '7:9'])
    // 再生中に打つ。
    await new Promise((resolve) => setTimeout(resolve, 500))
    await evaluate(`void document.body.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', code: 'Space', bubbles: true }))`)
    const typedAt = await evaluate(playUntil('f >= 11').replace('v.pause()', `document.body.dispatchEvent(new KeyboardEvent('keydown', { key: '8', bubbles: true, cancelable: true }))`))
    await new Promise((resolve) => setTimeout(resolve, 300))
    await until(`!${video}.seeking`)
    if (!(await evaluate(`${video}.paused`))) throw new Error('typing in the sheet did not stop the video')
    const text = await evaluate(`[...document.querySelectorAll('span')].map(e => e.textContent).filter(t => /^コマ \\d+ /.test(t)).pop() ?? ''`)
    const level = await evaluate(brightness)
    const shown = levels.reduce((best, l, f) => (Math.abs(l - level) < Math.abs(levels[best] - level) ? f : best), 0)
    await send('Enter')
    const typed = (await sheet()).find((m) => m.endsWith(':8'))
    expectFrames('sheet typed during playback (seen, number, picture, entry)',
      [typedAt, Number(/\d+/.exec(text)?.[0]) - 1, shown, typed], [typedAt, typedAt, typedAt, `${typedAt}:8`])
    // 撮り逃しのコマ。
    for (let i = 0; i < 24; i++) await send('ArrowUp')
    for (let i = 0; i < 7; i++) await send('ArrowDown')
    await send('4')
    await send('Enter')
    await send('ArrowUp')
    if ((await sheet()).find((m) => m.startsWith('7:')) !== '7:9') throw new Error('sheet accepted an entry on a missed frame')
    await send('Backspace')
    if ((await sheet()).some((m) => m.startsWith('7:'))) throw new Error('sheet entry on a missed frame cannot be deleted')
    // 元に戻す：離れたコマから押しても、変わったコマへ移って戻る。一覧側（window で同じキーを聞く）へは流さない。
    await evaluate(`void (window.smokeLeaked = 0, window.addEventListener('keydown', window.smokeLeak = (e) => { if (/^[zy]$/i.test(e.key)) window.smokeLeaked++ }))`)
    const row = async () => Number(/\d+/.exec(await evaluate(`[...document.querySelectorAll('span')].map(e => e.textContent).filter(t => /^コマ \\d+ /.test(t)).pop() ?? ''`))?.[0]) - 1
    const settled = async () => { await new Promise((resolve) => setTimeout(resolve, 300)); await until(`!${video}.seeking`) }
    const all = ['2:5', '7:9', `${typedAt}:8`]
    for (let i = 0; i < 3; i++) await send('ArrowDown')
    await send('z', 'ctrlKey: true,')
    await settled()
    expectFrames('sheet undo of a deletion (entries, frame)', [...await sheet(), await row()], [...all, 7])
    await send('z', 'ctrlKey: true,')
    await settled()
    expectFrames('sheet undo of an entry (entries, frame)', [...await sheet(), await row()], ['2:5', '7:9', typedAt])
    // 入力中の文字は、確定した記入と別に消える。
    await send('4')
    await send('z', 'ctrlKey: true,')
    expectFrames('sheet undo while typing', await sheet(), ['2:5', '7:9'])
    await send('y', 'ctrlKey: true,')
    await send('Z', 'ctrlKey: true, shiftKey: true,')
    await settled()
    expectFrames('sheet redo (entries, frame, leaked keys)', [...await sheet(), await row(), await evaluate(`window.smokeLeaked`)], ['2:5', `${typedAt}:8`, 7, 0])
    await evaluate(`window.removeEventListener('keydown', window.smokeLeak)`)
    await send('End')
    await settled()
    expectFrames('sheet End', [await row()], [23])
    await send('6')
    await send('Home')
    await settled()
    expectFrames('sheet Home commits at end', [await row(), (await sheet()).at(-1)], [0, '22:6'])
    // 撮り逃しのすぐ手前（6 枚目）が映っているときに打てば 6 枚目に入る。次の絵（表に無い 7 枚目）を見て打っても、
    // 6 枚目には入らない。流しながらコマ送りで選んだ撮り逃しのコマは、止まった後も手前へ戻らない。
    const label = () => evaluate(`[...document.querySelectorAll('span')].map(e => e.textContent).filter(t => /^コマ \\d+ /.test(t)).pop() ?? ''`)
    const pressAt = async (f, k) => {
      await send('Home')
      await new Promise((resolve) => setTimeout(resolve, 400))
      await until(`!${video}.seeking`)
      await evaluate(`void (${video}.playbackRate = 0.25, document.body.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', code: 'Space', bubbles: true })))`)
      await evaluate(playUntil(`f >= ${f}`).replace('v.pause()', `document.body.dispatchEvent(new KeyboardEvent('keydown', { key: '${k}', bubbles: true, cancelable: true }))`))
      await new Promise((resolve) => setTimeout(resolve, 300))
      await until(`!${video}.seeking`)
      return Number(/\d+/.exec(await label())?.[0]) - 1
    }
    const before = await sheet()
    expectFrames('sheet typed on the picture before a missed frame', [await pressAt(6, '3')], [6])
    await send('Enter')
    expectFrames('sheet entry before a missed frame', (await sheet()).filter((m) => !before.includes(m)), ['6:3'])
    await send('ArrowUp')
    await send('Backspace')
    expectFrames('sheet typed on a picture outside the table', [await pressAt(7, '3')], [7])
    await send('Enter')
    expectFrames('sheet has no entry for that picture', await sheet(), before)
    // 抜けの途中の絵を見て打っても、手前（17 枚目）に入らない。番号は抜けの中、絵は手前のコマのものになる。
    expectFrames('sheet typed on a picture inside a gap', [await pressAt(18, '3')], [18])
    const inGap = await evaluate(brightness)
    expectFrames('picture shown inside a gap', [levels.reduce((best, l, f) => (Math.abs(l - inGap) < Math.abs(levels[best] - inGap) ? f : best), 0)], [17])
    await send('Enter')
    expectFrames('sheet has no entry for a gap', await sheet(), before)
    expectFrames('frame step onto a missed frame while playing', [await pressAt(6, '.')], [7])
    await evaluate(`void (${video}.playbackRate = 1)`)
    await evaluate(`void Object.assign(window.api, { getClipFrames: window.smokeSheetApi.frames, getTimesheet: window.smokeSheetApi.get, saveTimesheet: window.smokeSheetApi.save })`)
    await send('Escape')
    await until(`!document.querySelector('[data-timesheet]')`)
    await send('Escape')
    await new Promise((resolve) => setTimeout(resolve, 180))
  }

  await evaluate(`document.querySelector('[data-img-id="1"]').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))`)
  await until(`document.querySelectorAll('video').length === 2`)
  await new Promise((resolve) => setTimeout(resolve, 300))
  // ビューアは開くと流れ始めるので、止める。各コマの明るさを控え、先頭へ戻してから押す。
  await evaluate(`${video}.pause()`)
  const levels = []
  for (let f = 0; f < 24; f++) {
    await evaluate(`void (${video}.currentTime = ${(f + 0.5) / 24})`)
    await until(`!${video}.seeking`)
    await new Promise((resolve) => setTimeout(resolve, 40))
    levels.push(await evaluate(brightness))
  }
  if (levels.some((l, f) => f > 0 && l - levels[f - 1] < 5)) throw new Error(`frames are not distinguishable: ${levels}`)
  await evaluate(`void (${video}.currentTime = 0)`)
  await until(`!${video}.seeking`)
  await new Promise((resolve) => setTimeout(resolve, 100))
  // ビューア：撮り逃しの行では同じ絵のまま 1 つ進み、9 枚目の後ろの抜けでは 2 回止まる。
  async function expectStillBlocked(reason) {
    await evaluate(`void (window.stillRequest = null, document.querySelector('button[aria-label="このコマを静止画として保存"]').click())`)
    if (await evaluate('window.stillRequest !== null')) throw new Error('Saved wrong still at ' + reason)
  }
  expectFrames('viewer reused', await pressVisible(key('window', '.'), 6, levels), [1, 2, 3, 4, 5, 5])
  await expectStillBlocked('reused frame')
  expectFrames('viewer gap', await pressVisible(key('window', '.'), 5, levels), [6, 7, 8, 9, 9])
  await expectStillBlocked('gap')
  expectFrames('viewer after gap', await pressVisible(key('window', '.'), 2, levels), [9, 12])
  await evaluate(`document.querySelector('button[aria-label="このコマを静止画として保存"]').click()`)
  expectFrames('save displayed picture after stepping', await evaluate('window.stillRequest'), [1, 12, 11])
  await expectSettled('viewer . settled', 12)
  expectFrames('viewer ,', await pressVisible(key('window', ','), 4, levels), [9, 9, 9, 8])
  await expectSettled('viewer , settled', 8)
  await evaluate(key('window', 'Escape'))
  await new Promise((resolve) => setTimeout(resolve, 180))

  // 番号のコマが使っていない絵で止まってから、1 コマ進めて戻る。戻ったら、使っている方の絵が出る。
  // 1 コマにつき絵が 2 枚ある録画に見立て、表は偶数枚目だけを使う（番号 3 は 6 枚目。7 枚目で止める）。
  // 表は止めた後に渡す（先に渡すと、止める前に作った正しい絵が残っていて確かめられない）。
  await evaluate(`void (() => {
    const original = window.api.getClipFrames
    const pts = Array.from({ length: 12 }, (_, k) => (2 * k) / 24)
    window.api.getClipFrames = () => new Promise((resolve) => {
      window.releaseSmokeFrames = () => {
        window.api.getClipFrames = original
        resolve({ pts, dur: pts.map(() => 1 / 24), sourceBased: true, quality: pts.map(() => 0), gaps: [] })
      }
    })
  })()`)
  await evaluate(`document.querySelector('[data-img-id="1"]').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))`)
  await until(`document.querySelectorAll('video').length === 2 && Boolean(window.releaseSmokeFrames)`)
  await until(`${video}.readyState >= 2`)
  await evaluate(`void (${video}.pause(), ${video}.currentTime = 7.5 / 24)`)
  await until(`!${video}.seeking`)
  await new Promise((resolve) => setTimeout(resolve, 100))
  await evaluate(`window.releaseSmokeFrames()`)
  await new Promise((resolve) => setTimeout(resolve, 300))
  expectFrames('viewer . from an unused picture', await pressVisible(key('window', '.'), 1, levels), [8])
  expectFrames('viewer , back to the used picture', await pressVisible(key('window', ','), 1, levels), [6])
  await expectSettled('viewer , back settled', 6)
  await evaluate(key('window', 'Escape'))
  await new Promise((resolve) => setTimeout(resolve, 180))

  // 通常再生では表にない絵の上でも時刻を保つ。表は 2,4,…,20 枚目だけを使い、0・1 枚目（表の始まる前）、奇数枚目、
  // 21 枚目より後ろ（最後のコマより後）は使わない絵。開いた直後・一時停止・再生し終えたときの 3 つを見る。
  const used = Array.from({ length: 10 }, (_, k) => 2 * k + 2)
  await evaluate(`void (() => {
    window.smokeGetClipFrames = window.api.getClipFrames
    const pts = ${JSON.stringify(used)}.map(f => f / 24)
    const table = { pts, dur: pts.map(() => 1 / 24), sourceBased: true, quality: pts.map(() => 0), gaps: [] }
    window.api.getClipFrames = () => new Promise((resolve) => { window.releaseSmokeFrames = () => resolve(table) })
    window.releaseSmokeFrames = null
  })()`)
  async function expectStopped(what, number, sec, picture) {
    await new Promise((resolve) => setTimeout(resolve, 200))
    await until(`!${video}.seeking`)
    const text = await evaluate(`[...document.querySelectorAll('span')].map(e => e.textContent).filter(t => /^コマ \\d+ /.test(t)).pop() ?? ''`)
    const level = await evaluate(brightness)
    const shown = levels.reduce((best, l, f) => (Math.abs(l - level) < Math.abs(levels[best] - level) ? f : best), 0)
    const time = await evaluate(`${video}.currentTime`)
    if (Math.abs(time - sec) > 0.001) throw new Error(what + ': expected time ' + sec + ', got ' + time)
    expectFrames(what + ' (number, picture)', [Number(/\d+/.exec(text)?.[0]), shown], [number, picture])
  }
  await evaluate(`document.querySelector('[data-img-id="1"]').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))`)
  await until(`document.querySelectorAll('video').length === 2 && Boolean(window.releaseSmokeFrames)`)
  await until(`${video}.readyState >= 2`)
  await evaluate(`void (${video}.pause(), ${video}.currentTime = 0)`)
  await until(`!${video}.seeking`)
  await evaluate(`window.releaseSmokeFrames()`)
  await expectStopped('viewer opened before the first row', 1, 0, 0)
  // バーの中央は録画時間の半分。素材の最終コマの時刻に引きずられない。
  await evaluate(`void (() => {
    const label = [...${video}.parentElement.querySelectorAll('span')].find(e => /^\\d+:\\d+ \\/ \\d+:\\d+$/.test(e.textContent))
    const track = label.previousElementSibling
    const rect = track.getBoundingClientRect()
    track.setPointerCapture = () => {}
    track.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientX: rect.left + rect.width / 2 }))
    window.dispatchEvent(new PointerEvent('pointerup'))
  })()`)
  await until(`!${video}.seeking`)
  const middle = await evaluate(`${video}.currentTime / ${video}.duration`)
  if (Math.abs(middle - 0.5) > 0.005) throw new Error('viewer seek ratio ' + middle)
  await evaluate(`void (${video}.currentTime = 0)`)
  await until(`!${video}.seeking`)
  // 使わない絵が映った瞬間に止める。
  await evaluate(`${video}.play()`)
  const [stoppedAt, pausedSec] = await evaluate(playUntil('f >= 7 && f % 2 === 1').replace('resolve(f)', 'resolve([f, v.currentTime])'))
  await expectStopped('viewer paused', (stoppedAt - 1) / 2, pausedSec, stoppedAt)
  await evaluate(`new Promise((resolve) => { const v = ${video}; v.addEventListener('ended', () => resolve(), { once: true }); void v.play() })`)
  await expectStopped('viewer played to the end', used.length, await evaluate(`${video}.duration`), 23)
  const timeLabel = () => evaluate(`[...document.querySelectorAll('span')].map(e => e.textContent).find(t => /^\\d+:\\d+ \\/ \\d+:\\d+$/.test(t))`)
  expectFrames('elapsed time at natural end', [await timeLabel()], ['0:01 / 0:01'])
  // 再生し終わった後も、もう一度押せば先頭から流れる。
  await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', code: 'Space', bubbles: true }))`)
  await until(`!${video}.paused`)
  const restarted = await evaluate(`${video}.currentTime`)
  if (restarted > 0.5) throw new Error(`viewer replay started at ${restarted}s instead of the beginning`)
  await evaluate(`${video}.pause()`)
  await until(`!${video}.seeking`)
  expectFrames('elapsed time after restart', [await timeLabel()], ['0:00 / 0:01'])
  await evaluate(`void (window.api.getClipFrames = window.smokeGetClipFrames)`)
  await evaluate(key('window', 'Escape'))
  await new Promise((resolve) => setTimeout(resolve, 180))

  await checkTimesheet()

  // 閉じた Escape で選択も外れるので、選び直して詳細パネルのボタンから開く。選択は本物のマウス操作でしか動かない。
  await mouseClick('[data-img-id="1"]')
  await until(`[...document.querySelectorAll('button')].some(b => b.textContent.trim() === '動画を編集')`)
  await click('動画を編集')
  await until(`Boolean(document.querySelector('video')) && document.body.textContent.includes('+1f')`)
  await new Promise((resolve) => setTimeout(resolve, 300))
  // トリミング画面：撮り逃しの行には止まるが、抜けでは止まらず 9 枚目から 12 枚目へ渡る。
  expectFrames('trimmer .', await press(key('document', '.'), 12), [1, 2, 3, 4, 5, 5, 6, 7, 8, 9, 12, 13])
  expectFrames('trimmer ,', await press(key('document', ','), 3), [12, 9, 8])
  // 表にない絵で止まったら、現在位置を IN/OUT にしたときの絵に揃える。
  await evaluate(key('document', ' '))
  await evaluate(playUntil('f === 10 || f === 11'))
  await new Promise((resolve) => setTimeout(resolve, 200))
  await until(`!${video}.seeking`)
  const trimLevel = await evaluate(brightness)
  const trimFrame = levels.reduce((best, l, f) => Math.abs(l - trimLevel) < Math.abs(levels[best] - trimLevel) ? f : best, 0)
  expectFrames('trimmer paused between rows', [trimFrame], [9])
  // 再生して止めた後のコマ送りは、止めた位置から動く（再生を始めた位置からではない）。
  await evaluate(key('document', ' '))
  const paused = await evaluate(playUntil('f >= 14'))
  expectFrames('trimmer . after playback', await press(key('document', '.'), 1), [paused + 1])
  await evaluate(key('document', ' '))
  const pausedAgain = await evaluate(playUntil('f >= 14 && f <= 20'))
  expectFrames('trimmer , after playback', await press(key('document', ','), 1), [pausedAgain - 1])
  const stepButton = (card, label) => `[...document.querySelectorAll('button')].filter(b => b.textContent.trim() === '${label}')[${card}].click()`
  // 「開始にする」の直後にコマ送りしても、指定は残る（0.2 秒待ってから決めていた頃は黙って取り消された）。
  // 再生しながら押したときは、止まって映っている絵の行に決まる。
  async function expectBoundary(what, boundary, frame) {
    const time = `[...document.querySelectorAll('span')].filter(e => e.textContent === '${boundary}').map(e => e.nextElementSibling?.textContent ?? '').find(t => /^\\d+:/.test(t))`
    await new Promise((resolve) => setTimeout(resolve, 300))
    expectFrames(what, [await evaluate(time)], [`0:${(frame / 24).toFixed(2).padStart(5, '0')}`])
  }
  const here = (await press(key('document', ','), 1))[0]
  await evaluate(`${key('document', 'i')}; ${key('document', '.')}`)
  await expectBoundary('trimmer I then .', 'IN', here)
  await evaluate(key('document', ' '))
  const inAt = await evaluate(playUntil('f >= 14 && f <= 20').replace('v.pause()', key('document', 'i')))
  await expectBoundary('trimmer I during playback', 'IN', inAt)
  if (!(await evaluate(`${video}.paused`))) throw new Error('trimmer I during playback did not stop the video')
  // 開始を先頭へ戻し、下の ±1f の確認を同じ所から始める。
  await press(stepButton(0, '−1f'), 24)
  // 開始（左の ±1f）と終了（右の ±1f）。終了は末尾の 23 枚目から戻り、開始（12 枚目）の 1 行後ろで止まる。
  expectFrames('trimmer IN +1f', await press(stepButton(0, '+1f'), 11), [1, 2, 3, 4, 5, 5, 6, 7, 8, 9, 12])
  expectFrames('trimmer OUT -1f', await press(stepButton(1, '−1f'), 12), [22, 21, 20, 19, 18, 17, 16, 15, 14, 13, 13, 13])
  const outAt = (await press(key('document', '.'), 3))[2]
  await evaluate(`${key('document', 'o')}; ${key('document', ',')}`)
  await expectBoundary('trimmer O then ,', 'OUT', outAt)
  await evaluate(key('document', 'Escape'))
  await until(`document.body.textContent.includes('閉じる')`)
  await click('閉じる')
  await until(`!document.body.textContent.includes('+1f')`)
}

run().then(() => 0, (error) => { console.error(error); return 1 }).then((code) => {
  win?.destroy()
  server?.close()
  try { unlinkSync(mediaPath); rmdirSync(mediaDir) } catch {}
  app.exit(code)
})
