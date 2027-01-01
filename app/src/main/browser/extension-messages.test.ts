// アプリと拡張のあいだのメッセージが、途中の段で項目を落としていないかを、**拡張の関数を実際に動かして**確かめる。
//
// 拡張は項目を 1 つずつ書き写して作り直す（background.js の normalizePortMessage / normalizeServerMessage、
// content.js の normalizePortMessage）。書き写しが 1 つ漏れると、送っているのに黙って消える。画面には何も出ない。
// 過去に素材のコマ間隔・映像の画素数・拡張の版がこれで落ちていた（extension-parity.test.ts の注記）。
//
// **拡張 → アプリのコマ通知（frame）は、コマの対応付けと、対応のずれを調べる診断の元データ。**
// 時刻・コマの累積数・控えの絵のどれが落ちても録画は保存され、精度だけが黙って下がる。
//
// 見本は型の全項目を必ず持つ（Required）。**型に項目を足すと、見本に足すまで型検査が通らない**ので、
// 足した項目は自動でこのテストの対象になる。項目ごとにテストを手で足す必要は無い。
import { describe, expect, it } from 'vitest'
import { backgroundJs, contentJs, extractFunction } from './extension-source'
import { parseExtensionMessage, type ExtensionMessage } from './ws-server'
import { FRAME_THUMB_BASE64_LENGTH, readGeneratedBlock } from '../../shared/wire-limits'
import type { AppToExtensionMessage } from '../../shared/wire-messages'

type Normalizer = (msg: unknown) => unknown

// background.js を丸ごと読み込み、2 つの検査だけを取り出す。接続まわり（chrome・WebSocket・タイマー）は空にする。
function loadBackground(active = 42, state = 'normal'): {
  normalizePortMessage: Normalizer
  normalizeServerMessage: Normalizer
  relay: (tabId: number, msg: unknown) => unknown
} {
  let connect!: (port: unknown) => void
  let sent: unknown
  const chrome = {
    windows: {
      get(_id: number, _opts: unknown, cb: (win: unknown) => void) {
        cb({ focused: false, state, tabs: [{ id: active, active: true }] })
      },
    },
    runtime: { onConnect: { addListener: (cb: typeof connect) => { connect = cb } }, onInstalled: { addListener: () => {} } } }
  class FakeWebSocket {
    static CONNECTING = 0
    static OPEN = 1
    static CLOSING = 2
    static CLOSED = 3
    readyState = FakeWebSocket.OPEN
    addEventListener(): void {}
    close(): void {}
    send(data: string): void { sent = JSON.parse(data) }
  }
  const quiet = { log: () => {}, warn: () => {}, error: () => {} }
  const normalizers = new Function(
    'chrome', 'WebSocket', 'console', 'setTimeout', 'clearTimeout',
    `${backgroundJs}\nreturn { normalizePortMessage, normalizeServerMessage }`
  )(chrome, FakeWebSocket, quiet, () => 0, () => {})
  return {
    ...normalizers,
    relay(tabId, msg) {
      sent = undefined
      connect({
        name: 'shiori', sender: { tab: { id: tabId, windowId: 7 } },
        onMessage: { addListener: (cb: Normalizer) => cb(msg) },
        onDisconnect: { addListener: () => {} }, postMessage: () => {},
      })
      return sent
    },
  }
}

// content.js は読み込むだけでページを触るので、検査とそれが使うものだけを切り出す。
function loadContentNormalizer(): Normalizer {
  const keyCodes = contentJs.match(/const NAMED_CAPTURE_KEY_CODES = \{[\s\S]*?\n\}/)?.[0]
  if (!keyCodes) throw new Error('NAMED_CAPTURE_KEY_CODES not found in content.js')
  const functions = ['stepLabel', 'isValidCaptureKey', 'clampNumber', 'normalizePortMessage']
    .map((name) => extractFunction(contentJs, name))
  return new Function(
    `${readGeneratedBlock(contentJs, 'limits')}\n${keyCodes}\n${functions.join('\n')}\nreturn normalizePortMessage`
  )()
}

const background = loadBackground()
const contentNormalize = loadContentNormalizer()

