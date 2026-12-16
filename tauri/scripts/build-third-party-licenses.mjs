// Generates redist/THIRD-PARTY-LICENSES.txt from tauri/package.json (installed npm deps)
// and tauri/src-tauri/Cargo.lock (direct & transitive Rust crates) so NOTICE.md's claim
// matches the actual bundled Tauri v2 distribution.
import { mkdirSync, readFileSync, writeFileSync, existsSync } from 'fs'
import { dirname, join, resolve } from 'path'
import { fileURLToPath } from 'url'

const __dirname = dirname(fileURLToPath(import.meta.url))
const tauriRoot = resolve(__dirname, '..')
const outPath = join(tauriRoot, 'src-tauri', 'redist', 'THIRD-PARTY-LICENSES.txt')

const lines = [
  'Shiori — Third-Party Licenses',
  '=============================',
  '',
  'Generated automatically during build from tauri/package-lock.json and tauri/src-tauri/Cargo.lock.',
  'For FFmpeg (LGPL v3), see ffmpeg-LICENSE.txt and NOTICE.md.',
  '',
]

// 1. npm dependencies from tauri/package-lock.json
const lockPath = join(tauriRoot, 'package-lock.json')
if (existsSync(lockPath)) {
  const lock = JSON.parse(readFileSync(lockPath, 'utf8'))
  const pkgs = new Map()
  for (const [key, entry] of Object.entries(lock.packages ?? {})) {
    if (!key || !key.startsWith('node_modules/') || entry.dev) continue
    const name = key.slice(key.lastIndexOf('node_modules/') + 'node_modules/'.length)
    const ver = entry.version ?? ''
    const lic = entry.license ?? 'UNKNOWN'
    pkgs.set(`${name}@${ver}`, lic)
  }
  lines.push('## Frontend (npm production dependencies)', '')
  for (const [pkg, lic] of [...pkgs.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    lines.push(`- ${pkg} (${lic})`)
  }
  lines.push('')
}

// 2. Rust crates from Cargo.lock
const cargoLockPath = join(tauriRoot, 'src-tauri', 'Cargo.lock')
if (existsSync(cargoLockPath)) {
  const raw = readFileSync(cargoLockPath, 'utf8')
  const crates = new Set()
  const blocks = raw.split(/\r?\n\[\[package\]\]\r?\n/)
  for (const block of blocks.slice(1)) {
    const nameMatch = block.match(/^name\s*=\s*"([^"]+)"/m)
    const verMatch = block.match(/^version\s*=\s*"([^"]+)"/m)
    const srcMatch = block.match(/^source\s*=\s*"([^"]+)"/m)
    if (!nameMatch || !verMatch || !srcMatch) continue
    crates.add(`${nameMatch[1]} ${verMatch[1]}`)
  }
  lines.push('## Backend (Rust crates from Cargo.lock)', '')
  for (const c of [...crates].sort((a, b) => a.localeCompare(b))) {
    lines.push(`- ${c}`)
  }
  lines.push('')
}

const content = `${lines.join('\n')}\n`
mkdirSync(dirname(outPath), { recursive: true })
if (!existsSync(outPath) || readFileSync(outPath, 'utf8') !== content) {
  writeFileSync(outPath, content, 'utf8')
  console.log(`[third-party-licenses] Generated ${outPath}`)
}
