import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const outDir = path.resolve(__dirname, '..', 'src-tauri', 'redist')

const REQUIRED_DLLS = [
  'msvcp140.dll',
  'msvcp140_1.dll',
  'vcruntime140.dll',
  'vcruntime140_1.dll',
]

function findVcRedistDir() {
  const roots = [
    'C:\\Program Files\\Microsoft Visual Studio\\2022',
    'C:\\Program Files (x86)\\Microsoft Visual Studio\\2022',
    'C:\\Program Files\\Microsoft Visual Studio\\2026',
  ]
  const editions = ['Enterprise', 'Professional', 'Community', 'BuildTools']
  for (const root of roots) {
    for (const edition of editions) {
      const msvcRoot = path.join(root, edition, 'VC', 'Redist', 'MSVC')
      if (!fs.existsSync(msvcRoot)) continue
      const versions = fs
        .readdirSync(msvcRoot)
        .filter((name) => /^\d+\./.test(name))
        .sort()
        .reverse()
      for (const ver of versions) {
        const candidate = path.join(msvcRoot, ver, 'x64', 'Microsoft.VC143.CRT')
        if (REQUIRED_DLLS.every((dll) => fs.existsSync(path.join(candidate, dll)))) {
          return candidate
        }
      }
    }
  }
  const sys32 = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32')
  if (REQUIRED_DLLS.every((dll) => fs.existsSync(path.join(sys32, dll)))) {
    return sys32
  }
  return null
}

if (process.platform !== 'win32') {
  process.exit(0)
}

const srcDir = findVcRedistDir()
if (!srcDir) {
  console.error(
    `[stage-vc-redist] Could not locate VC++ x64 runtime DLLs (${REQUIRED_DLLS.join(', ')})`,
  )
  process.exit(1)
}

fs.mkdirSync(outDir, { recursive: true })
for (const dll of REQUIRED_DLLS) {
  const src = path.join(srcDir, dll)
  const dst = path.join(outDir, dll)
  const srcStat = fs.statSync(src)
  if (!fs.existsSync(dst) || fs.statSync(dst).size !== srcStat.size) {
    fs.copyFileSync(src, dst)
  }
}
console.log(`[stage-vc-redist] Staged ${REQUIRED_DLLS.length} VC++ CRT DLLs from ${srcDir}`)
