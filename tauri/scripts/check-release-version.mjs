// Validates that Tauri v2 release versions stay in lockstep across:
//   - tauri/package.json
//   - tauri/src-tauri/tauri.conf.json
//   - tauri/src-tauri/Cargo.toml
//   - extension/manifest.json (must match the numeric core version X.Y.Z on tagged releases,
//     since Chrome/Firefox MV3 manifests do not allow prerelease suffixes like -beta.1)
//
// Usage:
//   node tauri/scripts/check-release-version.mjs              # local 3-way Tauri version check
//   node tauri/scripts/check-release-version.mjs --tag v2.0.0 # strict release check against tag
import { readFileSync } from 'fs'
import { dirname, join, resolve } from 'path'
import { fileURLToPath } from 'url'

const __dirname = dirname(fileURLToPath(import.meta.url))
const tauriRoot = resolve(__dirname, '..')
const repoRoot = resolve(tauriRoot, '..')

function readJsonVersion(filePath) {
  const data = JSON.parse(readFileSync(filePath, 'utf8'))
  if (typeof data.version !== 'string' || !data.version.trim()) {
    throw new Error(`Missing version in ${filePath}`)
  }
  return data.version.trim()
}

function readCargoVersion(filePath) {
  const raw = readFileSync(filePath, 'utf8')
  const pkgSection = raw.match(/\[package\][\s\S]*?(?=\n\[|$)/)
  if (!pkgSection) throw new Error(`Missing [package] section in ${filePath}`)
  const verMatch = pkgSection[0].match(/^\s*version\s*=\s*"([^"]+)"/m)
  if (!verMatch) throw new Error(`Missing version in [package] of ${filePath}`)
  return verMatch[1].trim()
}

function parseTagArg() {
  const idx = process.argv.indexOf('--tag')
  if (idx >= 0 && process.argv[idx + 1]) return process.argv[idx + 1].trim()
  if (process.env.GITHUB_REF_NAME && process.env.GITHUB_REF_TYPE === 'tag') {
    return process.env.GITHUB_REF_NAME.trim()
  }
  return null
}

const pkgVer = readJsonVersion(join(tauriRoot, 'package.json'))
const confVer = readJsonVersion(join(tauriRoot, 'src-tauri', 'tauri.conf.json'))
const cargoVer = readCargoVersion(join(tauriRoot, 'src-tauri', 'Cargo.toml'))
const extVer = readJsonVersion(join(repoRoot, 'extension', 'manifest.json'))

const errors = []
if (pkgVer !== confVer) {
  errors.push(`tauri/package.json (${pkgVer}) != tauri.conf.json (${confVer})`)
}
if (cargoVer !== confVer) {
  errors.push(`tauri/src-tauri/Cargo.toml (${cargoVer}) != tauri.conf.json (${confVer})`)
}

const rawTag = parseTagArg()
if (rawTag) {
  const expected = rawTag.replace(/^v/, '')
  const core = expected.split('-')[0]
  if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(expected)) {
    errors.push(`Invalid release tag format: ${rawTag}`)
  }
  if (confVer !== expected) {
    errors.push(`tag ${rawTag} does not match tauri.conf.json version ${confVer}`)
  }
  if (extVer !== core) {
    errors.push(
      `extension/manifest.json version (${extVer}) must match core version (${core}) so existing users' extensions auto-update`,
    )
  }
}

if (errors.length > 0) {
  for (const err of errors) console.error(`[version-check] ERROR: ${err}`)
  process.exit(1)
}

console.log(
  `[version-check] OK (tauri=${confVer}, extension=${extVer}${rawTag ? `, tag=${rawTag}` : ''})`,
)
