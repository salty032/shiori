// Generates an electron-updater compatible `latest.yml` for a built Tauri v2 NSIS installer
// so existing Electron v1.9.x users receive the v2 auto-update seamlessly.
//
// Usage: node scripts/generate-latest-yml.mjs [path-to-setup.exe] [out-dir]
import { createHash } from 'crypto'
import { readFileSync, writeFileSync } from 'fs'
import { basename, dirname, join, resolve } from 'path'
import { fileURLToPath } from 'url'

const __dirname = dirname(fileURLToPath(import.meta.url))
const tauriRoot = resolve(__dirname, '..')
const nsisDir = join(tauriRoot, 'src-tauri', 'target', 'release', 'bundle', 'nsis')

const tauriConf = JSON.parse(
  readFileSync(join(tauriRoot, 'src-tauri', 'tauri.conf.json'), 'utf8'),
)

// A build directory can still contain an older installer or a prerelease.
const expected = `Shiori_${tauriConf.version}_x64-setup.exe`
const exePath = process.argv[2] ?? join(nsisDir, expected)
if (basename(exePath) !== expected) {
  throw new Error(`Expected ${expected}, got ${basename(exePath)}`)
}

const outDir = process.argv[3] ? resolve(process.argv[3]) : dirname(exePath)
const data = readFileSync(exePath)
const sha512 = createHash('sha512').update(data).digest('base64')
const size = data.length
if (size === 0) throw new Error('Empty installer')
const fileName = basename(exePath)
const releaseDate = new Date().toISOString()

// Windows 10 cannot record without a visible capture border, so v2 recording does not
// start there. v1.9.x reads this and stays as it is on anything older than Windows 11.
const minimumSystemVersion = '10.0.22000'

const yml = [
  `version: ${tauriConf.version}`,
  'files:',
  `  - url: ${fileName}`,
  `    sha512: ${sha512}`,
  `    size: ${size}`,
  `path: ${fileName}`,
  `sha512: ${sha512}`,
  `releaseDate: '${releaseDate}'`,
  `minimumSystemVersion: ${minimumSystemVersion}`,
  '',
].join('\n')

const outPath = join(outDir, 'latest.yml')
writeFileSync(outPath, yml, 'utf8')
console.log(`[latest.yml] Wrote ${outPath} (version=${tauriConf.version}, file=${fileName}, size=${size})`)
