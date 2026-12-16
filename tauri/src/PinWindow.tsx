import { useEffect, useRef, useState } from 'react'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { commands } from './bindings'

interface PinWindowProps {
  imageId: number
  httpPort: number
}

const OPACITY_STEPS = [1.0, 0.75, 0.45] as const

export default function PinWindow({ imageId, httpPort }: PinWindowProps) {
  const [hovered, setHovered] = useState(false)
  const [alwaysOnTop, setAlwaysOnTop] = useState(true)
  const [flipped, setFlipped] = useState(false)
  const [opacityIdx, setOpacityIdx] = useState(0)
  const [zoom, setZoom] = useState(1)
  const [pan, setPan] = useState({ x: 0, y: 0 })
  const panDragRef = useRef<{ startX: number; startY: number; origX: number; origY: number } | null>(null)

  const imgSrc = `http://127.0.0.1:${httpPort}/capfile?id=${imageId}&kind=image`

  function resetView() {
    setZoom(1)
    setPan({ x: 0, y: 0 })
  }

  async function toggleAlwaysOnTop() {
    const next = !alwaysOnTop
    try {
      await getCurrentWindow().setAlwaysOnTop(next)
      setAlwaysOnTop(next)
    } catch (err) {
      console.error('[pin] setAlwaysOnTop failed', err)
    }
  }

  async function cycleOpacity() {
    const nextIdx = (opacityIdx + 1) % OPACITY_STEPS.length
    const nextVal = OPACITY_STEPS[nextIdx]
    try {
      await commands.setWindowOpacity(nextVal)
      setOpacityIdx(nextIdx)
    } catch (err) {
      console.error('[pin] setWindowOpacity failed', err)
    }
  }

  function closeWindow() {
    void getCurrentWindow().close()
  }

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        closeWindow()
      } else if (e.key === '0') {
        e.preventDefault()
        resetView()
      } else if (e.key === 'h' || e.key === 'H') {
        e.preventDefault()
        setFlipped((v) => !v)
      } else if (e.key === 'p' || e.key === 'P') {
        e.preventDefault()
        void toggleAlwaysOnTop()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  })

  function handleMouseDown(e: React.MouseEvent<HTMLDivElement>) {
    if (e.button !== 0) return
    if ((e.target as HTMLElement).closest('button')) return
    if (zoom <= 1.01) {
      void getCurrentWindow().startDragging()
      return
    }
    e.preventDefault()
    panDragRef.current = {
      startX: e.clientX,
      startY: e.clientY,
      origX: pan.x,
      origY: pan.y,
    }
  }

  function handleMouseMove(e: React.MouseEvent<HTMLDivElement>) {
    const d = panDragRef.current
    if (!d) return
    setPan({
      x: d.origX + (e.clientX - d.startX),
      y: d.origY + (e.clientY - d.startY),
    })
  }

  function handleMouseUp() {
    panDragRef.current = null
  }

  function handleWheel(e: React.WheelEvent<HTMLDivElement>) {
    e.preventDefault()
    const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15
    setZoom((prev) => {
      const next = Math.min(6, Math.max(1, prev * factor))
      if (next <= 1.01) {
        setPan({ x: 0, y: 0 })
        return 1
      }
      return next
    })
  }

  const opacityPct = Math.round(OPACITY_STEPS[opacityIdx] * 100)

  return (
    <div
      style={{
        position: 'fixed',
        inset: 0,
        background: '#0d0d10',
        border: '1px solid rgba(255, 255, 255, 0.14)',
        overflow: 'hidden',
        userSelect: 'none',
        cursor: zoom > 1.01 ? 'grab' : 'move',
      }}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => {
        setHovered(false)
        panDragRef.current = null
      }}
      onMouseDown={handleMouseDown}
      onMouseMove={handleMouseMove}
      onMouseUp={handleMouseUp}
      onDoubleClick={resetView}
      onWheel={handleWheel}
    >
      <img
        src={imgSrc}
        alt=""
        draggable={false}
        style={{
          width: '100%',
          height: '100%',
          objectFit: 'contain',
          display: 'block',
          pointerEvents: 'none',
          transform: `translate(${pan.x}px, ${pan.y}px) scale(${flipped ? -zoom : zoom}, ${zoom})`,
          transformOrigin: 'center center',
        }}
      />

      <div
        style={{
          position: 'absolute',
          top: 8,
          right: 8,
          display: 'flex',
          alignItems: 'center',
          gap: 4,
          padding: '4px 6px',
          borderRadius: 8,
          background: 'rgba(13, 13, 16, 0.82)',
          border: '1px solid rgba(255, 255, 255, 0.14)',
          backdropFilter: 'blur(6px)',
          opacity: hovered ? 1 : 0,
          pointerEvents: hovered ? 'auto' : 'none',
          transition: 'opacity 120ms ease',
        }}
      >
        {zoom > 1.01 && (
          <button
            type="button"
            style={btnStyle}
            title="ウィンドウ移動（ドラッグ）"
            onMouseDown={(e) => {
              e.stopPropagation()
              void getCurrentWindow().startDragging()
            }}
          >
            ✥
          </button>
        )}
        <button
          type="button"
          style={{
            ...btnStyle,
            color: alwaysOnTop ? '#7dd3fc' : '#a1a1aa',
          }}
          title={alwaysOnTop ? '最前面固定 ON (P)' : '最前面固定 OFF (P)'}
          onClick={() => void toggleAlwaysOnTop()}
        >
          PIN
        </button>
        <button
          type="button"
          style={{
            ...btnStyle,
            color: flipped ? '#7dd3fc' : '#e4e4e7',
          }}
          title="左右反転 (H)"
          onClick={() => setFlipped((v) => !v)}
        >
          ⇄
        </button>
        <button
          type="button"
          style={{
            ...btnStyle,
            color: opacityIdx > 0 ? '#7dd3fc' : '#e4e4e7',
          }}
          title="不透明度を切り替え"
          onClick={() => void cycleOpacity()}
        >
          {opacityPct}%
        </button>
        <button
          type="button"
          style={btnStyle}
          title="閉じる (Esc)"
          onClick={closeWindow}
        >
          ×
        </button>
      </div>
    </div>
  )
}

const btnStyle: React.CSSProperties = {
  border: 'none',
  background: 'transparent',
  color: '#e4e4e7',
  fontSize: 11,
  fontWeight: 600,
  padding: '2px 6px',
  borderRadius: 5,
  cursor: 'pointer',
  lineHeight: 1.4,
  fontFamily: 'system-ui, -apple-system, sans-serif',
}
