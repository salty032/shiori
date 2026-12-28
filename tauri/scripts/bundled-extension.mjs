import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'

// Old release directories survive rebuilds. Never fall back to a previous layout,
// even if its manifest has the same version as the current sources.
export function bundledExtension(root) {
  const tauri = join(root, 'tauri/src-tauri')
  const { bundle: { resources } } = JSON.parse(readFileSync(join(tauri, 'tauri.conf.json'), 'utf8'))
  const dest = resources['../../extension/*.json']
  assert.ok(dest, 'Missing extension destination in tauri.conf.json')
  for (const suffix of ['js', 'png']) {
    assert.equal(resources['../../extension/*.' + suffix], dest, 'Extension resources must be together')
  }
  const staged = join(tauri, 'target/release', dest)
  const source = join(root, 'extension')
  const files = dir => readdirSync(dir).filter(name => /\.(js|json|png)$/.test(name)).sort()
  const expected = files(source)
  assert.deepEqual(files(staged), expected, 'Rebuild the release: extension file list differs')
  for (const name of expected) {
    assert.ok(readFileSync(join(staged, name)).equals(readFileSync(join(source, name))),
      'Rebuild the release: stale extension file ' + name)
  }
  return staged
}
