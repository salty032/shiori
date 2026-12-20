import { create } from 'zustand'

// 修復後は同じ画像 ID でもサムネイルが変わる。表示中の一覧も再取得する。
export const useThumbnailRevision = create<number>(() => 0)

export function refreshThumbnails(): void {
  useThumbnailRevision.setState((revision) => revision + 1)
}