// 各種類の、全項目を入れた見本。**値は拡張の既定値と違うものにする**（項目が落ちて既定値に
// 置き換わったとき、たまたま同じ値で通ってしまわないように）。
const TO_EXTENSION: { [K in AppToExtensionMessage['type']]: Required<Extract<AppToExtensionMessage, { type: K }>> } = {
  connected: { type: 'connected' },
  'reload-extension': { type: 'reload-extension' },
  'replay-frames': { type: 'replay-frames', active: true },
  'pre-capture': { type: 'pre-capture', holdMs: 40_000, video: true, keepCursor: true },
  'post-capture': { type: 'post-capture', immediate: true },
  'clip-arming': { type: 'clip-arming', label: '録画の準備中' },
  'clip-armed': { type: 'clip-armed', requestId: 'armed-1' },
  'request-timecode': { type: 'request-timecode', requestId: 'tc-1', immediate: true },
  notice: { type: 'notice', level: 'warning', message: '録画を保存しました', pending: true, id: 'notice-1' },
  settings: {
    type: 'settings', captureKey: 'D',
    stepLabels: { blocked: 'これ以上進めません', dropped: '{count}回分を省略しました' }
  }
}

const FROM_EXTENSION: { [K in ExtensionMessage['type']]: Required<Extract<ExtensionMessage, { type: K }>> } = {
  timecode: {
    type: 'timecode', currentTime: 754.25, title: '作品名 第1話', url: 'https://example.com/watch?v=1',
    focused: true, requestId: 'tc-2',
    windowLeft: 12, windowTop: 34, windowWidth: 1280, windowHeight: 800, innerWidth: 1264, innerHeight: 708,
    devicePixelRatio: 1.5,
    videoRect: { left: 0, top: 48, width: 1264, height: 711 },
    videoSize: { width: 1920, height: 1080 },
    fullscreen: true, playing: true, paused: false, frameDurMs: 41.7, version: '9.8.7'
  },
  ping: { type: 'ping' },
  frame: {
    type: 'frame', seekId: 3, mediaTime: 12.512, displayAt: 1_700_000_000_000, presentedFrames: 4321,
    presentedAt: 1_700_000_000_004, calledAt: 1_700_000_000_009,
    thumb: `${'A'.repeat(FRAME_THUMB_BASE64_LENGTH - 2)}==`
  },
  'frame-gap': { type: 'frame-gap' },
  'clip-armed-painted': { type: 'clip-armed-painted', requestId: 'armed-2', paintedAt: 1_700_000_000_100 },
  'notice-shown': { type: 'notice-shown', requestId: 'notice-1' },
  'player-ui-missing': { type: 'player-ui-missing', host: 'tv.dmm.com' }
}

it('再生時刻とコマには実際の送信元タブを付け、接続確認はそのまま中継する', () => {
  const { timecode, frame } = FROM_EXTENSION
  expect(background.relay(42, { ...timecode, tabId: 3, maximized: true }))
    .toEqual({ ...timecode, tabId: 42, maximized: false })
  expect(background.relay(42, { ...frame, tabId: 3 })).toEqual({ ...frame, tabId: 42 })
  expect(background.relay(42, FROM_EXTENSION.ping)).toEqual({ type: 'ping' })
})

it('別画面で表示中の動画は対象にし、裏タブと最小化したウィンドウは対象から外す', () => {
  const sample = { ...FROM_EXTENSION.timecode, focused: false }
  expect(loadBackground().relay(42, sample)).toEqual({ ...sample, tabId: 42, maximized: false })
  for (const bg of [loadBackground(99), loadBackground(42, 'minimized')]) {
    expect(bg.relay(42, sample)).toEqual({ type: 'tab-hidden', tabId: 42 })
  }
})

