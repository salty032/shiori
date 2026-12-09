import { describe, expect, it, vi } from 'vitest'

vi.mock('koffi', () => ({}))
import { topProcessCpu, type ProcessCpuSnapshot } from './process-cpu'

const snap = (rows: [number, string, number][]): ProcessCpuSnapshot => new Map(rows.map(([pid, name, cpu]) => [pid, { name, cpu100ns: cpu }]))

describe('topProcessCpu', () => {
  it('録画中に使った CPU を名前ごとに足し、多い順に 3 つ（1 コア＝100%）', () => {
    // 1 秒（1e7 × 100ns）の間に
    const before = snap([[1, 'browser.exe', 0], [2, 'browser.exe', 0], [3, 'game.exe', 0], [4, 'idle.exe', 0], [5, 'a.exe', 0]])
    const after = snap([[1, 'browser.exe', 3e6], [2, 'browser.exe', 2e6], [3, 'game.exe', 8e6], [4, 'idle.exe', 0], [5, 'a.exe', 1e6]])
    expect(topProcessCpu(before, after, 1000)).toEqual([
      { name: 'game.exe', percent: 80 },
      { name: 'browser.exe', percent: 50 },
      { name: 'a.exe', percent: 10 },
    ])
  })
  it('途中で始まったプログラムは、今までに使ったぶんを録画中のものとして数える', () => {
    expect(topProcessCpu(snap([]), snap([[9, 'new.exe', 5e6]]), 1000)).toEqual([{ name: 'new.exe', percent: 50 }])
  })
})
