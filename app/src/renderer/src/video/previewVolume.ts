// 映像を見るときの音量と消音。ビューア・詳細パネル・動画編集で 1 つだけ持つ。
//
// 編集画面はビューアや詳細パネルの上に重なって開き、下の映像は残ったままになる。開いたときに
// 読むだけでは、編集中に変えた音量が下の映像へ戻らない。変わったらその場で全部へ配る。
//
// 「音声を外して保存」はここに入れない。保存する動画の話で、いま聞こえる音とは関係が無い。
import { useCallback, useLayoutEffect } from 'react'
import { create } from 'zustand'

export const usePreviewVolumeStore = create<{ volume: number; muted: boolean }>(() => ({ volume: 1, muted: false }))

function apply(v: HTMLVideoElement): void {
  const { volume, muted } = usePreviewVolumeStore.getState()
  if (v.volume !== volume) v.volume = volume
  if (v.muted !== muted) v.muted = muted
}

/**
 * videoRef の映像を共有の音量に合わせる。返した onVolumeChange は必ず <video> へ付ける。
 * 音量を変える側は今までどおり映像要素を直接触ればよい（VolumeControl・M・↑↓）。
 * id は映像が切り替わったことを知るため。<video key={id}> だと要素ごと入れ替わり、音量は既定に戻っている。
 */
export function usePreviewVolume(videoRef: React.RefObject<HTMLVideoElement | null>, id: number): {
  volume: number
  muted: boolean
  onVolumeChange: () => void
} {
  const { volume, muted } = usePreviewVolumeStore()

  useLayoutEffect(() => {
    const sync = (): void => { if (videoRef.current) apply(videoRef.current) }
    sync()
    return usePreviewVolumeStore.subscribe(sync)
  }, [videoRef, id])

  const onVolumeChange = useCallback(() => {
    const v = videoRef.current
    if (!v) return
    // 配られた側の映像からも同じ値で通知が来る。変わっていなければ何もしない（往復させない）。
    const cur = usePreviewVolumeStore.getState()
    if (cur.volume === v.volume && cur.muted === v.muted) return
    usePreviewVolumeStore.setState({ volume: v.volume, muted: v.muted })
  }, [videoRef])

  return { volume, muted, onVolumeChange }
}