it('シーク後のコマ通知が1件落ちても再生区間の番号が中継される', async () => {
  const send = new Function(`
    let pendingFrameSeek = null, confirmedFrameTime = 3.17, measuredFrameDur = 0.042
    let frameSeekId = 0, reportingFrames = true, epochBase = 1000, thumbChain = Promise.resolve()
    const port = {}, pendingThumbs = 1, MAX_PENDING_THUMBS = 1
    const sent = [], postFrameMsg = m => sent.push(m)
    ${extractFunction(contentJs, 'onFrameSeeking')}
    ${extractFunction(contentJs, 'advanceFrameSeek')}
    ${extractFunction(contentJs, 'reportFrame')}
    return async () => {
      onFrameSeeking({ currentTarget: { currentTime: 8.25 } })
      for (const mediaTime of [3.212, 8.217, 8.258]) {
        advanceFrameSeek(mediaTime)
        reportFrame(1, { mediaTime }, {})
      }
      await thumbChain
      return sent
    }
  `)()
  const frames = await send()
  expect(frames[1].seekId).toBe(1)
  expect([frames[0], frames[2]].map(msg => background.relay(42, msg))).toMatchObject([
    { mediaTime: 3.212, seekId: 0 }, { mediaTime: 8.258, seekId: 1 }
  ])
})

it('動画のないページでは前面でも作品名や URL を送らず、消えた動画の撮影対象だけ解除する', () => {
  const run = new Function(`
    const sent = [], port = { postMessage: msg => sent.push(msg) }
    const document = { hidden: false, hasFocus: () => true }
    const window = { location: { href: 'https://example.com/private' } }
    const chrome = { runtime: { getManifest: () => ({ version: '2.0.0' }) } }
    let video = null, lastPayloadKey = '', titles = 0
    const getVideo = () => video
    const detectVideoCaptureTarget = () => ({ video, currentTime: video?.currentTime ?? null })
    const observeVideo = () => {}
    const getPageTitleCached = () => { titles++; return 'Page title' }
    const MAX_URL_LENGTH = 500, MAX_TITLE_LENGTH = 200, measuredFrameDur = null
    const requestAnimationFrame = cb => cb()
    function postTimecode(msg) { lastPayloadKey = 'sent'; sent.push(msg) }
    ${extractFunction(contentJs, 'buildPayload')}
    ${contentJs.slice(contentJs.indexOf('function sendTimecode('), contentJs.indexOf('function scheduleReconnect('))}
    sendTimecode({ force: true })
    sendTimecodeNow('still', false)
    sendTimecodeNow('record', true)
    sendTimecodeNow()
    const empty = { sent: sent.slice(), titles }
    video = { currentTime: 2, paused: true }
    sendTimecodeNow('video', true)
    video.ended = true
    sendTimecodeNow('ended', true)
    video = null
    sendTimecode()
    sendTimecode()
    return { empty, sent }
  `)
  const result = run()
  expect(result.empty).toEqual({ sent: [], titles: 0 })
  expect(result.sent).toEqual([
    expect.objectContaining({ type: 'timecode', requestId: 'video', currentTime: 2, paused: true }),
    expect.objectContaining({ type: 'timecode', requestId: 'ended', paused: false, playing: false }),
    { type: 'tab-hidden' },
  ])
})

it('同じ秒の中の短い停止と再開も中継し、同じ状態の再通知を省く', () => {
  const send = new Function('sample', `
    let lastSentAt = 0, lastPayloadKey = '', observedVideo = null, observedHandler, fpsMetaHandler
    const sent = [], port = { postMessage: msg => sent.push(msg) }
    const Date = { now: () => 1000 }, MIN_FORCED_SEND_INTERVAL_MS = 250
    const VIDEO_EVENTS = ['play', 'pause'], handlers = {}
    const video = { addEventListener: (type, fn) => { handlers[type] = fn } }
    function startFrameTracker() {}
    function resetFrameTracking() {}
    function sendTimecode(options) { postTimecode(sample, options) }
    ${extractFunction(contentJs, 'payloadKey')}
    ${contentJs.slice(contentJs.indexOf('function postTimecode('), contentJs.indexOf('const VIDEO_EVENTS'))}
    ${extractFunction(contentJs, 'observeVideo')}
    observeVideo(video)
    for (const type of ['play', 'pause', 'pause', 'play']) {
      sample = { ...sample, playing: type === 'play', paused: type === 'pause' }
      handlers[type]({ type })
    }
    return sent
  `)
  const messages: Record<string, unknown>[] = send(FROM_EXTENSION.timecode)
  expect(messages.map(msg => background.relay(42, msg))).toMatchObject([
    { paused: false }, { paused: true }, { paused: false }
  ])
})

