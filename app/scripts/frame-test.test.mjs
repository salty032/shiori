import { expect, it } from 'vitest'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { createRequire } from 'node:module'

const { generate, savedPositions } = createRequire(import.meta.url)('./frame-test.cjs')

it('保存済みの表で同じ絵の中の1コマ違いと、未取得・範囲外を分ける', () => {
  const bands = [1, 2, 3].map(number => ({ number, hold: 0, fpsCode: 1 }))
  const table = [0, 0, 2, 3].map((frameIndex, i) =>
    ({ mediaTime: i * 1001 / 24000, frameIndex, captured: i !== 2 }))
  const result = savedPositions(table, bands)
  expect(result).toMatchObject({ correct: 1, wrong: 1, missing: 1, outside: 1 })
  expect(result.rows[1]).toMatchObject({ expected: 2, actual: 1, status: 'wrong' })
  expect(result.unselected.map(b => b.number)).toEqual([2, 3])
  const repeated = savedPositions([table[0]], [bands[0], ...bands, bands[0]])
  expect(repeated.unselected.map(b => b.number)).toEqual([2, 3, 1])
  for (const bad of [[], [null], [...bands, null], [...bands, { ...bands[0], fpsCode: 2 }]]) {
    expect(() => savedPositions(table, bad)).toThrow('採点不能')
  }
})

it('試験動画を再生成しても実測データを残し、検証に失敗した動画を配らない', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'shiori-frame-test-'))
  const video = 'frames-23.976fps.mp4'
  const videos = [{ fpsCode: 1, hold: 0 }]
  const read = name => fs.readFileSync(path.join(dir, name), 'utf8')
  try {
    const retained = ['real/Shiori.db', 'positions/index.html', 'frames-other.mp4', 'trace.json']
    for (const file of [...retained, video, 'index.html']) {
      fs.mkdirSync(path.dirname(path.join(dir, file)), { recursive: true })
      fs.writeFileSync(path.join(dir, file), 'original')
    }
    await expect(generate(dir, videos, 1, async (_, __, staging) => {
      fs.writeFileSync(path.join(staging, video), 'partial')
      throw new Error('invalid marker')
    })).rejects.toThrow('invalid marker')
    expect(read(video)).toBe('original')
    expect(read('index.html')).toBe('original')
    await generate(dir, videos, 1, async (_, __, staging) => {
      fs.writeFileSync(path.join(staging, video), 'verified')
    })
    expect(read(video)).toBe('verified')
    expect(read('index.html')).toContain(video)
    for (const file of retained) expect(read(file)).toBe('original')
    expect(fs.readdirSync(dir).some(name => name.startsWith('.generating-'))).toBe(false)
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
})
