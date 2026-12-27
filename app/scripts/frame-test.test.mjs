import { expect, it } from 'vitest'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { createRequire } from 'node:module'

const { generate } = createRequire(import.meta.url)('./frame-test.cjs')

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
