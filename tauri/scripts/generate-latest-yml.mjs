// Generates an electron-updater compatible `latest.yml` for a built Tauri v2 NSIS installer
// so existing Electron v1.9.x users receive the v2 auto-update seamlessly.
//
// Usage: node scripts/generate-latest-yml.mjs [path-to-setup.exe] [out-dir]
import { createHash } from 'crypto'
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'fs'
import { basename, dirname, join, resolve } from 'path'
import { fileURLToPath } from 'url'

const __dirname = dirname(fileURLToPath(import.meta.url))
const tauriRoot = resolve(__dirname, '..')
const nsisDir = join(tauriRoot, 'src-tauri', 'target', 'release', 'bundle', 'nsis')

const tauriConf = JSON.parse(
  readFileSync(join(tauriRoot, 'src-tauri', 'tauri.conf.json'), 'utf8'),
)

let exePath = process.argv[2]
if (!exePath) {
  if (!existsSync(nsisDir)) {
    console.error(`[latest.yml] NSIS bundle directory not found: ${nsisDir}`)
    process.exit(1)
  }
  const exes = readdirSync(nsisDir).filter((f) => f.toLowerCase().endsWith('-setup.exe'))
  if (exes.length === 0) {
    console.error(`[latest.yml] No *-setup.exe found in ${nsisDir}`)
    process.exit(1)
  }
  exePath = join(nsisDir, exes[0])
}

const outDir = process.argv[3] ? resolve(process.argv[3]) : dirname(exePath)
const data = readFileSync(exePath)
const sha512 = createHash('sha512').update(data).digest('base64')
const size = statSync(exePath).size
const fileName = basename(exePath)
const releaseDate = new Date().toISOString()

const yml = [
  `version: ${tauriConf.version}`,
  'files:',
  `  - url: ${fileName}`,
  `    sha512: ${sha512}`,
  `    size: ${size}`,
  `path: ${fileName}`,
  `sha512: ${sha512}`,
  `releaseDate: '${releaseDate}'`,
  '',
].join('\n')

const outPath = join(outDir, 'latest.yml')
writeFileSync(outPath, yml, 'utf8')
console.log(`[latest.yml] Wrote ${outPath} (version=${tauriConf.version}, file=${fileName}, size=${size})`)
