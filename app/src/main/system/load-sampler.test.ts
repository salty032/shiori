import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

let enabled = false
vi.mock('./diag-log', () => ({ diagLogEnabled: () => enabled }))
const getAppMetrics = vi.fn(() => [{ cpu: { percentCPUUsage: 10 } }, { cpu: { percentCPUUsage: 5 } }])
vi.mock('electron', () => ({ app: { getAppMetrics: () => getAppMetrics() } }))
// 1 回読むごとに、1 コアあたり使った時間 30・空き 70 ずつ進む（＝ 30%）。
let tick = 0
vi.mock('os', () => ({ default: {
  cpus: () => {
    tick++
    return [0, 1].map(() => ({ times: { user: 30 * tick, nice: 0, sys: 0, idle: 70 * tick, irq: 0 } }))
  },
  freemem: () => 2 * 1024 ** 3,
  totalmem: () => 16 * 1024 ** 3,
} }))
const snapshotProcessCpu = vi.fn(() => null)
vi.mock('./process-cpu', () => ({ snapshotProcessCpu: () => snapshotProcessCpu(), topProcessCpu: () => [] }))

import { startLoadSampling, stopLoadSampling } from './load-sampler'

beforeEach(() => {
  vi.useFakeTimers()
  getAppMetrics.mockClear()
})
afterEach(() => {
  stopLoadSampling(false)
  vi.useRealTimers()
  vi.restoreAllMocks()
})

// 配布版の人の PC（目印が無い）では何も測らず、何も書かない。
describe('load-sampler', () => {
  it('目印が無ければ測らないし、ログにも何も出さない', () => {
    enabled = false
    const log = vi.spyOn(console, 'log').mockImplementation(() => {})
    startLoadSampling()
    vi.advanceTimersByTime(5000)
    stopLoadSampling()
    expect(getAppMetrics).not.toHaveBeenCalled()
    expect(snapshotProcessCpu).not.toHaveBeenCalled()
    expect(log).not.toHaveBeenCalled()
  })

  it('目印があれば、録画の終わりに 1 行だけ残す', () => {
    enabled = true
    const log = vi.spyOn(console, 'log').mockImplementation(() => {})
    startLoadSampling()
    vi.advanceTimersByTime(3000)
    stopLoadSampling()
    expect(log).toHaveBeenCalledTimes(1)
    expect(String(log.mock.calls[0][0])).toMatch(/^\[capture-load\] system cpu avg 30% max 30% .*shiori processes avg 15% max 15%.*free memory min 2.0 of 16.0 GB.*3 samples$/)
  })
})
