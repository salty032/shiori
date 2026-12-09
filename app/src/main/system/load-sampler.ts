// 録画中の CPU の重さを 1 秒ごとに測り、録画の終わりに 1 行だけ残す（[capture-load]）。
// **userData に目印（diag-log.on）がある PC だけ。** 配布版の人の PC では何もしない（目印は作らない限り無い）。
//
// 取り込みの枚数（[capture-supply]）が普段の毎秒 50 枚から 33 枚まで落ちた録画があった（2026-12-09）。
// 2026-11-08 にも 30 枚に落ちた録画が 3 本あった。枚数だけでは PC が重かったせいか分からないので、
// 同じ録画の CPU の重さを並べて残す。あわせて空きメモリの少なさと、録画中に CPU を多く使ったプログラムの
// 上位 3 つ（名前ごと。何が重くしていたかが分からないと手が打てない）。電源の状態は入れない（デスクトップでは意味が無い）。
import os from 'os'
import { app } from 'electron'
import { diagLogEnabled } from './diag-log'
import { snapshotProcessCpu, topProcessCpu, type ProcessCpuSnapshot } from './process-cpu'

const SAMPLE_MS = 1000

type CpuTimes = { idle: number; total: number }

function cpuTimes(): CpuTimes {
  let idle = 0
  let total = 0
  for (const c of os.cpus()) {
    const t = c.times
    idle += t.idle
    total += t.user + t.nice + t.sys + t.idle + t.irq
  }
  return { idle, total }
}

// Shiori のプロセス全部（画面・レコーダー・GPU 等）の CPU。1 コア＝100 として足したもの。
function shioriCpu(): number {
  return app.getAppMetrics().reduce((sum, m) => sum + m.cpu.percentCPUUsage, 0)
}

let timer: ReturnType<typeof setInterval> | null = null
let prev: CpuTimes | null = null
let systemSamples: number[] = []
let shioriSamples: number[] = []
let freeMemSamples: number[] = []
let startedAt = 0
let processesAtStart: ProcessCpuSnapshot | null = null

export function startLoadSampling(): void {
  stopLoadSampling(false)
  if (!diagLogEnabled()) return
  prev = cpuTimes()
  shioriCpu()  // 1 回目の呼び出しは 0 を返すので捨てる
  systemSamples = []
  shioriSamples = []
  freeMemSamples = []
  startedAt = Date.now()
  processesAtStart = snapshotProcessCpu()
  timer = setInterval(() => {
    const now = cpuTimes()
    if (prev && now.total > prev.total) {
      systemSamples.push(100 * (1 - (now.idle - prev.idle) / (now.total - prev.total)))
    }
    prev = now
    shioriSamples.push(shioriCpu())
    freeMemSamples.push(os.freemem())
  }, SAMPLE_MS)
}

const avg = (xs: number[]): number => xs.reduce((a, b) => a + b, 0) / xs.length
const max = (xs: number[]): number => Math.max(...xs)
const min = (xs: number[]): number => Math.min(...xs)
const gb = (bytes: number): string => (bytes / 1024 ** 3).toFixed(1)

export function stopLoadSampling(log = true): void {
  if (!timer) return
  clearInterval(timer)
  timer = null
  prev = null
  if (!log) return
  if (systemSamples.length === 0) {
    console.log('[capture-load] no samples (recording shorter than 1s)')
    return
  }
  const cores = os.cpus().length
  const after = processesAtStart ? snapshotProcessCpu() : null
  const top = processesAtStart && after ? topProcessCpu(processesAtStart, after, Date.now() - startedAt) : []
  processesAtStart = null
  console.log(
    `[capture-load] system cpu avg ${avg(systemSamples).toFixed(0)}% max ${max(systemSamples).toFixed(0)}% (${cores} cores)` +
    ` | shiori processes avg ${avg(shioriSamples).toFixed(0)}% max ${max(shioriSamples).toFixed(0)}% (1 core = 100%)` +
    ` | free memory min ${gb(min(freeMemSamples))} of ${gb(os.totalmem())} GB` +
    ` | top cpu ${top.length ? top.map((p) => `${p.name} ${p.percent.toFixed(0)}%`).join(', ') : 'n/a'}` +
    ` | ${systemSamples.length} samples`
  )
}
