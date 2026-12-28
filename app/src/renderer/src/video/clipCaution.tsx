// この録画のコマを信用してよいか。ビューアと動画編集で同じ判定・同じ言葉を出すための入口。
// 判定の線と文言はここに書かない（frameTable.ts・shared/frame-severity.ts・frameReadout.ts）。
import { Fragment, useMemo, useState } from 'react'
import type { ClipFrames } from '../../../shared/api.video'
import { isPrecisionGuaranteed } from '../../../shared/frame-severity'
import { useT, type Translate } from '../i18n'
import { font, radius, weight } from '../styles'
import { buildGapIndex, clipStatus, FRAME_COLOR, type ClipStatusLine, type GapIndex } from './frameReadout'
import { isClipUnreliable } from './frameTable'
import { VC_OVERLAY_HEIGHT } from './videoControls'

export interface ClipCaution {
  /** 録画全体に付く印（「要注意」「精度保証外」）。無ければ null */
  badge: { label: string; color: string } | null
  /** 押したときに出す説明 */
  lines: ClipStatusLine[]
}

export function clipCaution(
  frames: ClipFrames | null,
  clip: { fps: number | null | undefined; source?: string },
  tr: Translate['t'],
  index: GapIndex = buildGapIndex(frames)
): ClipCaution {
  if (!frames || frames.pts.length === 0) return { badge: null, lines: [] }
  const guaranteed = isPrecisionGuaranteed(clip.fps)
  const lines = clipStatus(frames, index, tr, guaranteed, clip.source)
  if (!frames.sourceBased && clip.source === 'import') return { badge: null, lines }
  if (!frames.sourceBased || frames.unconfirmed || !guaranteed) {
    return { badge: { label: tr('viewer.frameUnguaranteed'), color: FRAME_COLOR.muted }, lines }
  }
  // lines の先頭からは決めない。撮り逃しが多すぎるときの説明は「撮り逃し」の行だけで、
  // 「要注意」の語が入らない。
  if (isClipUnreliable(frames)) {
    return { badge: { label: tr('viewer.frameUnreliable'), color: FRAME_COLOR.alert }, lines }
  }
  return { badge: null, lines }
}

// コマ表示の置き場所。コントロールバー（ホバー時だけ出る）の上に重ねる。
// **バーの中に入れないのは、バーがホバー中しか出ないため** —— キーボードでコマ送りして
// いる間はポインタが映像の上に無いことが多く、肝心の番号が見えない。
export const frameReadoutStyle: React.CSSProperties = {
  position: 'absolute', left: 10, bottom: VC_OVERLAY_HEIGHT + 2, zIndex: 3,
  pointerEvents: 'auto', cursor: 'help',
  padding: '2px 7px', borderRadius: radius.md, background: 'rgba(26,26,26,0.72)',
  fontSize: font.xs, fontWeight: weight.medium, fontVariantNumeric: 'tabular-nums', letterSpacing: 0,
  whiteSpace: 'nowrap', textShadow: '0 1px 3px rgba(0,0,0,0.9)',
  transition: 'opacity 0.15s ease',
}

// この録画の状態の一覧（コマ番号や印を押すと開く）。コマ表示のすぐ上に、同じ調子で重ねる。
const frameLegendStyle: React.CSSProperties = {
  position: 'absolute', left: 10, bottom: VC_OVERLAY_HEIGHT + 30, zIndex: 4,
  pointerEvents: 'auto', cursor: 'pointer',
  // 2 列の格子。**説明文の左端を揃える**ため（横並びだと語の長さで開始位置がずれる）。
  display: 'grid', gridTemplateColumns: 'auto 1fr', columnGap: 10, rowGap: 6, alignItems: 'baseline',
  padding: '10px 13px', borderRadius: radius.md, background: 'rgba(26,26,26,0.86)',
  fontSize: font.xs, lineHeight: 1.5, color: 'rgba(255,255,255,0.92)',
  maxWidth: 'min(420px, calc(100% - 20px))',
  textShadow: '0 1px 3px rgba(0,0,0,0.9)',
}

export function ClipStatusPanel({ lines, onClose }: { lines: ClipStatusLine[]; onClose: () => void }): React.JSX.Element {
  return (
    <div style={frameLegendStyle} onClick={(e) => { e.stopPropagation(); onClose() }}>
      {lines.map((line, i) => (
        line.label === null
          ? <span key={i} style={{ gridColumn: '1 / -1' }}>{line.text}</span>
          : (
            <Fragment key={i}>
              <span style={{ color: line.color, fontWeight: weight.medium, whiteSpace: 'nowrap' }}>{line.label}</span>
              <span>{line.text}</span>
            </Fragment>
          )
      ))}
    </div>
  )
}

/**
 * コマ番号を出さない画面（動画編集）用。録画全体の印だけを映像の左下に重ね、押すと説明を開く。
 * 印が無い録画では何も出さない。映像を包む position: relative の箱の中に置く。
 */
export function ClipCautionOverlay({ frames, fps, source, playing }: {
  frames: ClipFrames | null
  fps: number | null | undefined
  source?: string
  playing: boolean
}): React.JSX.Element | null {
  const { t } = useT()
  const [open, setOpen] = useState(false)
  const { badge, lines } = useMemo(() => clipCaution(frames, { fps, source }, t), [frames, fps, source, t])
  // 再生中はビューアのコマ番号と同じく隠す。
  if (!badge || playing) return null
  return (
    <>
      <span
        style={{ ...frameReadoutStyle, color: badge.color }}
        onClick={(e) => { e.stopPropagation(); setOpen((v) => !v) }}>
        {badge.label}
      </span>
      {open && <ClipStatusPanel lines={lines} onClose={() => setOpen(false)} />}
    </>
  )
}
