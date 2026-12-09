// 動いているプログラムごとの CPU 使用時間（Windows のみ）。録画の始まりと終わりに 1 回ずつ取り、差で
// 「録画中に CPU を使っていたプログラム」を出す（load-sampler.ts。目印のある PC だけ）。
//
// **PowerShell などを起動して取らない。** 起動そのものが録画中の重さになり、測りたいものを乱す。
// Windows に直接尋ねる（2026-12-09、241 個を 11ms で取れた）。
// 名前はファイル名だけ（パスは残さない）。読めないプログラム（システム等）は飛ばす。
import { basename } from 'path'

type Api = {
  EnumProcesses: (pids: Uint32Array, cb: number, needed: number[]) => boolean
  OpenProcess: (access: number, inherit: boolean, pid: number) => unknown
  GetProcessTimes: (h: unknown, c: FileTime, e: FileTime, k: FileTime, u: FileTime) => boolean
  QueryFullProcessImageNameW: (h: unknown, flags: number, buf: Uint16Array, size: number[]) => boolean
  CloseHandle: (h: unknown) => boolean
}
type FileTime = { lo?: number; hi?: number }

const PROCESS_QUERY_LIMITED_INFORMATION = 0x1000

let api: Api | false | null = null

function loadApi(): Api | false {
  if (api !== null) return api
  if (process.platform !== 'win32') return (api = false)
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const koffi = require('koffi')
    const k32 = koffi.load('kernel32.dll')
    koffi.struct('SHIORI_FILETIME', { lo: 'uint32', hi: 'uint32' })
    api = {
      EnumProcesses: k32.func('bool __stdcall K32EnumProcesses(_Out_ uint32_t *pids, uint32 cb, _Out_ uint32_t *needed)'),
      OpenProcess: k32.func('void* __stdcall OpenProcess(uint32 access, bool inherit, uint32 pid)'),
      GetProcessTimes: k32.func('bool __stdcall GetProcessTimes(void* h, _Out_ SHIORI_FILETIME *c, _Out_ SHIORI_FILETIME *e, _Out_ SHIORI_FILETIME *k, _Out_ SHIORI_FILETIME *u)'),
      QueryFullProcessImageNameW: k32.func('bool __stdcall QueryFullProcessImageNameW(void* h, uint32 flags, _Out_ uint16_t *buf, _Inout_ uint32_t *size)'),
      CloseHandle: k32.func('bool __stdcall CloseHandle(void* h)'),
    }
  } catch (err) {
    console.warn('[capture-load] process cpu unavailable', err)
    api = false
  }
  return api
}

// pid → 名前と、これまでに使った CPU 時間（100ns 単位、カーネル＋ユーザー）。取れなければ null。
export type ProcessCpuSnapshot = Map<number, { name: string; cpu100ns: number }>

const fileTime = (t: FileTime): number => (t.hi ?? 0) * 2 ** 32 + (t.lo ?? 0)

export function snapshotProcessCpu(): ProcessCpuSnapshot | null {
  const a = loadApi()
  if (!a) return null
  try {
    const pids = new Uint32Array(4096)
    const needed = [0]
    if (!a.EnumProcesses(pids, pids.byteLength, needed)) return null
    const out: ProcessCpuSnapshot = new Map()
    for (let i = 0; i < needed[0] / 4; i++) {
      const h = a.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pids[i])
      if (!h) continue
      try {
        const c: FileTime = {}, e: FileTime = {}, k: FileTime = {}, u: FileTime = {}
        if (!a.GetProcessTimes(h, c, e, k, u)) continue
        const buf = new Uint16Array(520)
        const size = [buf.length]
        const name = a.QueryFullProcessImageNameW(h, 0, buf, size)
          ? basename(String.fromCharCode(...buf.slice(0, size[0])))
          : '?'
        out.set(pids[i], { name, cpu100ns: fileTime(k) + fileTime(u) })
      } finally {
        a.CloseHandle(h)
      }
    }
    return out
  } catch (err) {
    console.warn('[capture-load] process cpu snapshot failed', err)
    return null
  }
}

// 2 つの時点の差から、CPU を多く使った順に名前ごとの使用率（1 コア＝100%）を返す。
export function topProcessCpu(before: ProcessCpuSnapshot, after: ProcessCpuSnapshot, elapsedMs: number, n = 3): { name: string; percent: number }[] {
  if (elapsedMs <= 0) return []
  const byName = new Map<string, number>()
  for (const [pid, now] of after) {
    const prev = before.get(pid)
    // 途中で始まったプログラムは始まりの値が無いので、録画中に使ったぶん＝今の値とみなす。
    const used = now.cpu100ns - (prev && prev.name === now.name ? prev.cpu100ns : 0)
    if (used > 0) byName.set(now.name, (byName.get(now.name) ?? 0) + used)
  }
  return [...byName]
    .map(([name, used]) => ({ name, percent: (used / 1e4 / elapsedMs) * 100 }))
    .sort((x, y) => y.percent - x.percent)
    .slice(0, n)
}