it('スクショの終了後もリプレイのコマ通知を続ける', () => {
  const listener = contentJs.slice(contentJs.indexOf('port.onMessage.addListener'), contentJs.indexOf('port.onDisconnect.addListener'))
  const receive = new Function('normalizePortMessage', `
    let handler, reportingFrames = false, restored = 0
    const frameConsumers = new Set(), document = { hidden: false }
    const port = { onMessage: { addListener(cb) { handler = cb } } }
    function startFrameReporting() { reportingFrames = true }
    function stopFrameReporting() { reportingFrames = false }
    function hideArmingOverlay() {}
    function scheduleRestorePlayerUI() {}
    function restorePlayerUI() { restored++ }
    function clearInterval() {}
    const timecodeInterval = null
    ${extractFunction(contentJs, 'setFrameReporting')}
    ${listener}
    return { send: msg => handler(msg), state: () => ({ reportingFrames, restored }) }
  `)(loadContentNormalizer())
  receive.send(TO_EXTENSION['replay-frames'])
  expect(receive.state().reportingFrames).toBe(true)
  receive.send(TO_EXTENSION['post-capture'])
  expect(receive.state().reportingFrames).toBe(true)
  receive.send({ type: 'ws-disconnected' })
  expect(receive.state()).toEqual({ reportingFrames: false, restored: 1 })
  receive.send(TO_EXTENSION['replay-frames'])
  expect(receive.state().reportingFrames).toBe(true)
  receive.send({ type: 'replay-frames', active: false })
  expect(receive.state().reportingFrames).toBe(false)
})

it('SW 再起動で port が切れたらコマ通知を止め、拡張再読み込み時は定期タイマーを全て解放する', () => {
  const onDisc = contentJs.slice(
    contentJs.indexOf('port.onDisconnect.addListener'),
    contentJs.indexOf('\n}\n\n// スクショの post-capture'),
  )
  const run = new Function(`
    let onDisconnect, port = {}, reportingFrames = true, scheduled = 0, retiredCount = 0
    let retired = false, reloaded = false
    const cleared = []
    const frameConsumers = new Set(['replay'])
    const window = { __shioriFrameStepKey: () => {} }
    let timecodeInterval = 1, ytNavPoll = 2, titlePollInterval = 3, pingInterval = 4
    const clearInterval = (id) => cleared.push(id)
    const stopFrameReporting = () => { reportingFrames = false }
    const stopFrameTracker = () => {}
    const hideArmingOverlay = () => {}
    let restored = 0
    const restorePlayerUI = () => { restored++ }
    const extensionReloaded = () => reloaded
    const scheduleReconnect = () => { scheduled++ }
    ${extractFunction(contentJs, 'retireOldScripts')}
    port = { onDisconnect: { addListener(cb) { onDisconnect = cb } } }
    ${onDisc}
    onDisconnect()
    const afterSwRestart = { reportingFrames, consumers: frameConsumers.size, scheduled, retired, restored }
    reloaded = true
    cleared.length = 0
    onDisconnect()
    return { afterSwRestart, afterReload: { retired, cleared } }
  `)()
  expect(run.afterSwRestart).toEqual({ reportingFrames: false, consumers: 0, scheduled: 1, retired: false, restored: 1 })
  expect(run.afterReload.retired).toBe(true)
  expect(run.afterReload.cleared).toContain(3)
})

