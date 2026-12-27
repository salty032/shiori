// @vitest-environment jsdom
// 元ファイルの無い画像があるときの聞き直し。確認画面の出し入れも含めて、画面と同じ部品で確かめる。
import { useState } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render } from '@testing-library/react'
import ConfirmDialogSlot from '../components/ConfirmDialogSlot'
import type { ConfirmDialogState } from './useConfirmActions'
import { useExportSelected } from './useExportSelected'
import { t, tp } from '../i18n'

const showToast = vi.fn()

function Screen() {
  const [dialog, setDialog] = useState<ConfirmDialogState | null>(null)
  const exportSelected = useExportSelected({ getDefaultIds: () => [1, 2, 3], showToast, setConfirmDialog: setDialog })
  return (
    <>
      <button onClick={() => { void exportSelected() }}>start</button>
      <ConfirmDialogSlot dialog={dialog} setDialog={setDialog} />
    </>
  )
}

afterEach(() => { cleanup(); showToast.mockClear(); vi.unstubAllGlobals() })

it('聞いている間にさらに無くなったら、書き出さずに新しい枚数でもう一度聞く', async () => {
  const exportImages = vi.fn(async (_ids: number[], options?: { agreedMissing?: number }) =>
    options?.agreedMissing === 53 ? { canceled: false, count: 70, truncated: false, notConverted: 0 }
      : options ? { canceled: false, missing: 53, exportable: 70 }
        : { canceled: false, missing: 3, exportable: 120 })
  Object.assign(window, { api: { exportImages } })
  const ask = (missing: number, rest: number) => t('dialog.exportMissing.message', { missing: String(missing), rest: String(rest) })
  const proceed = t('dialog.exportMissing.proceed')

  const ui = render(<Screen />)
  await act(async () => { fireEvent.click(ui.getByText('start')) })
  expect(ui.getByText(ask(3, 120))).toBeTruthy()
  await act(async () => { fireEvent.click(ui.getByText(proceed)) })
  // 前の確認の閉じる動きが終わっても、新しい確認が残っていること。
  await act(async () => { await new Promise((r) => setTimeout(r, 600)) })
  expect(ui.queryByText(ask(3, 120))).toBeNull()
  expect(ui.getByText(ask(53, 70))).toBeTruthy()
  expect(showToast).not.toHaveBeenCalled()

  await act(async () => { fireEvent.click(ui.getByText(proceed)) })
  await vi.waitFor(() => expect(ui.queryByText(ask(53, 70))).toBeNull())
  expect(exportImages).toHaveBeenCalledTimes(3)
  expect(showToast).toHaveBeenCalledWith(tp('toast.exported', 70), 'success')
})
