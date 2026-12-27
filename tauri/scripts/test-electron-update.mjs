// Offline rehearsal using the Electron v1 updater. Only the HTTP transport and
// app environment are replaced. Never launch the downloaded installer.
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { createServer, request } from 'node:http'
import { once } from 'node:events'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { basename, join, resolve } from 'node:path'

const require = createRequire(new URL('../../app/package.json', import.meta.url))
const { NsisUpdater } = require('electron-updater/out/NsisUpdater')
const { ElectronHttpExecutor } = require('electron-updater/out/electronHttpExecutor')
// electron-updater asks this for the Windows version. The build machine's own version
// must not decide the result.
const os = require('node:os')
const exe = resolve(process.argv[2])
const feed = readFileSync(process.argv[3], 'utf8')
const version = JSON.parse(readFileSync(new URL('../src-tauri/tauri.conf.json', import.meta.url))).version
assert.equal(basename(exe), `Shiori_${version}_x64-setup.exe`)
const bytes = readFileSync(exe)
const hash = data => createHash('sha512').update(data).digest('base64')
const base = '/salty032/shiori/releases'
const old = '1.9.3'
const seen = []
let latest = old
let damaged = true
const server = createServer((req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname
  seen.push(path)
  const send = body => {
    res.setHeader('content-length', Buffer.byteLength(body))
    res.end(body)
  }
  if (path === base + '.atom') {
    return send('<feed>' + [version, old].map(v =>
      `<entry><title>Shiori ${v}</title><link href="https://github.com${base}/tag/v${v}"/><content>Test</content></entry>`
    ).join('') + '</feed>')
  }
  if (path === base + '/latest') return send(JSON.stringify({ tag_name: 'v' + latest }))
  if (path === base + '/download/v' + old + '/latest.yml') return send('version: ' + old)
  if (path === base + '/download/v' + version + '/latest.yml') return send(feed)
  if (path === base + '/download/v' + version + '/' + basename(exe)) {
    if (!damaged) return send(bytes)
    const broken = Buffer.from(bytes)
    broken[broken.length - 1] ^= 1
    return send(broken)
  }
  // The Tauri bundle has no Electron differential blockmap.
  res.writeHead(404)
  res.end()
})

const dir = mkdtempSync(join(tmpdir(), 'shiori-updater-test-'))
try {
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const config = join(dir, 'app-update.yml')
  writeFileSync(config, 'updaterCacheDirName: Shiori-updater')
  const updater = new NsisUpdater(null, {
    version: old, name: 'Shiori', isPackaged: true, whenReady: async () => {},
    userDataPath: dir, baseCachePath: dir, appUpdateConfigPath: config,
    onQuit: () => assert.fail('Installing on quit must stay disabled'),
  })
  updater.autoInstallOnAppQuit = false
  updater.logger = null
  updater.httpExecutor = new ElectronHttpExecutor()
  updater.httpExecutor.createRequest = (options, callback) =>
    request({ hostname: '127.0.0.1', port: server.address().port, path: options.path }, callback)
  updater.setFeedURL({ provider: 'github', owner: 'salty032', repo: 'shiori' })
  // An Atom entry alone must not update users of the previous stable release.
  const held = await updater.checkForUpdates()
  assert.equal(held.updateInfo.version, old)
  assert.equal(held.isUpdateAvailable, false)
  assert(!held.downloadPromise)
  assert(!seen.some(p => p.includes('/download/v' + version + '/')))

  // Simulate GitHub designating the candidate as latest, only on loopback.
  latest = version
  // Windows 10 (last build) must keep v1.9.x: no offer and no download.
  os.release = () => '10.0.19045'
  const windows10 = await updater.checkForUpdates()
  assert.equal(windows10.updateInfo.version, version)
  assert.equal(windows10.isUpdateAvailable, false)
  assert(!windows10.downloadPromise)
  assert(!seen.some(p => p.endsWith('.exe')))

  // The first Windows 11 build gets the update.
  os.release = () => '10.0.22000'
  const offered = await updater.checkForUpdates()
  assert.equal(offered.updateInfo.version, version)
  assert.equal(offered.updateInfo.files[0].size, bytes.length)
  assert.equal(offered.updateInfo.sha512, hash(bytes))
  await assert.rejects(offered.downloadPromise, { code: 'ERR_CHECKSUM_MISMATCH' })
  assert(!updater.installerPath)
  damaged = false
  const [download] = await updater.downloadUpdate()
  assert.equal(hash(readFileSync(download)), hash(bytes))
  assert(seen.includes(base + '/download/v' + version + '/' + basename(exe)))
  console.log('Electron update rehearsal passed', seen)
} finally {
  server.close()
  server.closeAllConnections()
  rmSync(dir, { recursive: true, force: true })
}