it('別ウィンドウへフォーカスが移っても post-capture は録画・撮影開始タブへ届き、タブ移動後もウィンドウを追従する', () => {
  let onConnect!: (port: unknown) => void
  let onAttached!: (tabId: number, info: { newWindowId: number }) => void
  let wsMessage!: (ev: { data: string }) => void
  let lastFocusedWindow = 10
  const activeByWindow = new Map<number, number>([[10, 1], [20, 2]])
  const sentToWs: unknown[] = []
  const receivedByTab = new Map<number, unknown[]>([[1, []], [2, []]])
  const chrome = {
    windows: {
      get(id: number, _opts: unknown, cb: (win: unknown) => void) {
        cb({ id, state: id === 20 ? 'maximized' : 'normal', left: id * 10, top: 0, width: 1100, height: 925, tabs: [{ id: activeByWindow.get(id), active: true }] })
      },
      getLastFocused(_opts: unknown, cb: (win: unknown) => void) {
        cb({ id: lastFocusedWindow })
      },
    },
    tabs: {
      query(q: { windowId: number }, cb: (tabs: unknown[]) => void) {
        const id = activeByWindow.get(q.windowId)
        cb(id != null ? [{ id }] : [])
      },
      onActivated: { addListener: () => {} },
      onAttached: { addListener: (cb: typeof onAttached) => { onAttached = cb } },
    },
    runtime: {
      onConnect: { addListener: (cb: typeof onConnect) => { onConnect = cb } },
      onInstalled: { addListener: () => {} },
      onStartup: { addListener: () => {} },
    },
  }
  class FakeWebSocket {
    static CONNECTING = 0
    static OPEN = 1
    static CLOSING = 2
    static CLOSED = 3
    readyState = FakeWebSocket.OPEN
    addEventListener(type: string, cb: (ev: { data: string }) => void): void {
      if (type === 'message') wsMessage = cb
    }
    close(): void {}
    send(data: string): void { sentToWs.push(JSON.parse(data)) }
  }
  const quiet = { log: () => {}, warn: () => {}, error: () => {} }
  new Function('chrome', 'WebSocket', 'console', 'setTimeout', 'clearTimeout', backgroundJs)(
    chrome, FakeWebSocket, quiet, () => 0, () => {},
  )

  const portHandlers = new Map<number, (msg: unknown) => void>()
  for (const [tabId, windowId] of [[1, 10], [2, 20]] as const) {
    onConnect({
      name: 'shiori',
      sender: { tab: { id: tabId, windowId } },
      onMessage: { addListener: (cb: (msg: unknown) => void) => portHandlers.set(tabId, cb) },
      onDisconnect: { addListener: () => {} },
      postMessage: (m: unknown) => receivedByTab.get(tabId)!.push(m),
    })
  }

  portHandlers.get(1)!({ ...FROM_EXTENSION.timecode, focused: true })
  expect(sentToWs.at(-1)).toMatchObject({ tabId: 1, maximized: false })

  // 窓 10 (タブ 1) で pre-capture → その後、別モニターの窓 20 (タブ 2) にフォーカスが移った状態で post-capture
  wsMessage({ data: JSON.stringify({ type: 'pre-capture', holdMs: 40000, video: true }) })
  lastFocusedWindow = 20
  wsMessage({ data: JSON.stringify({ type: 'post-capture', immediate: true }) })
  expect(receivedByTab.get(1)!.some((m) => (m as { type?: string }).type === 'post-capture')).toBe(true)

  expect(receivedByTab.get(2)!.some((m) => (m as { type?: string }).type === 'post-capture')).toBe(false)

  // タブ 1 を窓 20 へドラッグ移動しても、古い窓 10 ではなく新しい窓 20 のアクティブ状態・座標を使う
  activeByWindow.set(10, 99)
  activeByWindow.set(20, 1)
  onAttached(1, { newWindowId: 20 })
  portHandlers.get(1)!({ ...FROM_EXTENSION.timecode, focused: false,
    windowWidth: 880, windowHeight: 740, innerWidth: 867, innerHeight: 666, devicePixelRatio: 1.25 })
  expect(sentToWs.at(-1)).toMatchObject({ type: 'timecode', tabId: 1, windowLeft: 200, maximized: true,
    windowWidth: 1100, windowHeight: 925, innerWidth: 867, innerHeight: 666, devicePixelRatio: 1.25 })
})

