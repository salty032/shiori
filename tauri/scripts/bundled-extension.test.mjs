import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { bundledExtension } from './bundled-extension.mjs'

test('配布先の変更後、旧配置や同じ版の古い拡張では試験を開始しない', t => {
  const root = mkdtempSync(join(tmpdir(), 'shiori-bundle-test-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const tauri = join(root, 'tauri/src-tauri')
  const release = join(tauri, 'target/release')
  function stage(dir, script) {
    mkdirSync(dir, { recursive: true })
    writeFileSync(join(dir, 'manifest.json'), '{"version":"2.0.0"}')
    writeFileSync(join(dir, 'background.js'), script)
  }
  function configure(dest) {
    const resources = {}
    for (const ext of ['js', 'json', 'png']) resources['../../extension/*.' + ext] = dest
    writeFileSync(join(tauri, 'tauri.conf.json'), JSON.stringify({ bundle: { resources } }))
  }
  stage(join(root, 'extension'), 'current')
  stage(join(release, 'extension'), 'current')
  configure('extension/')
  assert.equal(bundledExtension(root), join(release, 'extension/'))
  configure('resources/extension/')
  assert.throws(() => bundledExtension(root), { code: 'ENOENT' })
  const dest = join(release, 'resources/extension/')
  stage(dest, 'old')
  assert.throws(() => bundledExtension(root), /stale extension file background.js/)
  stage(dest, 'current')
  assert.equal(bundledExtension(root), dest)
})
