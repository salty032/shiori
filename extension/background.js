// 平文 ws:// のまま繋ぐ。Firefox の MV3 既定 CSP は upgrade-insecure-requests を含むため、
// manifest.json の content_security_policy.extension_pages でそれを外した CSP を明示している。
// この指定を消すと Firefox だけ wss:// に格上げされ、TLS 非対応のローカルサーバーに繋がらなくなる。
// ==== ここから自動生成: ports ====
// 以下は app/src/shared/wire-limits.ts が原本。**手で書き換えない**（verify が落とす）。
// 直すときは wire-limits.ts を変えてから app/ で `npm run ext:limits` を実行する。
// 接続先ポートの候補。アプリは先頭から順に listen を試し、こちらは先頭から順に
// 接続を試すので、どのポートに落ち着いても合流する。複数ある理由は、Windows の
// Hyper-V / WSL2 / Docker Desktop が起動ごとにポートをブロック単位で予約するため。
const WS_PORTS = [39821, 41821, 43821, 45821]
// ==== ここまで自動生成: ports ====
let portIndex = 0
let ws = null
let reconnectTimer = null
let reconnectDelay = 2000
const RECONNECT_DELAY_MIN = 2000
// アプリを後から起動したとき、繋がるまでに待たせる最長時間でもある。ローカルの接続拒否は
// 即座に返り負荷は無いので、長く取るより「起動したのに繋がらない」時間を短くする方を採る。
const RECONNECT_DELAY_MAX = 5000
// 候補から候補へ移るときの待ち。ローカルの接続拒否は即座に返るので短くてよい。
// ここに指数バックオフをかけると、開いているポートに辿り着くまで分単位かかる。
const RECONNECT_DELAY_NEXT_PORT = 300
// ==== ここから自動生成: limits ====
// 以下は app/src/shared/wire-limits.ts が原本。**手で書き換えない**（verify が落とす）。
// 直すときは wire-limits.ts を変えてから app/ で `npm run ext:limits` を実行する。
const MAX_WS_MESSAGE_BYTES = 16384
const MAX_TITLE_LENGTH = 500
const MAX_URL_LENGTH = 2048
const MAX_REQUEST_ID_LENGTH = 80
const MAX_NOTICE_MESSAGE_LENGTH = 240
const MAX_STEP_LABEL_LENGTH = 120
const MAX_TIMECODE_SECONDS = 10000000
const MIN_SCREEN_COORD = -100000
const MAX_SCREEN_COORD = 100000
const MIN_SCREEN_SIZE = 1
const MAX_SCREEN_SIZE = 20000
const MIN_DEVICE_PIXEL_RATIO = 0.25
const MAX_DEVICE_PIXEL_RATIO = 8
// 素材のコマ間隔（ミリ秒）の許容範囲。content-frames.js の startFrameTracker が実測値を
// 採用する条件（10〜120fps）と同じ。
const MIN_SOURCE_FRAME_MS = 8.333333333333334
const MAX_SOURCE_FRAME_MS = 100
// コマ通知の displayAt（epoch ミリ秒）の妥当上限。西暦 2100 年相当。
// 壊れた値・別基準の時刻（performance.now() の生値など）が混ざったまま main 側の
// 時刻計算に入ると、コマの対応付けが黙って狂うため入口で落とす。
const MAX_EPOCH_MS = 4102444800000
// コマ通知の presentedFrames（合成へ送られたコマの累積数）の妥当上限。
// **前後の差がそのまま「通知が来なかったコマ数」になる**ので、壊れた値を中継すると
// 抜けの枚数が黙って狂う。入口で落とす。
const MAX_PRESENTED_FRAMES = 100000000
// コマ通知に添えるコマの絵（32x32 の白黒を base64 にしたもの）。この形以外は中継しない。
const THUMB_BASE64 = /^[A-Za-z0-9+/]{1366}==$/
// プレーヤー UI を隠したままにできる上限（ms）。クリップの最長 30 秒＋停止処理の
// マージンを十分に超える値だが、壊れた値で UI が延々と隠れたままになるのは防ぐ。
const MAX_UI_HOLD_MS = 120000
// shared/hotkey.ts の NAMED_KEYS と対になる、captureKey として許容する名前付きメインキー。
const NAMED_CAPTURE_KEYS = new Set([
  'Space', 'Tab', 'Enter', 'Return', 'Escape', 'Backspace', 'Delete', 'Insert',
  'Home', 'End', 'PageUp', 'PageDown', 'Up', 'Down', 'Left', 'Right'
])
// ==== ここまで自動生成: limits ====
// app から届く表示文言を丸める。**拡張は文言を1つも持たない**ので、落とすと画面から
// 文字が消える（機能は動いたまま）。長さだけ切って、型が違えば空にする。
function stepLabel(v) {
  return typeof v === 'string' ? v.slice(0, MAX_STEP_LABEL_LENGTH) : ''
}