describe('アプリ → 拡張：送った項目が 1 つも欠けずにページまで届く', () => {
  it.each([
    ['WGC録画', { video: true, keepCursor: true }, false, true],
    ['旧版の録画', { video: true }, true, true],
    ['静止画', {}, false, false],
  ] as const)('%sのカーソルとコマ通知を別々に制御する', (_, fields, hideCursor, report) => {
    const actions: unknown[] = []
    const dispatch = new Function('normalizePortMessage', 'actions', `
      let port, pingInterval, listener
      const retired = false, PING_INTERVAL_MS = 1, document = { hidden: false }
      const chrome = { runtime: { connect: () => ({
        onMessage: { addListener(cb) { listener = cb } },
        onDisconnect: { addListener() {} }
      }) } }
      function setInterval() {}
      function clearShioriNotice() {}
      function cleanVideoFrame() {}
      function hidePlayerUI(ms, hide) { actions.push([ms, hide]) }
      function setFrameReporting(kind, active) { actions.push([kind, active]) }
      ${extractFunction(contentJs, 'connectPort')}
      connectPort()
      return listener
    `)(contentNormalize, actions)
    dispatch(background.normalizeServerMessage(JSON.stringify({ type: 'pre-capture', holdMs: 40000, ...fields })))
    expect(actions).toEqual(report ? [[40000, hideCursor], ['recording', true]] : [[40000, hideCursor]])
  })

  for (const sample of Object.values(TO_EXTENSION)) {
    it(`${sample.type}: background.js の検査を通り抜ける`, () => {
      expect(background.normalizeServerMessage(JSON.stringify(sample))).toEqual(sample)
    })
    // 「繋がった」の合図は background.js で止まり、ページへは background.js 自身の知らせ（ws-connected）が行く。
    // 読み込み直しの頼みも background.js 自身が受ける（ページへは送らない）。
    if (sample.type === 'connected' || sample.type === 'reload-extension') continue
    it(`${sample.type}: content.js の検査を通り抜ける`, () => {
      expect(contentNormalize(background.normalizeServerMessage(JSON.stringify(sample)))).toEqual(sample)
    })
  }
})

describe('拡張 → アプリ：ページが送った項目が 1 つも欠けずにアプリまで届く', () => {
  for (const sample of Object.values(FROM_EXTENSION)) {
    it(`${sample.type}: background.js の中継と、アプリの受け口（ws-server.ts）を通り抜ける`, () => {
      const relayed = background.normalizePortMessage(sample)
      expect(relayed).toEqual(sample)
      expect(parseExtensionMessage(JSON.stringify(relayed))).toEqual(sample)
    })
  }
})

// 上の 2 つは「型に載っている項目が途中で落ちない」こと。ここは「ページが実際に送っている項目が、
// 型（＝見本）に全部載っている」こと。載っていない項目は、上のテストの対象に入らない。
describe('content.js が送る項目は、アプリの型に全部載っている', () => {
  it('再生位置の知らせ（timecode）', () => {
    const from = contentJs.search(/function buildPayload\(\)[\s\S]*?return \{/)
    expect(from).toBeGreaterThanOrEqual(0)
    const body = contentJs.slice(from, contentJs.indexOf('\n  }', contentJs.indexOf('return {', from)))
    // `key: 値` と、省略記法の `key,` の両方を拾う。requestId は応答のときだけ後から足される。
    const sent = [...body.matchAll(/^ {4}([A-Za-z]+)(?::|,\r?$)/gm)].map((m) => m[1]).concat('requestId')
    expect(sent.length).toBeGreaterThan(10)
    expect([...sent].sort()).toEqual(Object.keys(FROM_EXTENSION.timecode).sort())
  })

  it('コマ通知（frame）', () => {
    const source = extractFunction(contentJs, 'reportFrame')
    const literal = source.match(/const msg = \{([^}]*)\}/)?.[1] ?? ''
    const sent = [
      ...[...literal.matchAll(/([A-Za-z]+):/g)].map((m) => m[1]),
      ...[...source.matchAll(/msg\.([A-Za-z]+) = /g)].map((m) => m[1])
    ]
    expect([...sent].sort()).toEqual(Object.keys(FROM_EXTENSION.frame).sort())
  })
})
