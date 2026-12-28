// Windows, Node 24, Edge and dependencies from app/package-lock.json.
// Run with --upgrade to switch from tag v1.9.3 during playback.
// --bundled selects the staged extension from a completed Tauri release build.
import assert from 'node:assert/strict'
import { spawn, execFileSync } from 'node:child_process'
import { once } from 'node:events'
import { cpSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync, rmSync } from 'node:fs'
import { createServer } from 'node:http'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import { bundledExtension } from './bundled-extension.mjs'

const root = fileURLToPath(new URL('../../', import.meta.url))
const source = process.argv.includes('--bundled') ? bundledExtension(root) : join(root, 'extension')
const { WebSocketServer } = createRequire(join(root, 'app/package.json'))('ws')
const dir = mkdtempSync(join(tmpdir(), 'shiori-edge-test-'))
const profile = join(dir, 'profile')
const ext = join(dir, 'extension')
const messages = []
const connections = []
let edge
let playing = true
const site = createServer((req, res) => {
  if (req.url === '/state') return res.end(playing ? 'play' : 'pause')
  res.setHeader('Content-Type', 'text/html')
  res.end(`<!doctype html><title>Shiori test</title>
    <video autoplay muted loop width="640" height="360" src="data:video/webm;base64,${clip}"></video>
    <script>
      const v = document.querySelector('video')
      setInterval(async () => {
        const run = await (await fetch('/state', {cache: 'no-store'})).text()
        if (run === 'pause') v.pause()
        else if (v.paused) v.play()
      }, 150)
    </script>`)
})
let clip
const ws = new WebSocketServer({host: '127.0.0.1', port: 0})
ws.on('connection', socket => {
  connections.push(socket)
  socket.on('message', data => messages.push(JSON.parse(data)))
})
async function waitFor(label, check) {
  for (let n = 0; n < 160; n++) {
    if (edge.exitCode != null) throw Error('Edge exited ' + edge.exitCode)
    const result = check()
    if (result) return result
    await delay(75)
  }
  throw Error('Timed out: ' + label + ', connections=' + connections.length +
    ', events=' + JSON.stringify([...new Set(messages.map(m => m.type))]))
}
function send(type, data = {}) {
  connections.at(-1).send(JSON.stringify({type, ...data}))
}
try {
  await once(ws, 'listening')
  clip = execFileSync(join(root, 'app/resources/ffmpeg.exe'), [
    '-loglevel', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=24',
    '-t', '3', '-c:v', 'libvpx', '-deadline', 'realtime', '-f', 'webm', 'pipe:1'
  ]).toString('base64')
  site.listen(0, '127.0.0.1')
  await once(site, 'listening')
  const upgrade = process.argv.includes('--upgrade')
  function stageExtension(old) {
    if (old) {
      mkdirSync(ext)
      const git = (...args) => execFileSync('git', args, { cwd: root })
      for (const name of git('ls-tree', '--name-only', 'v1.9.3:extension').toString().trim().split(/\r?\n/)) {
        assert.match(name, /^[a-z0-9-]+\.(js|json|png)$/)
        writeFileSync(join(ext, name), git('show', 'v1.9.3:extension/' + name))
      }
    } else {
      cpSync(source, ext, { recursive: true })
    }
    // Only the port changes. Never connect to an installed Shiori process.
    const bg = join(ext, 'background.js')
    const script = readFileSync(bg, 'utf8')
    assert.match(script, /^const WS_PORTS = \[[\d, ]+\]$/m)
    writeFileSync(bg, script.replace(/^const WS_PORTS = \[[\d, ]+\]$/m, 'const WS_PORTS = ['+ws.address().port+']'))
  }
  stageExtension(upgrade)
  const browser = process.env.EDGE_PATH || join(process.env['ProgramFiles(x86)'], 'Microsoft/Edge/Application/msedge.exe')
  edge = spawn(browser, [
    '--headless=new', '--no-first-run', '--no-default-browser-check', '--disable-background-networking',
    '--disable-sync', '--disable-component-update', '--remote-debugging-port=0',
    '--user-data-dir='+profile, '--disable-extensions-except='+ext, '--load-extension='+ext,
    'http://localhost:'+site.address().port+'/'
  ], {windowsHide: true, stdio: 'ignore'})
  // v1.9.3 sends the current time but does not send the playing flag.
  const tc = await waitFor('playback', () => messages.find(m =>
    m.type === 'timecode' && m.videoRect && (upgrade ? m.currentTime > 0 : m.playing)))
  assert.equal(tc.videoSize.width, 640)
  assert.equal(tc.videoSize.height, 360)
  console.log('Video detected', tc.version, tc.videoSize)
  if (upgrade) {
    assert.equal(tc.version, '1.9.3')
    stageExtension(false)
    send('reload-extension')
    const version = JSON.parse(readFileSync(join(ext, 'manifest.json'), 'utf8')).version
    await waitFor('updated timecode on the same page', () =>
      messages.some(m => m.type === 'timecode' && m.version === version && m.playing && m.videoRect))
    console.log('Extension updated on the playing tab', version)
  }
  send('pre-capture', { holdMs: 800, video: false })
  send('request-timecode', {requestId: 'still', immediate: false})
  await waitFor('still', () => messages.some(m => m.requestId === 'still' && m.type === 'timecode'))
  send('post-capture', { immediate: true })
  send('pre-capture', { holdMs: 5000, video: true })
  send('clip-arming', { label: 'Preparing' })
  send('clip-armed', {requestId: 'armed'})
  await waitFor('armed', () => messages.some(m => m.type === 'clip-armed-painted' && m.requestId === 'armed'))
  send('post-capture', {immediate: true})
  send('replay-frames', {active: true})
  const frameCount = () => messages.filter(m => m.type === 'frame').length
  const start = frameCount()
  await waitFor('replay frames', () => frameCount() >= start + 12)
  console.log('Still request, recording overlay and replay frames passed')
  playing = false
  await waitFor('paused', () => messages.findLast(m => m.type === 'timecode')?.playing === false)
  playing = true
  await waitFor('resumed', () => messages.findLast(m => m.type === 'timecode')?.playing === true)
  const before = connections.length
  connections.at(-1).close()
  await waitFor('reconnect', () => connections.length > before)
  const afterReconnect = frameCount()
  send('replay-frames', { active: true })
  await waitFor('replay restarted', () => frameCount() >= afterReconnect + 5)
  send('replay-frames', { active: false })
  send('request-timecode', {requestId: 'after', immediate: true})
  await waitFor('after reconnect', () => messages.some(m => m.requestId === 'after' && m.playing))
  await delay(350)
  const count = frameCount()
  await delay(600)
  assert.equal(frameCount(), count)
  send('notice', {level: 'info', message: 'Replay test', id: 'reconnected'})
  await waitFor('notice', () => messages.some(m => m.type === 'notice-shown' && m.requestId === 'reconnected'))
  console.log('Pause, resume, reconnect and stopping replay frames passed')
} finally {
  if (edge && edge.exitCode == null && edge.pid) {
    try {
      const [port, path] = readFileSync(join(profile, 'DevToolsActivePort'), 'utf8').trim().split(/\r?\n/)
      const control = new WebSocket('ws://127.0.0.1:'+port+path)
      await once(control, 'open', {signal: AbortSignal.timeout(2000)})
      control.send(JSON.stringify({id: 1, method: 'Browser.close'}))
      await once(edge, 'exit', {signal: AbortSignal.timeout(5000)})
    } catch {
      if (edge.exitCode == null) edge.kill()
    }
  }
  for (const c of connections) c.terminate()
  ws.close()
  site.close()
  site.closeAllConnections()
  rmSync(dir, {recursive: true, force: true, maxRetries: 8, retryDelay: 250})
}