function isValidCaptureKey(k) {
  return /^[A-Za-z0-9]$/.test(k) || /^F([1-9]|1[0-9]|2[0-4])$/.test(k) || NAMED_CAPTURE_KEYS.has(k)
}

let cachedSettings = null      // 最後に受信した settings メッセージ（新規タブ接続時に送る）
const portSet = new Set()      // 全 port（ブロードキャスト用）
const portByTab = new Map()    // tabId -> port（アクティブタブ特定用）
const tabWindowId = new Map()  // tabId -> 最新の windowId（タブを別ウィンドウへ移動しても追従する）
let lastActiveTabId = null     // 直近にタイムコードを送ってきたタブ
let lastFocusedTabId = null    // 直近にフォーカス状態でタイムコードを送ってきたタブ
let captureTabId = null        // 直近に pre-capture / clip-arming を送ったタブ（UI 復帰漏れ防止）

function byteLength(value) {
  return new TextEncoder().encode(value).length
}

// 不正・過大な値は落として content.js 側の既定にフォールバックさせる
function clampHoldMs(value) {
  const n = Number(value)
  if (!Number.isFinite(n) || n <= 0) return undefined
  return Math.min(Math.round(n), MAX_UI_HOLD_MS)
}

function finiteNumber(value) {
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

function boundedNumber(value, min, max) {
  const n = finiteNumber(value)
  return n == null || n < min || n > max ? null : n
}

function text(value, max) {
  return typeof value === 'string' ? value.slice(0, max) : ''
}

function safeUrl(value) {
  if (typeof value !== 'string' || value.length > MAX_URL_LENGTH) return null
  try {
    const url = new URL(value)
    return url.protocol === 'http:' || url.protocol === 'https:' ? url.toString() : null
  } catch {
    return null
  }
}

function safeRect(value) {
  if (!value || typeof value !== 'object') return null
  const left = boundedNumber(value.left, MIN_SCREEN_COORD, MAX_SCREEN_COORD)
  const top = boundedNumber(value.top, MIN_SCREEN_COORD, MAX_SCREEN_COORD)
  const width = boundedNumber(value.width, 0, MAX_SCREEN_SIZE)
  const height = boundedNumber(value.height, 0, MAX_SCREEN_SIZE)
  return left == null || top == null || width == null || height == null
    ? null
    : { left, top, width, height }
}

// 映像そのものの画素数。0 や範囲外は null（アプリ側は null のとき縮めない）。
function safeVideoSize(value) {
  if (!value || typeof value !== 'object') return null
  const width = boundedNumber(value.width, 1, MAX_SCREEN_SIZE)
  const height = boundedNumber(value.height, 1, MAX_SCREEN_SIZE)
  return width == null || height == null ? null : { width, height }
}

function normalizePortMessage(msg) {
  if (!msg || typeof msg !== 'object') return null
  if (msg.type === 'ping') return { type: 'ping' }
  // 録画中にコマ通知が途切れたことの知らせ（値は持たない）。content.js の rVFC ループが
  // <video> の差し替えなどで止まると送られる。落とすと「表が録画の途中で終わっているのに
  // 誰も気づかない」状態に戻るので、そのまま中継する。
  if (msg.type === 'frame-gap') return { type: 'frame-gap' }
  // 撮影の前に隠すはずの UI が見つからなかった（content-capture.js）。アプリは診断用のログにだけ残す。
  if (msg.type === 'player-ui-missing') {
    const host = typeof msg.host === 'string' ? msg.host.slice(0, MAX_URL_LENGTH) : ''
    return host ? { type: 'player-ui-missing', host } : null
  }
  // 知らせをページに出した（アプリから来た notice の id）。届かないとアプリ側にも同じ知らせが出る。
  if (msg.type === 'notice-shown') {
    const requestId = typeof msg.requestId === 'string' ? msg.requestId.slice(0, MAX_REQUEST_ID_LENGTH) : ''
    return requestId ? { type: 'notice-shown', requestId } : null
  }
  if (msg.type === 'clip-armed-painted') {
    const requestId = typeof msg.requestId === 'string' ? msg.requestId.slice(0, MAX_REQUEST_ID_LENGTH) : ''
    const paintedAt = boundedNumber(msg.paintedAt, 0, MAX_EPOCH_MS)
    return requestId && paintedAt != null
      ? { type: 'clip-armed-painted', requestId, paintedAt }
      : null
  }
  // 録画中に content.js が送る素材のコマ通知。mediaTime は素材のタイムライン上の秒、
  // displayAt はそのコマが画面に出る epoch ミリ秒。録画のコマ供給を駆動する値なので、
  // 欠けた値・範囲外は中継せず落とす（黙って 0 を送ると全コマの対応がずれる）。
  // presentedFrames は無くても中継する（古い content.js・返さないブラウザ）。**欠けても
  // 従来の数え方に落ちるだけだが、ここで丸ごと落とすと抜けの枚数が永久に推定のままになる。**
  if (msg.type === 'frame') {
    const mediaTime = boundedNumber(msg.mediaTime, 0, MAX_TIMECODE_SECONDS)
    const displayAt = boundedNumber(msg.displayAt, 0, MAX_EPOCH_MS)
    if (mediaTime == null || displayAt == null) return null
    const presentedFrames = boundedNumber(msg.presentedFrames, 0, MAX_PRESENTED_FRAMES)
    const out = { type: 'frame', mediaTime, displayAt }
    if (presentedFrames != null) out.presentedFrames = presentedFrames
    if (Number.isSafeInteger(msg.seekId) && msg.seekId >= 0) out.seekId = msg.seekId
    // 診断用の時刻（content-frames.js の reportFrame 参照）。ここで落とすと app まで届かない。
    const presentedAt = boundedNumber(msg.presentedAt, 0, MAX_EPOCH_MS)
    const calledAt = boundedNumber(msg.calledAt, 0, MAX_EPOCH_MS)
    if (presentedAt != null) out.presentedAt = presentedAt
    if (calledAt != null) out.calledAt = calledAt
    // コマの絵（content-frames.js の frameThumb）。32x32 の白黒を base64 にしたものだけを通す。
    if (typeof msg.thumb === 'string' && THUMB_BASE64.test(msg.thumb)) out.thumb = msg.thumb
    return out
  }
  if (msg.type !== 'timecode') return null

  const currentTime = msg.currentTime === null ? null : boundedNumber(msg.currentTime, 0, MAX_TIMECODE_SECONDS)
  const windowLeft = boundedNumber(msg.windowLeft, MIN_SCREEN_COORD, MAX_SCREEN_COORD)
  const windowTop = boundedNumber(msg.windowTop, MIN_SCREEN_COORD, MAX_SCREEN_COORD)
  const windowWidth = boundedNumber(msg.windowWidth, MIN_SCREEN_SIZE, MAX_SCREEN_SIZE)
  const windowHeight = boundedNumber(msg.windowHeight, MIN_SCREEN_SIZE, MAX_SCREEN_SIZE)
  const innerWidth = boundedNumber(msg.innerWidth, MIN_SCREEN_SIZE, MAX_SCREEN_SIZE)
  const innerHeight = boundedNumber(msg.innerHeight, MIN_SCREEN_SIZE, MAX_SCREEN_SIZE)
  const devicePixelRatio = boundedNumber(msg.devicePixelRatio, MIN_DEVICE_PIXEL_RATIO, MAX_DEVICE_PIXEL_RATIO)
  if (
    (currentTime === null && msg.currentTime !== null) ||
    windowLeft == null ||
    windowTop == null ||
    windowWidth == null ||
    windowHeight == null ||
    innerWidth == null ||
    innerHeight == null ||
    devicePixelRatio == null
  ) {
    return null
  }

  return {
    type: 'timecode',
    currentTime,
    title: text(msg.title, MAX_TITLE_LENGTH),
    url: safeUrl(msg.url),
    focused: msg.focused === true,
    requestId: typeof msg.requestId === 'string' ? msg.requestId.slice(0, MAX_REQUEST_ID_LENGTH) : undefined,
    windowLeft,
    windowTop,
    windowWidth,
    windowHeight,
    innerWidth,
    innerHeight,
    devicePixelRatio,
    videoRect: safeRect(msg.videoRect),
    // 静止画を配信の実寸より大きく保存しないために使う。落とすと「自動」の解像度が効かない。
    videoSize: safeVideoSize(msg.videoSize),
    fullscreen: msg.fullscreen === true,
    paused: typeof msg.paused === 'boolean' ? msg.paused : undefined,
    playing: typeof msg.playing === 'boolean' ? msg.playing : undefined,
    // 素材のコマ間隔。**ここに書き足し忘れると content.js が送っていても消える**
    // （この関数は項目を1つずつ書き写して作り直すため）。実際にそれで
    // 「ビットレートが連動しない」ように見えた（2026-08-13）。
    frameDurMs: boundedNumber(msg.frameDurMs, MIN_SOURCE_FRAME_MS, MAX_SOURCE_FRAME_MS),
    // アプリが同梱の拡張と版を比べ、再読み込みが要ることを知らせる。表示にしか使わないので長さだけ切る。
    version: typeof msg.version === 'string' ? msg.version.slice(0, 32) : undefined
  }
}

function normalizeServerMessage(data) {
  if (typeof data !== 'string' || byteLength(data) > MAX_WS_MESSAGE_BYTES) return null

  let msg
  try {
    msg = JSON.parse(data)
  } catch {
    return null
  }

  if (!msg || typeof msg !== 'object') return null
  if (msg.type === 'connected') return { type: 'connected' }
  // holdMs: プレーヤー UI を隠したままにする上限（録画では録画の長さぶん伸ばす）。
  // 省略時は content.js 側の既定にフォールバックする。
  // video: true のときだけ content.js は OS カーソルを消す（スクショはカーソルが
  // そもそもキャプチャに写らないため消す必要が無い）。
  if (msg.type === 'pre-capture') {
    return { type: 'pre-capture', holdMs: clampHoldMs(msg.holdMs), video: msg.video === true }
  }
  // 録画の「準備中」表示の出し／消し。記録が始まる前だけ出るので録画には写らない
  // （app 側 recording.ts の waitForSteadyFrames）。**pre-capture と同じくアクティブタブへ送る**
  // —— 全ポートへ配ると、裏のタブにも準備中が出たまま残る。
  // 文言は app 側が持つ（拡張は言語を知らない）。stepLabels と同じ渡し方。
  if (msg.type === 'clip-arming') return { type: 'clip-arming', label: stepLabel(msg.label) }
  if (msg.type === 'clip-armed') {
    return {
      type: 'clip-armed',
      requestId: typeof msg.requestId === 'string' ? msg.requestId.slice(0, MAX_REQUEST_ID_LENGTH) : undefined
    }
  }
  // immediate: ホスト別の復帰待ちを踏まずにすぐ戻す（クリップ録画のみ。content-capture.js の
  // restoreDelayFor を参照）。
  if (msg.type === 'post-capture') return { type: 'post-capture', immediate: msg.immediate === true }
  if (msg.type === 'notice') {
    const level = ['info', 'success', 'warning', 'error'].includes(msg.level) ? msg.level : 'info'
    const message = typeof msg.message === 'string' ? msg.message.slice(0, MAX_NOTICE_MESSAGE_LENGTH) : ''
    // id: ページに出したら同じ id で notice-shown を返す（出せなかったときだけアプリ側に出すため）。
    const id = typeof msg.id === 'string' && msg.id ? msg.id.slice(0, MAX_REQUEST_ID_LENGTH) : undefined
    return message ? { type: 'notice', level, message, pending: msg.pending === true, id } : null
  }
  if (msg.type === 'request-timecode') {
    return {
      type: 'request-timecode',
      requestId: typeof msg.requestId === 'string' ? msg.requestId.slice(0, MAX_REQUEST_ID_LENGTH) : undefined,
      immediate: msg.immediate === true
    }
  }
  // アプリが新しい版をフォルダに置いた。自分を読み込み直す（開いているページには onInstalled で差し込み直す）。
  if (msg.type === 'reload-extension') return { type: 'reload-extension' }
  if (msg.type === 'replay-frames') return { type: 'replay-frames', active: msg.active === true }
  if (msg.type === 'settings') {
    const rawKey = typeof msg.captureKey === 'string' ? msg.captureKey : ''
    const captureKey = isValidCaptureKey(rawKey) ? rawKey : 'S'
    // **ここは項目を1つずつ書き写して作り直す。** 書き足し忘れると content.js まで届かない
    // （過去にビットレートの連動をこれで丸ごと落とした。extension-parity.test.ts が固定）。
    const stepLabels = {
      blocked: stepLabel(msg.stepLabels?.blocked),
      dropped: stepLabel(msg.stepLabels?.dropped)
    }
    return { type: 'settings', captureKey, stepLabels }
  }
  return null
}

function sendWsMessage(msg) {
  if (!ws || ws.readyState !== WebSocket.OPEN) return
  const data = JSON.stringify(msg)
  if (byteLength(data) <= MAX_WS_MESSAGE_BYTES) ws.send(data)
}

// フォーカスを失った別モニターのウィンドウも、選択中のタブは録画できる。
// タブ切替時は、次の5秒ごとの時刻通知を待たずに古い対象を解除する。
const hiddenTabs = new Set()
const tabEpoch = new Map()
function hideTab(tabId) {
  if (hiddenTabs.has(tabId)) return
  hiddenTabs.add(tabId)
  tabEpoch.set(tabId, (tabEpoch.get(tabId) ?? 0) + 1)
  sendWsMessage({ type: 'tab-hidden', tabId })
  try { portByTab.get(tabId)?.postMessage({ type: 'post-capture', immediate: true }) } catch {}
  try { portByTab.get(tabId)?.postMessage({ type: 'replay-frames', active: false }) } catch {}
}

chrome.tabs?.onActivated?.addListener(({ windowId, tabId }) => {
  for (const [id, port] of portByTab) {
    const winId = tabWindowId.get(id) ?? port.sender?.tab?.windowId
    if (winId === windowId && id !== tabId) hideTab(id)
  }
  hiddenTabs.delete(tabId)
})

chrome.tabs?.onAttached?.addListener((tabId, { newWindowId }) => {
  if (portByTab.has(tabId) && newWindowId != null) {
    tabWindowId.set(tabId, newWindowId)
  }
})

function notifyAllPorts(msg) {
  for (const port of portSet) {
    try { port.postMessage(msg) } catch {}
  }
}

function postToTab(tabId, msg) {
  const port = tabId != null ? portByTab.get(tabId) : null
  if (!port) return false
  if (msg.type === 'pre-capture' || msg.type === 'clip-arming') captureTabId = tabId
  try { port.postMessage(msg) } catch {}
  return true
}

function notifyActiveTab(msg) {
  // 撮影後の復帰は、途中でフォーカスが移っても開始時のタブだけに送る。
  if ((msg.type === 'post-capture' || msg.type === 'clip-armed') && captureTabId != null) {
    const tabId = captureTabId
    if (msg.type === 'post-capture') captureTabId = null
    if (postToTab(tabId, msg)) return
  }
  const deliver = (tabId) => postToTab(tabId, msg)
  chrome.windows.getLastFocused({ windowTypes: ['normal', 'popup'] }, (win) => {
    if (win?.id) {
      chrome.tabs.query({ active: true, windowId: win.id }, (tabs) => {
        const tabId = tabs[0]?.id
        if (tabId != null && portByTab.has(tabId)) {
          deliver(tabId)
          return
        }
        sendToLastActive(deliver)
      })
    } else {
      sendToLastActive(deliver)
    }
  })
}

function sendToLastActive(deliver) {
  const tabId = lastFocusedTabId ?? lastActiveTabId
  if (tabId != null && !hiddenTabs.has(tabId)) deliver(tabId)
}

function connectWS() {
  if (ws && (ws.readyState === WebSocket.CONNECTING || ws.readyState === WebSocket.OPEN)) return

  const url = `ws://127.0.0.1:${WS_PORTS[portIndex]}`
  // 一度でも open したかを憶えておく。open せずに閉じた＝そのポートにアプリが居ない
  // ので次の候補へ進む。open 後の close はアプリの終了・再起動なので、同じポートで待つ。
  let opened = false

  console.log('[Shiori SW] connecting to', url)
  ws = new WebSocket(url)

  ws.addEventListener('open', () => {
    opened = true
    console.log('[Shiori SW] WS connected on port', WS_PORTS[portIndex])
    clearTimeout(reconnectTimer)
    reconnectTimer = null
    reconnectDelay = RECONNECT_DELAY_MIN
    notifyAllPorts({ type: 'ws-connected' })
  })

  ws.addEventListener('message', (event) => {
    const msg = normalizeServerMessage(event.data)
    if (!msg) return
    if (msg.type === 'reload-extension') { chrome.runtime.reload(); return }
    if (msg.type === 'settings') cachedSettings = msg
    if (['request-timecode', 'pre-capture', 'post-capture', 'notice', 'clip-arming', 'clip-armed'].includes(msg.type)) {
      notifyActiveTab(msg)
    } else if (msg.type === 'replay-frames' && msg.active) {
      notifyActiveTab(msg)
    } else {
      notifyAllPorts(msg)
    }
  })

  ws.addEventListener('close', () => {
    ws = null
    captureTabId = null
    notifyAllPorts({ type: 'ws-disconnected' })
    clearTimeout(reconnectTimer)

    if (opened) {
      // 繋がっていた相手が消えた（アプリの終了・更新）。ポートは変えず、最短で待ち直す。
      console.log('[Shiori SW] WS disconnected, retry in', reconnectDelay, 'ms')
      reconnectTimer = setTimeout(connectWS, reconnectDelay)
      reconnectDelay = Math.min(RECONNECT_DELAY_MAX, reconnectDelay * 2)
      return
    }

    // 繋がらなかった。次の候補へ。待ち時間を伸ばすのは候補を 1 周してからにする。
    portIndex = (portIndex + 1) % WS_PORTS.length
    const cycled = portIndex === 0
    console.log('[Shiori SW] no app on that port, next candidate in',
      cycled ? reconnectDelay : RECONNECT_DELAY_NEXT_PORT, 'ms')
    reconnectTimer = setTimeout(connectWS, cycled ? reconnectDelay : RECONNECT_DELAY_NEXT_PORT)
    if (cycled) reconnectDelay = Math.min(RECONNECT_DELAY_MAX, reconnectDelay * 2)
  })

  ws.addEventListener('error', () => ws?.close())
}

// 拡張が読み込み直されたら（アプリが新しい版を置いた・拡張機能ページで再読み込みした）、開いているページへ
// ページで動く部分を差し込み直す。**差し込まないと、ページを読み直すまでコマ送りも撮影も効かない**
// （読み込み直す前の古い部分は止まる。content.js の retireOldScripts）。
// ページの main world で動く netflix-main.js は差し込まない：拡張を読み込み直しても止まらずに残っていて、
// 二重に入れると Netflix の再生制御が 2 回走る。
async function reinjectContentScripts() {
  const entries = (chrome.runtime.getManifest().content_scripts || []).filter((entry) => entry.world !== 'MAIN')
  for (const entry of entries) {
    let tabs = []
    try { tabs = await chrome.tabs.query({ url: entry.matches }) } catch { continue }
    for (const tab of tabs) {
      if (tab.id == null || tab.discarded) continue
      try { await chrome.scripting.executeScript({ target: { tabId: tab.id }, files: entry.js }) } catch {}
    }
  }
}
chrome.runtime.onInstalled.addListener(({ reason }) => {
  if (reason === 'install' || reason === 'update') void reinjectContentScripts()
})
chrome.runtime.onStartup?.addListener(() => {
  connectWS()
})

chrome.runtime.onConnect.addListener((port) => {
  if (port.name !== 'shiori') return
  portSet.add(port)
  const tabId = port.sender?.tab?.id
  if (tabId != null) {
    portByTab.set(tabId, port)
    if (port.sender?.tab?.windowId != null) tabWindowId.set(tabId, port.sender.tab.windowId)
    hiddenTabs.delete(tabId)
  }

  port.onMessage.addListener((msg) => {
    if (tabId != null && portByTab.get(tabId) !== port) return
    if (tabId != null && msg?.type === 'tab-hidden') {
      hideTab(tabId)
      return
    }
    const safeMsg = normalizePortMessage(msg)
    if (!safeMsg) return
    if (hiddenTabs.has(tabId) && safeMsg.type !== 'timecode' && safeMsg.type !== 'ping') return
    // 同じ動画を複数タブで開いていても、再生時刻とコマの送信元を区別する。
    if (tabId != null && (safeMsg.type === 'timecode' || safeMsg.type === 'frame')) {
      safeMsg.tabId = tabId
    }
    if (safeMsg.type === 'timecode') {
      // window.screenLeft/Top は popup ウィンドウで不正な値を返すことがある。
      // chrome.windows API 経由で実際の画面座標に上書きする。
      const windowId = tabWindowId.get(tabId) ?? port.sender?.tab?.windowId
      if (windowId != null) {
        const epoch = tabEpoch.get(tabId)
        chrome.windows.get(windowId, { populate: true }, (win) => {
          const unavailable = chrome.runtime.lastError || !win
          if (portByTab.get(tabId) !== port || epoch !== tabEpoch.get(tabId)) return
          if (unavailable || win.state === 'minimized' || !win.tabs?.some(t => t.id === tabId && t.active)) {
            hideTab(tabId)
            return
          }
          hiddenTabs.delete(tabId)
          lastActiveTabId = tabId
          if (safeMsg.focused) lastFocusedTabId = tabId
          if (win.left != null) safeMsg.windowLeft = win.left
          if (win.top != null) safeMsg.windowTop = win.top
          if (win.state) safeMsg.maximized = win.state === 'maximized'
          // Firefox scales window.outerWidth/Height with page zoom. Keep the
          // outer dimensions in the same screen units as windows.get's origin.
          if (win.width > 0 && win.height > 0) {
            safeMsg.windowWidth = win.width
            safeMsg.windowHeight = win.height
          }
          sendWsMessage(safeMsg)
        })
        return
      }
    }
    sendWsMessage(safeMsg)
  })

  port.onDisconnect.addListener(() => {
    portSet.delete(port)
    if (tabId != null && portByTab.get(tabId) === port) {
      hideTab(tabId)
      portByTab.delete(tabId)
      tabWindowId.delete(tabId)
      hiddenTabs.delete(tabId)
      tabEpoch.delete(tabId)
      if (lastActiveTabId === tabId) lastActiveTabId = null
      if (lastFocusedTabId === tabId) lastFocusedTabId = null
      if (captureTabId === tabId) captureTabId = null
    }
  })

  if (ws && ws.readyState === WebSocket.OPEN) {
    port.postMessage({ type: 'ws-connected' })
    if (cachedSettings) port.postMessage(cachedSettings)
  } else if (!ws || ws.readyState === WebSocket.CLOSING || ws.readyState === WebSocket.CLOSED) {
    // WS 切断中に新しいタブが接続してきたら、バックオフ満了を待たずに即再接続する。
    // 「アプリを起動し直したのに拡張がしばらく繋がらない」体感を短縮する。
    // connectWS() は CONNECTING/OPEN のときは何もしないので、多重接続にはならない。
    reconnectDelay = RECONNECT_DELAY_MIN
    clearTimeout(reconnectTimer)
    reconnectTimer = null
    connectWS()
  }
})

connectWS()
