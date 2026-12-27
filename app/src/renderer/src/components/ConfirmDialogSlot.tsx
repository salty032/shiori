import type { Dispatch, SetStateAction } from 'react'
import ConfirmDialog from './ConfirmDialog'
import type { ConfirmDialogState } from '../hooks/useConfirmActions'

type Props = {
  dialog: ConfirmDialogState | null
  setDialog: Dispatch<SetStateAction<ConfirmDialogState | null>>
}

// 確認を 1 つだけ出す場所。確定の処理がすぐ次の確認を出すことがある（書き出しの聞き直し）。
// 前の確認は閉じる動きのあとで片付くので、次の確認は別の画面として出し、前の片付けに消させない。
export default function ConfirmDialogSlot({ dialog, setDialog }: Props) {
  if (!dialog) return null
  return (
    <ConfirmDialog
      key={dialog.message}
      {...dialog}
      onClose={() => setDialog((now) => (now === dialog ? null : now))}
    />
  )
}
