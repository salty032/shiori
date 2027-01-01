// 日本語の文言辞書。**このファイルが唯一の基準**で、キーを足したら en.ts にも足すこと
// （en.ts は Record<MessageKey, string> なので、足し忘れると typecheck が落ちる）。
//
// キー命名は `<領域>.<要素>`。領域は menu / tray / dialog / busy / notice / error /
// toolbar / sidebar / settings / viewer / detail / timeline / tag / video / shortcut。
//
// 英語側の用語は en.ts の冒頭コメントで固定している。訳を足すときは必ずそちらを見ること。
export const ja = {
  // ── トレイ / ネイティブメニュー ────────────────────────────────
  'menu.open': '開く',
  'menu.settings': '設定',
  'menu.quit': '終了',
  'tray.recording': 'Shiori — 録画中',

  // ── ネイティブダイアログ ──────────────────────────────────────
  'dialog.updateBusy.title': '更新の確認',
  'dialog.updateBusy.message': '{tasks}が進行中です',
  'dialog.updateBusy.detail': '更新するとアプリが再起動し、進行中の処理は中断されます。',
  'dialog.updateBusy.proceed': '処理を中止して更新',
  'dialog.updateBusy.cancel': 'キャンセル',
  'dialog.quitBusy.title': '終了の確認',
  'dialog.quitBusy.detail': '終了すると、進行中の処理は中断されます。',
  'dialog.quitBusy.proceed': '処理を中止して終了',
  'dialog.exportFolder': 'エクスポート先フォルダを選択',
  // 保存先の変更で、これまでのぶんを移す前の確認。**件数・容量・移す先を必ず出す。**
  // 実体のコピーなので分単位かかるうえ、移動中は移す先に 2 倍の空きが要る。
  // 「場所の設定を変えるだけ」と思っているまま何分も固まるのが最悪。
  'dialog.moveCaptures.title': '保存先の変更',
  'dialog.moveCaptures.message': '{count} 件（{size}）を {dest} へ移します',
  'dialog.moveCaptures.detail':
    'ファイルをコピーするため、件数によっては数分かかります。移動中は移動先に一時的に 2 倍の空きが必要です。\n\n' +
    '途中で止めたり失敗したりしても、保存先も記録も元のままです。',
  'dialog.moveCaptures.proceed': '移動する',
  // 書き出しを途中で欠けさせないため、元ファイルの無い画像があれば書く前に聞く（ipc-images.ts）。
  'dialog.exportMissing.message': '{missing}枚は元ファイルが無いので書き出せません。残りの{rest}枚を書き出しますか？',
  'dialog.exportMissing.libraryMessage': '{missing}枚は元ファイルが無いので書き出せません。残りの{rest}枚を書き出しますか？',
  'dialog.exportMissing.proceed': '書き出す',
  'dialog.importFolder': 'インポートするフォルダを選択',
  // 同じエクスポートを、PC を移したときは自分のものとして、人からもらったときは受け取ったものとして読む。
  // **勝手に決めずに聞く**（インポートはめったにしないので、毎回聞いても手間にならない）。
  'dialog.importLibrary.title': 'ライブラリのインポート',
  'dialog.importLibrary.message': '読み込み方を選んでください。',
  'dialog.importLibrary.restore': '自分のライブラリとして戻す',
  'dialog.importLibrary.restoreHint': 'エクスポートしたときの状態のまま復元します。\nPC を移行するときに使います。',
  'dialog.importLibrary.receive': '受け取った素材として追加する',
  'dialog.importLibrary.receiveHint': 'すべて取り込んだ素材として、今日の日付で追加します。\nほかの人から受け取ったときに使います。',
  // 実行中タスクを確認ダイアログへ差し込むときの区切り文字。
  'list.separator': '・',

  // ── 実行中タスクのラベル（更新・終了確認ダイアログに出る） ─────
  'busy.recording': '録画',
  'busy.import': '取り込み',
  'busy.libraryImport': 'インポート',
  'busy.export': 'エクスポート',
  'busy.retag': 'AIタグ付け',
  'busy.modelDownload': 'AIモデルのダウンロード',
  'busy.thumbRepair': 'サムネイルの修復',
  'busy.captureMove': '保存先の移動',
  'busy.trim': '動画の編集',

  // ── 起動時の致命的エラー ──────────────────────────────────────
  'error.dbOpen':
    'データベースを開けなかったため起動できませんでした。\n\n' +
    '他のプロセスがファイルをロックしていないか確認するか、PC を再起動してからもう一度お試しください。',
  'error.dbVersionTooNew':
    'このデータベースは新しい Shiori で更新済みのため、このバージョンでは開けません。\n\n' +
    'データを変更せず停止しました。Shiori を最新版へ戻してから起動してください。\n\n' +
    'データベースの版: {stored} / このアプリの対応版: {supported}',
  'error.dbMigrationBackupFailed':
    '更新前のデータベースをバックアップできなかったため、データを変更せず起動を中止しました。\n\n' +
    'ディスクの空き容量とウイルス対策ソフトを確認してから、もう一度起動してください。\n\n' +
    '{path}',
  // 起動処理が途中で止まったとき。console にしか出さないと、使う人からは「ウィンドウが
  // 出ない」「トレイに居るのに何もできない」としか見えず、原因を確かめる手段が無くなる。
  // {detail} には例外の1行目だけを入れる（スタックは console 側に残す）。
  'error.startupFailed':
    '起動の途中で処理が止まったため、Shiori を開けませんでした。\n\n' +
    'PC を再起動してから、もう一度お試しください。\n\n' +
    '原因: {detail}',
  // ウィンドウは出来ているが、その後の準備（ホットキー・ブラウザ連携・トレイ等）で
  // 止まった場合。使える部分が残っているので終了はさせず、何が欠けているかだけ伝える。
  'error.startupPartial':
    '起動の準備を完了できませんでした。\n\n' +
    '画面は開いていますが、キャプチャのホットキーやブラウザとの連携など、一部が動かない\n' +
    '可能性があります。Shiori を再起動してください。\n\n' +
    '原因: {detail}',
  'notice.settingsCorrupt': '設定ファイルが破損していたため、デフォルト設定で起動しました。',
  // 「読めなかった」は破損と違い、設定ファイル自体は無事なことが多い（ウイルス対策などが
  // 一時的に掴んでいた）。ここで設定を変えると無事なファイルを上書きしてしまうので、
  // 初期値で動いていることだけでなく、上書きの危険まで書く。
  'notice.settingsUnreadable':
    '設定ファイルを読み込めなかったため、デフォルト設定で起動しました。\n' +
    '元の設定ファイルを守るため、この起動中に変更した設定はファイルへ保存されません。Shiori を再起動してください。',
  // 壊れた DB を退避から戻せるとき／戻せないとき。タグ・メモ・タイムシートの打鍵は
  // この 1 ファイルにしか無いので、何が失われたのかを必ず数えられる形で出す。
  'dialog.dbRestore.title': 'データベースの復元',
  'dialog.dbRestore.message': 'データベースが壊れています',
  'dialog.dbRestore.detail':
    '{date} のバックアップから復元できます。復元後、Shiori を再起動します。\n\n' +
    '{date} より後に付けたタグ・メモ・タイムシートは失われます。壊れたファイルは消さずに\n' +
    'backups フォルダへ残すので、後から中身を取り出すこともできます。\n\n' +
    '画像と動画そのものは別のファイルなので、どちらを選んでも消えません。',
  'dialog.dbRestore.restore': 'バックアップから復元する',
  'dialog.dbRestore.quit': '終了する',
  'error.dbCorruptNoBackup':
    'データベースが壊れており、戻せるバックアップがありませんでした。\n\n' +
    '画像と動画そのものは別のファイルなので消えていません。タグ・メモ・タイムシートは\n' +
    '失われます。次のファイルを別の場所へ移してから、Shiori をもう一度起動してください。\n\n' +
    '{path}',
  'error.dbRestoreFailed':
    'データベースをバックアップから戻せませんでした。\n\n' +
    'ディスクの空きとウイルス対策ソフトを確認してから、もう一度起動してください。\n\n' +
    '{detail}',
  'notice.dbRestored':
    'データベースが壊れていたため、{date} のバックアップから復元しました。それより後に追加したタグ・メモ・タイムシートは含まれていません。',
  'notice.dbBackupFailed':
    'データベースをバックアップできませんでした。次に問題が発生した場合、最後に成功したバックアップ以降の変更を復元できない可能性があります。ディスクの空き容量を確認してください。',
  // 画面上の設定は変わっているがファイルには書けていない状態。黙っていると、次に起動した
  // ときだけ設定が巻き戻って原因が分からなくなる。
  'notice.settingsPersistFailed':
    '設定をファイルに保存できませんでした。この変更は Shiori を終了すると失われます。ウイルス対策ソフトやディスクの空き容量を確認してください。',
  // 候補ポートを全部試して駄目だったときだけ出る。1つ塞がっただけなら黙って隣へ移る。
  'notice.portInUse': 'ブラウザ拡張と接続できません。ポート {ports} は、すべて他のアプリが使用しているか、Windows によって予約されています。PC を再起動すると解消することがあります。',
  'notice.updated': 'Shiori を v{version} に更新しました',
  // アプリの更新に付いてきた拡張は、ブラウザ側で読み込み直すまで古いまま動く。
  // ブラウザ名も URL も出さない（Chrome / Edge / Vivaldi / Brave / Firefox で
  // 開く場所が違い、決め打ちすると存在しない画面を案内することになる）。
  'notice.extensionUpdated':
    'ブラウザ拡張を {from} → {to} に更新しました。ブラウザの拡張機能ページで再読み込みするまで、更新前のバージョンが動作します。',

  // ── キャプチャ ────────────────────────────────────────────────
  'notice.captureTargetNotFound':
    'キャプチャ対象を検出できませんでした。対応サイトの動画ページを開き、ブラウザ拡張が有効になっているか確認してください。',
  // ホットキーの誤作動で、ブラウザを隠している別のウィンドウが写っていた（occlusion.ts）。
  'notice.captureCovered': '動画の上に別のウィンドウが重なっているので撮りませんでした',
  'notice.captureBlackScreen':
    '映像が真っ黒に写っています。ブラウザの設定でハードウェアアクセラレーションをオフにしてください。',
  'notice.captureSaveFailed': 'キャプチャの保存に失敗しました',
  'notice.tagsNotSaved': 'タグを保存できませんでした。撮ったものは保存されています。',
  'notice.captureSaved': 'キャプチャを保存しました',
  'error.captureFailed': 'キャプチャに失敗しました。もう一度お試しください。',
  // 保存先に届かない（外付けを抜いた等）。**「失敗しました」で終わらせない**——
  // 原因が保存先だと分からないと、同じことを何度も繰り返すことになる。撮る前に出す。
  'error.captureRootUnavailable': '保存先のフォルダに届きません。ドライブがつながっているか確認するか、設定 > データ で保存先を選び直してください。',
  'error.hotkeyRegisterFailed':
    'ホットキー {hotkey} を登録できませんでした。他のアプリで使われている可能性があります。',
  'error.clipHotkeyRegisterFailed':
    '録画ホットキー {hotkey} を登録できませんでした。他のアプリで使われている可能性があります。',

  // ── 録画 / クリップ ───────────────────────────────────────────
  'notice.recordingNoAudio': '音声なしで録画しています（音声デバイスの初期化に失敗しました）。',
  'notice.videoRegionNotFound': '動画の表示領域を特定できませんでした。ページを再読み込みして、もう一度お試しください。',
  'notice.recordingEmpty': '録画データが空でした。短すぎる録画は保存されません。',
  'notice.screenCapturePermission':
    '画面録画の権限がありません。ブラウザのハードウェアアクセラレーションをオフにして、もう一度お試しください。',
  'notice.recordingError': '録画エラー: {message}',
  'notice.recordingDataInvalid': '録画データが不正なため保存できませんでした。',
  'notice.clipSaveFailed': '録画の保存に失敗しました',
  'notice.clipSaved': '録画を保存しました（{duration}{notes}）',
  'notice.clipSavedWithMissed': '録画を保存しました（{duration}{notes}・撮り逃し {count}コマ）',
  'notice.clipSavedChecking': '録画を保存しました（{duration}{notes}・撮り逃し 確認中）',
  'notice.clipSavedNoMissed': '録画を保存しました（{duration}{notes}・撮り逃し なし）',
  // 録画開始の合図から、記録を始めるまでの待ち（recording.ts の waitForSteadyFrames）。
  // 落ち着きを確認できないまま始めたときだけ、完了通知に添える。**黙って始めない** —— 待つ作りにした以上、
  // 待っても駄目だったことは画面から読めないと「待ったから大丈夫」と誤解される。
  'notice.clipNoteStartGap': '・先頭に抜けの可能性あり',
  'notice.clipNoteArming': '・冒頭に準備中の表示が写っている可能性あり',
  'notice.videoNotDetected':
    '動画を検出できませんでした。対応サイトの動画ページを開き、ブラウザ拡張が有効になっているか確認してください。',
  'notice.recorderPrepareFailed': 'レコーダーの準備に失敗しました。もう一度お試しください。',
  'notice.recordingSourceNotFound': '録画する画面が見つかりませんでした',
  'notice.recordingDisplayUncertain':
    '録画対象の画面を特定できませんでした。別のモニターが録画されている可能性があります。',
  'notice.recordingTimeout': '録画処理がタイムアウトしました。もう一度お試しください。',

  // ── データ書き出し / 読み込み ─────────────────────────────────
  'error.metadataTooLarge': 'metadata.jsonl が大きすぎます（上限{mb}MB）',
  'error.metadataMissing': 'metadata.jsonl が見つかりません',

  // ── ショートカット一覧（サイドバーのフライアウト） ────
  'shortcuts.heading': 'ショートカット',
  'shortcuts.hint': '設定 →「キャプチャ」で変更できます',
  // 同じフライアウトの下段。**「?」ボタンはこのアプリで唯一のヘルプ面**なので、
  // ショートカット以外の「困ったときに開くもの」もここへ集める。
  'help.whatsNew': '変更点を見る',
  'help.feedback': '不具合・要望を報告',
  // 「アプリからは何も送らない」ことを必ず添える（全ローカル完結が前提のため）。
  'help.feedbackHint': 'ブラウザで報告フォームが開きます。アプリから内容が送信されることはありません。',
  'shortcuts.group.capture': 'キャプチャ（ブラウザで再生中に）',
  'shortcuts.captureStill': '静止画を撮る',
  'shortcuts.captureClip': '動画を録画する（もう一度押すと止める）',
  'shortcuts.captureReplay': '直前の映像をリプレイ保存する',
  'shortcuts.group.global': '全体',
  'shortcuts.group.viewer': 'ビューア',
  'shortcuts.group.timesheet': 'タイムシート',
  'shortcuts.keys.doubleClick': 'ダブルクリック',
  'shortcuts.focusSearch': '検索欄にフォーカス',
  'shortcuts.quickTag': 'フォーカス中の画像にクイックタグ',
  'shortcuts.openSettings': '設定を開く',
  'shortcuts.copySelected': '選択中の画像をコピー',
  'shortcuts.pasteFromClipboard': 'クリップボードから画像を取り込み',
  'shortcuts.deleteSelected': '選択中の画像を削除',
  'shortcuts.undoGrid': '元に戻す（削除の取り消し／選択の取り消し）',
  'shortcuts.redo': 'やり直し',
  'shortcuts.prevNext': '前 / 次の画像へ',
  'shortcuts.toggleMute': '音を消す / 戻す',
  'shortcuts.viewerVolume': '音量を{percent}%上げる / 下げる',
  'shortcuts.toggleZoom': 'ズームの切り替え（画像）',
  'shortcuts.zoomInOutReset': 'ズームイン / アウト / リセット',
  'shortcuts.toggleDetails': '詳細パネルの表示切り替え',
  'shortcuts.deleteCurrent': '表示中の画像を削除',
  'shortcuts.undoRedo': '元に戻す / やり直し',

  // ── 共通アクション ────────────────
  'action.delete': '削除',
  'action.undo': '元に戻す',

  // ── 確認ダイアログ ───────────────
  'confirm.deleteTag.title': 'タグを削除',
  'confirm.deleteTag.message.one': 'タグ「{tag}」を{count}枚の画像すべてから削除しますか？この操作は元に戻せません。',
  'confirm.deleteTag.message.other': 'タグ「{tag}」を{count}枚の画像すべてから削除しますか？この操作は元に戻せません。',
  'confirm.deleteModel.title': 'AIタグ付けモデルを削除',
  'confirm.deleteModel.message': '再度使うには約360MBのモデルをダウンロードする必要があります。これまでに付与されたAIタグ（手動タグは除く）もライブラリ全体から削除されます。この操作は元に戻せません。',
  'confirm.bulkDelete.title': '画像を削除',
  'confirm.bulkDelete.message': '{count}件を削除します。{seconds}秒以内なら Ctrl+Z で元に戻せます',

  // ── トースト ───────────────────
  'toast.captureRegisterFailed': 'キャプチャ画像の登録に失敗しました。アプリを再起動してもう一度試してください。',
  'toast.captureAddFailed': 'キャプチャ画像を一覧に追加できませんでした',
  'toast.tagRemovedFromAll.one': 'タグ「{tag}」を{count}枚から削除しました',
  'toast.tagRemovedFromAll.other': 'タグ「{tag}」を{count}枚から削除しました',
  'toast.tagRemoveFailed': 'タグの削除に失敗しました',
  'toast.pastedFromClipboard': 'クリップボードから取り込みました',
  'toast.clipboardEmpty': 'クリップボードに画像がありません',
  'toast.pasteFailed': 'クリップボードからの取り込みに失敗しました',
  'toast.videoCopyUnsupported': '動画はクリップボードにコピーできません',
  'toast.copiedToClipboard': 'クリップボードにコピーしました',
  'toast.copyFailed': '画像のコピーに失敗しました',
  'toast.deleting.one': '{count}枚を削除中...',
  'toast.deleting.other': '{count}枚を削除中...',
  'toast.deleted.one': '画像を削除しました（Ctrl+Z でも戻せます）',
  'toast.deleted.other': '{count}枚を削除しました（Ctrl+Z でも戻せます）',
  'toast.deletedPartial': '{deleted}枚を削除しました。{failed}枚は削除できませんでした。',
  'toast.deleteFailed': '画像を削除できませんでした。ファイルの状態を確認してください。',
  'toast.deleteUndone': '削除を取り消しました',
  'toast.selectAllTruncated': '表示上限のため {shown} / {total} 枚のみ選択されました',
  'toast.exportBusy': '他のエクスポートが完了してからお試しください',
  'toast.exportNothingSelected': 'エクスポートする画像を選択してください',
  'toast.exportStopped.one': '{count}枚でエクスポートを中止しました',
  'toast.exportStopped.other': '{count}枚でエクスポートを中止しました',
  'toast.exported.one': '{count}枚をエクスポートしました',
  'toast.exported.other': '{count}枚をエクスポートしました',
  'toast.exportTruncatedSuffix': '（上限のため一部は対象外です）',
  'toast.exportAllMissing': '選んだ画像はどれも元ファイルが無いので、書き出せません',
  'toast.exportWriteFailed': '書き出し先に保存できなかったので、何も書き出していません',
  'toast.exportNotConvertedSuffix': '（うち{count}本はH.264に変換できず、録画したままの形式で書き出しました）',
  'toast.exportFailed': 'エクスポートに失敗しました。保存先やファイルの状態を確認してください。',
  'toast.startupToggleFailed': '自動起動の設定に失敗しました',
  'toast.taggingError': 'AIタグ付けでエラーが発生しました: {message}',
  'toast.taggingStopped.one': '{count}枚で中止しました',
  'toast.taggingStopped.other': '{count}枚で中止しました',
  'toast.tagged.one': '{count}枚にAIタグを付与しました',
  'toast.tagged.other': '{count}枚にAIタグを付与しました',
  'toast.aiTagsRemoved.one': 'AIタグ {count}件を削除しました',
  'toast.aiTagsRemoved.other': 'AIタグ {count}件を削除しました',
  'toast.modelDownloadFailed': 'AIモデルのダウンロードに失敗しました',
  'toast.modelDownloadCanceled': 'AIモデルのダウンロードを中止しました',
  'toast.loadImagesFailed': '画像の読み込みに失敗しました',
  'toast.loadTimelineFailed': 'タイムラインの読み込みに失敗しました',
  'toast.settingsSaveFailed': '設定の保存に失敗しました',

  // ── 共通アクション（追加分） ──
  'action.close': '閉じる',
  'action.cancel': 'キャンセル',
  'action.confirm': '確定',
  'action.change': '変更',
  'action.copy': 'コピー',
  'action.export': 'エクスポート',
  'action.clear': '解除',
  'action.stop': '中止',
  'action.showInFolder': 'エクスプローラーで表示',
  'state.working': '処理中...',
  'state.loading': '読み込み中...',

  // ── タグ関連 ──
  'tag.addHint': '追加 (Enter)',
  'tag.normalizePreview': '→ {tag} として追加されます',
  'tag.addTitle': 'タグを追加',
  'tag.namePlaceholder': 'タグ名',
  'tag.quickHint': 'Enter で追加 · Shift+Enter で連続追加 · Esc で閉じる',
  'tag.addFailed': 'タグの追加に失敗しました',
  'tag.sectionTitle': 'タグ',
  'tag.clickToFilter': 'クリックで絞り込み / 絞り込み中なら解除',
  'tag.rightClickToDelete': '（右クリックで削除）',
  'tag.deleteNamed': 'タグ「{tag}」を削除',
  'tag.addPlaceholder': 'タグを追加...',
  'tag.addChip': '+ タグ',
  'tag.kindAi': 'AIタグ',
  'tag.kindManual': '手動タグ',

  // ── ビューア ──
  'viewer.endHint': 'End は読み込み済みの最後へ移動します',
  'viewer.close': '閉じる（Esc）',
  'viewer.prev': '前へ（←）',
  'viewer.next': '次へ（→）',
  // コマ送りの読み出し（VideoPlayer のコマ表示）。
  // 「絵が変わらない」こと自体が測定結果なので、番号だけでなく、そのコマをどう読んでよいか
  // （専用の絵があるのか・流用なのか）まで出す。docs/ANIME-FRAMES.md 参照。
  // **数えるのは元の動画のコマ。** 抜けたコマも 1 コマとして数えるので、番号 ÷ fps が
  // そのまま秒になり、タイムシート・書き出しの番号とも一致する。表の行だけを数えると
  // 抜けたぶんだけ番号が詰まり、同じコマがビューアとタイムシートで別の番号になる。
  'viewer.frameIndex': 'コマ {cur} / {total}',
  'viewer.frameIndexFile': 'フレーム {cur} / {total}',
  // 「撮り逃し」で通す。**同じ 1 つの数を、画面ごとに別の名前で呼ばない**——
  // タイムシートは以前から「撮り逃し」で、詳細とビューアだけ「未取得」だった。
  // 「取得」はこのアプリで取得日時・使用量の取得にも使っていて意味が 3 つある。
  'viewer.frameNeedsReview': '撮り逃し',
  // この録画の状態（コマ番号を押すと開く一覧。frameReadout.ts の clipStatus）。
  // **意味の説明は出さない**——この録画のどこがダメか・大丈夫かだけ。混ぜると読めない。
  // 表から抜けている区間（ClipGap）。撮り逃し（流用）とは別物で、**コマ自体が表に無い**。
  // コマ送りするとその区間が飛ぶのに、出さないと画面からは気づけない。
  'viewer.statusLabelGap': '抜け',
  // 対応がずれているコマ（StoredFrame.misaligned）。表全体を捨てる代わりの印。
  // **流用より重い**——流用は「絵が無いので直前を出している」と分かっているが、
  // こちらは今出ている絵が何なのか分からない。
  'viewer.statusMisaligned': 'コマ {from} 以降の {count} コマで、絵と元の動画のコマの対応がずれています。',
  'viewer.statusMissingSevere': '元の動画の {total} コマのうち {count} コマ（{pct}%）が録画にありません。',
  'viewer.statusGap': '{places} か所で、合わせて {count} コマ抜けています（最初はコマ {from} の次）。',
  'viewer.statusGapUnknown': 'コマ数の分からない抜けが {places} か所あります（最初はコマ {from} の次）。',
  'viewer.statusReused': '{count} コマで絵が撮れず、直前の絵が出ています（最初はコマ {from}）。',
  'viewer.statusFileOnly': '元の動画のコマ表がないため、録画ファイルのフレーム単位で送っています。撮り逃しは判定できません。',
  'viewer.statusImported': '取り込んだ動画のフレーム単位で送っています。',
  'viewer.statusClean': '撮り逃し・抜け・ずれは見つかっていません。',
  // 抜け（コマ自体が無い）とずれ（絵が別のコマのもの）をまとめた注記。
  // **コマ単位で「数えられる」と請け合わない。** どちらも周りを巻き込むので、当てに
  // ならない場所だと示すだけにする（理由は説明で読める）。
  // クリップ全体の注記。**抜け・ずれは箇所を指さない**——ずれは崩れた位置から末尾まで
  // 続き、抜けは前後の関係が壊れるので、そのコマだけの問題ではない。1 つでもあれば
  // そのクリップのコマ送り自体が当てにならないので、番号ごと赤で通す。
  'viewer.frameUnreliable': '要注意',
  'viewer.frameNoPicture': '絵を特定できません',
  'viewer.frameUnguaranteed': '精度保証外',
  'viewer.statusUnguaranteed': '30fps を超える動画では、コマの精度を保証していません。抜けや撮り逃しの位置では、代わりに手前の絵を表示します。',
  'viewer.statusUnconfirmed': '絵と元の動画のコマの対応を確認できていません。',
  // 抜けが少ないクリップで、穴の直前のコマまで来たときだけ出る。**場所を指す注記。**
  // 壊れているのはこの境目だけで、残りの境目は無傷なので、クリップ全体は赤くしない。
  // **ビューアでは未取得と区別する。** 押した先で何が起きるかが違う——未取得は止まれて
  // 絵だけ流用、抜けは止まれず何コマも先へ進む。数えている最中はその差が要る。
  // 一方、詳細タイルは合計しか出せないので、そちらでは未取得と合算する。
  // 枚数に裏が取れていない抜け（ClipGap.measured が false）。**確定と同じ文言で出さない。**
  // 枚数は前後の時刻の差を、残っているコマの間隔で割って出した推定で、欠けたコマからは
  // 検算できない。1 枚違うと、そこから下のコマ番号が全部ずれる——しかも画面には出ない。
  // 旧版の拡張で撮ったクリップは全部こちらになる。
  'viewer.frameGapAfterEstimated': '推定 {count} コマ抜け',
  'viewer.frameGapUnknown': '抜け・コマ数未確認',
  'viewer.frameInGapEstimated': '推定の抜け・絵を特定できません',
  // 1 コマ分の静止した画は「絵」で通す（動いているもの全体は「映像」）。注記一覧と
  // タイムシートは元から「絵」で、ここだけ「映像」だった。
  'viewer.frameLoading': 'コマ表を読み込み中',
  'viewer.frameEstimated': 'コマ位置不明（{fps}fps 換算）',

  // コマ再生（自動でコマを送る）。速さは「1 コマを何秒見せるか」で持つ——画面で体験して
  // いるのがその値なので、コマ/秒 のような換算の要る単位にしない。
  // **「1コマ」まで入れて 1 つの単位にする。** 秒数だけだと、何の時間なのか（コマの表示時間
  // なのか、送る間隔なのか、尺なのか）がボタンからは読めない。
  'viewer.frameHold': '1コマ {sec}秒',
  // ポップアップの行。共通部分（1コマ）は見出し側にあるので、ここは数字だけにする。
  'viewer.frameHoldShort': '{sec}秒',
  'viewer.frameHoldGroup': '1コマの表示時間',
  'viewer.speedNormal': '等速',
  'viewer.speedNormalHint': 'そのままの速さで再生します。',
  'viewer.framePlayHint': '元の動画を 1 コマずつ、各コマを {sec} 秒間表示して再生します。',

  // ── タイムシート ──
  // 手打ちのタイムシート（docs/TIMESHEET.md）。撮り逃し 0 のクリップでしか出ないので、
  // 「なぜ出ないか」を説明する文言は持たない。
  'timesheet.title': 'タイムシート',
  'timesheet.toggle': 'タイムシートの表示を切り替える',
  'timesheet.count': '{marks} 枚 / {total} コマ',
  'timesheet.reused': '撮り逃し {frames} コマ',
  'timesheet.reusedHint': 'これらのコマは絵を撮れず、直前のコマの絵を出しています。コマ番号は正しいものの、そこで絵が切り替わっていても画面では分かりません。',
  'timesheet.loadFailed': 'タイムシートを読み込めませんでした。上書きしないよう、入力を止めています。',
  'timesheet.copy': 'コピー',
  'timesheet.copied': 'コピーしました',
  'timesheet.copyHint': 'タイムシートソフトに貼り付けられる形式でコピーします（{sec} 秒 {frames} コマ）',
  'shortcuts.viewerTimesheet': '動画番号を入力 / 確定して次のコマへ',
  'shortcuts.timesheetEnds': 'この動画の先頭 / 末尾のコマへ',
  'shortcuts.viewerTimesheetSymbols': '○ 中割り / ● 逆シート / × カラ（テンキーの / - * でも打てます）',
  'shortcuts.group.trim': 'トリミング',
  'shortcuts.frameStep': 'コマ送り',
  'shortcuts.trimInOut': '今の位置を開始 / 終了にする',
  'shortcuts.playPause': '再生 / 一時停止',

  // ── What's New ──
  'whatsNew.title': 'Shiori v{version} の変更点',
  'whatsNew.historyTitle': 'これまでの変更点',

  // ── グリッド / タイムライン ──
  'grid.noMatches': '該当する画像がありません',
  'grid.noMatchesHint': '検索語を短くするか、絞り込み条件を外すと見つかることがあります。',
  'grid.empty': 'まだ画像がありません',
  'grid.loadFailed': '一覧を読み込めませんでした',
  'thumb.loadFailed': '画像を読み込めません',
  'grid.loadFailedHint': '画像が消えたわけではありません。もう一度読み込んでください。繰り返す場合は Shiori を再起動してください。',
  'grid.reload': 'もう一度読み込む',
  'grid.untitled': 'タイトルなし',
  'timeline.displaying': '{shown} / {total} 件を表示',
  'timeline.loadOlder': 'さらに古い項目を読み込む',
  'timeline.loadNewer': 'さらに新しい項目を読み込む',
  'timeline.loadMore': 'さらに項目を読み込む',
  'timeline.loadingMore': '読み込み中...',

  // ── 並び替え ──
  'sort.newest': '新しい順',
  'sort.oldest': '古い順',
  'sort.random': 'ランダム',

  // ── 検索 ──
  'search.placeholder': 'タイトル・メモ・画像内の文字を検索',
  'search.focusHint': '/ で検索にフォーカス',
  'search.clear': '検索をクリア',
  'search.noSuggestions': '候補がありません',
  'search.recent': '最近の検索',
  'search.removeFromHistory': '履歴から削除',
  'search.dateHint': '日付で絞り込み — 例: 2026-01-01 / 2026-01 / 2026',
  'search.prefix.tag': 'タグで絞り込み',
  'search.prefix.from': '開始日を指定',
  'search.prefix.to': '終了日を指定',
  // 「サイト」で通す。検索の書き方が site: で、詳細パネルの欄名も案内文（対応サイト）も
  // サイト——ここだけ「サービス」だった。
  'search.prefix.site': 'サイトで絞り込み',
  'search.prefix.type': '種類で絞り込み',
  'search.type.image': '画像',
  'search.type.video': '動画',

  // ── サイドバー ──
  'sidebar.imageCount.one': '{count}枚',
  'sidebar.imageCount.other': '{count}枚',
  // 「保存済みの」まで入れるとサイドバー幅で 2 行に折り返し、空の状態の方が場所を取っていた。
  // ただし**何が無いのかは残す**（見出しが上にあっても、単に「まだありません」では読めない）。
  // 絞り込みを外すのは「解除」で通す（「検索をクリア」は入力欄を空にする操作なので別）。
  'sidebar.clearTagFilters': 'タグフィルタをすべて解除',
  'sidebar.aiTagSuffix': '（AIタグ）',
  'sidebar.tagDeleteHint': '（右クリック / Shift+F10 でタグ自体を削除）',
  'sidebar.collapseTags': '折りたたむ',
  'sidebar.showHiddenTags': '+{count}件（{min}枚未満）を表示',
  'sidebar.deleteTagEverywhere': 'タグ「{tag}」を全画像から削除',
  'sidebar.thumbnailSize': 'サムネイルサイズ',
  'sidebar.sizeSmall': '小',
  'sidebar.sizeMedium': '中',
  'sidebar.sizeLarge': '大',
  'sidebar.viewGrid': 'グリッド',
  'sidebar.viewTimeline': 'タイムライン',
  'sidebar.setupLink': '使い方',
  'sidebar.setupProgress': 'セットアップ {completed}/{total}',

  // ── ホットキー / クリップ設定 ──
  'hotkey.unsupportedCombo': 'このキーの組み合わせは使用できません',
  'hotkey.pressKeys': 'キーを押してください...',
  'hotkey.conflict': '競合しています',
  'clip.notifyOnFinish': '録画完了時に通知する',
  'clip.hotkeyLabel': '録画ホットキー',
  'clip.hotkeyTroubleshoot': '効かないときは、ほかのアプリ（NVIDIA App などの録画ソフト）が同じキーを使っているかもしれません。別のキーにしてください。',
  'replay.section': 'リプレイバッファ',
  'replay.enable': '直前の映像を遡って保存できるようにする',
  'replay.enableHint': '対応サイトで動画を再生すると裏で記録を始めます。一時停止中も時間は進み、最後の絵が無音で残ります。別タブに切り替えると記録が止まります。再生中に出たプレイヤーの操作ボタンも写ります。',
  'replay.secondsLabel': '遡る秒数',
  'replay.secondsOption': '{sec}秒',
  'replay.hotkeyLabel': 'リプレイ保存ホットキー',

  // ── 動画の編集（範囲の切り出し・音声） ──
  'video.saveStill': 'このコマを静止画として保存',
  'video.stillUnidentified': 'このコマの絵を特定できないため保存できません。別のコマを選んでください',
  'video.stillWait': '映像が切り替わってから、もう一度押してください',
  'video.stillSaved': '静止画を保存しました',
  'video.stillNoTime': '静止画を保存しました（元の再生位置は不明です）',
  'video.stillFailed': '静止画を保存できませんでした',
  'video.trim': '動画を編集',
  // ブラウザ側 , / . の読み取り表示。拡張は文言を持たないので settings で配る
  'video.stepBlocked': 'これ以上進めません',
  'video.stepDropped': '入力が速すぎたため、{count}回分を省略しました',
  // 録画ボタンを押してから記録が始まるまで、配信ページの中央に出る表示。
  // これも拡張は持たず settings ではなく clip-arming に添えて配る（設定が届く前でも出せる）。
  'video.clipArming': '録画の準備中',
  'trim.selection': '選択範囲：{seconds} 秒',
  'trim.seekHint': 'クリックした位置へ移動',
  'trim.setIn': '開始にする',
  'trim.setOut': '終了にする',
  'trim.analyzing': 'フレーム解析中...',
  'trim.analyzeFailed': 'フレームを解析できませんでした（コマ位置の精度が下がります）',
  'trim.shortcutHint': ', / . コマ送り · I / O 範囲設定 · Space 再生 / 一時停止 · M ミュート',
  'trim.workingPercent': '保存中... {percent}%',
  'trim.finishing': '仕上げています...',
  'trim.tooShort': '切り出す長さが足りません（{seconds} 秒以上必要です）',
  // main が返す符丁を訳す。以前はそのまま出していた（画面に「エラー：invalid_out」と出ていた）。
  'trim.errNotFound': 'この動画が見つかりませんでした。',
  'trim.errRange': '切り出す範囲が正しくありません。',
  'trim.errBusy': 'この動画は、いま別の編集を保存中です。',
  'trim.errPath': '元の動画ファイルを開けませんでした。',
  'trim.error': 'エラー：{message}',
  'trim.working': '保存中...',
  'trim.save': '新しいクリップとして保存',
  'trim.audioOnTitle': '音声を入れて保存します。押すと外します。',
  'trim.audioOffTitle': '音声を外して保存します。押すと戻します。',
  'trim.discardTitle': '編集を中止',
  'trim.discardMessage': '変更は保存されません。閉じますか？',

  // ── 詳細パネル ──
  'detail.titleHint': 'クリックで展開 / ダブルクリックまたは F2 で編集',
  'detail.titleSaveFailed': 'タイトルを保存できませんでした',
  'detail.titleRetry': '再試行',
  'detail.editTitle': 'タイトルを編集',
  // 元の動画の中での位置。隣の「長さ」と対にして読ませる。
  // **「動画時刻」では何の時刻か読めなかった**——「動画」はライブラリのファイルを
  // 指す言葉なので、このファイルの時刻に読めてしまう。「元の」だけで足りる。
  //
  // **4 文字に収める。**隣と横並びの 2 列で、パネル幅は 300px 固定。
  // 値は映画なら 1:23:45 まで伸びるので、ラベルを伸ばすと行が 2 行になって隣とずれる。
  // **何の位置かを書く。** 「位置」だけでも「時刻」だけでも、何に属する時間なのかが
  // 読めなかった（「元の位置」も同じ。何が「元」なのか書いていない）。
  // この行は動画と画像の両方で出るので、どちらでも通る語であること。
  'detail.timecode': '再生位置',
  // 「再生位置」と同じ 4 文字。**文字数を揃えると、値との隙間が構造的に揃う**
  // （値は右端に揃えているので、ラベルが短い側だけ間延びする）。
  'detail.duration': '動画時間',
  'detail.fps': 'FPS',
  'detail.resolution': '解像度',
  // コマ送りの注記と同じ括り。抜け（コマ自体が無い）もずれ（絵が別のコマ）も、
  // そのコマだけの問題ではなくクリップ全体の話なので**枚数を出さない**。
  'detail.unreliable': '要注意',
  'detail.uncapturedFrames': '撮り逃し {count}コマ',
  'detail.memo': 'メモ',
  'detail.memoUnsaved': '未保存',
  'detail.memoSaving': '保存中...',
  'detail.memoSaved': '保存済み',
  'detail.memoSaveFailed': '保存失敗',
  'detail.memoPlaceholder': 'メモを入力...',
  'detail.site': 'サイト',
  'detail.capturedAt': '取得日時',
  'detail.emptyTitle': '画像を選択',
  'detail.emptyHint1': 'クリックで選択・ダブルクリックで拡大',
  'detail.emptyHint2': 'タグをクリックで絞り込み',
  'detail.emptyHint3': 'T キーで選択中の画像にタグを追加',
  'detail.selectedCount.one': '{count}枚選択中',
  'detail.selectedCount.other': '{count}枚選択中',
  'detail.bulkTags': 'タグ（一括編集）',
  'detail.partialTagHint': '・一部の画像のみ（クリックですべてに追加）',
  'detail.bulkTagPlaceholder': 'タグを追加（選択中すべてに）...',
  'detail.imageCount.one': '{count}枚',
  'detail.imageCount.other': '{count}枚',

  // ── トースト（App） ──
  'toast.importTruncatedSuffix': '（{max}件の上限を超えたため一部は取り込まれていません）',
  'toast.importFailedSuffix': '（{count}件は取り込めませんでした）',
  'toast.imported.one': '{count}枚を取り込みました',
  'toast.imported.other': '{count}枚を取り込みました',
  'toast.importAllFailed': '取り込めませんでした（{count}枚）',
  'toast.dragFailed': 'ドラッグできませんでした。元のファイルが開けるか確認してください。',
  'toast.dragTruncated': '{requested}枚中{copied}枚のみドラッグしました（上限のため一部は対象外です）',
  'toast.tagAdded.one': 'タグ「{tag}」を追加しました',
  'toast.tagAdded.other': '{count}枚にタグ「{tag}」を追加しました',

  // ── 実行中タスクのバナー（App） ──
  'task.modelDownloading': 'AIモデルをダウンロード中',
  'task.retagging': '既存画像にAIタグ付け中',
  // 隣が「ライブラリをエクスポート中」なので、対になる言い方にする。
  // ここだけ「読み込み中」で、同じ操作に 3 つ目の名前が付いていた。
  'task.libraryImporting': 'ライブラリをインポート中',
  'task.libraryExporting': 'ライブラリをエクスポート中',
  'task.exporting': 'エクスポート中',

  // ── ドロップ / 更新バナー / オンボーディング ──
  'drop.overlay': 'ドロップして取り込み',
  'update.ready': 'v{version} の準備ができました',
  'update.restart': '再起動して更新',
  'update.later': '今は更新しない',
  'onboarding.openExtensionFolder': '拡張機能フォルダを開く',
  'onboarding.dropHint': 'または、フォルダや画像をここにドロップして取り込めます',
  'onboarding.lead': '最初のキャプチャまで、ブラウザの準備を3ステップで案内します。',
  'onboarding.startSetup': 'セットアップを始める',

  // ── セットアップガイド ──
  'setup.title': 'Shiori のセットアップ',
  'setup.progress': '{completed} / {total} 完了',
  'setup.intro': 'ストアからインストールする必要はありません。付属の拡張機能をブラウザに一度読み込めば使えます。',
  'setup.browserTitle': 'ブラウザの映像設定を変更する',
  'setup.browserBody': 'ハードウェアアクセラレーションをオフにして、ブラウザを再起動します。有効なままだと映像部分が黒く保存されます。',
  'setup.browserDetail': 'Chrome: 設定 → システム\nEdge: 設定 → システムとパフォーマンス\n「ハードウェア アクセラレーションが使用可能な場合は使用する」をオフ',
  'setup.browserConfirm': 'オフにしてブラウザを再起動しました',
  'setup.extensionTitle': '付属の拡張機能を読み込む',
  'setup.extensionBody': '下のボタンでフォルダを開き、ブラウザの拡張機能ページで読み込みます。',
  'setup.extensionDetail': '1. Chrome で chrome://extensions を開く（Edge は edge://extensions）\n2. 「デベロッパーモード」をオン\n3. 「パッケージ化されていない拡張機能を読み込む」で、開いたフォルダを選ぶ\n4. 対応サイトの動画ページを開く',
  'setup.receiving': '拡張機能と接続中',
  'setup.detectedBefore': '接続確認済み',
  'setup.waiting': '拡張機能との接続待ち',
  'setup.captureTitle': '最初の場面を保存する',
  'setup.captureBody': '対応サイトで動画を再生し、残したい場面でキャプチャします。成功するとここも自動で完了します。',
  'setup.captureDetail': 'キャプチャキー: {hotkey}',
  'setup.captureDone': '最初のキャプチャを保存済み',
  'setup.captureWaiting': 'キャプチャ待ち',
  'setup.finish': '完了',
  'setup.closeForNow': '今は閉じる',
  'tour.start': '実際の画面で使い方を試す',
  'tour.startHint': '既存の画像を使います。内容は変更しません。',
  'tour.needsItem': '最初のキャプチャまたは取り込み後に試せます。',
  'tour.progress': '実操作ガイド {current} / {total}',
  'tour.selectTitle': '画像を1枚クリックしてください',
  'tour.selectBody': 'クリックで選択すると、右側の詳細パネルに作品情報やタグ、メモが表示されます。',
  'tour.openTitle': '選んだ画像をダブルクリックしてください',
  'tour.openBody': 'ビューアが開き、矢印キーで前後の画像へ移動できます。',
  'tour.viewerTitle': 'ビューアを閉じて一覧へ戻ります',
  'tour.viewerBody': '右上の × をクリックしてください。Esc キーでも閉じられます。',
  'tour.viewerWaiting': '× または Esc で続行',
  'tour.memoTitle': '右側のメモ欄をクリックしてください',
  'tour.memoBody': 'ここに調べたことを残せます。今回は入力せず、クリックするだけで次へ進みます。',
  'tour.timelineTitle': 'サイドバー下部のタイムライン表示をクリックしてください',
  'tour.timelineBody': '画像が作品ごとの時系列にまとまり、流れを追いやすくなります。',
  'tour.searchTitle': '画面上部の検索欄をクリックしてください',
  'tour.searchBody': 'タイトル・メモ・画像内の文字を検索できます。tag:、site:、type:、日付でも絞り込めます。',
  'tour.exit': 'ガイドを終了',
  'tour.skipStep': 'この操作を飛ばす',
  'tour.completed': '実操作ガイドが完了しました',
  'tour.offer': '最初のキャプチャができました。ライブラリの使い方も試しますか？',
  'tour.offerAction': '試してみる',

  // ── 設定モーダル ──
  'settings.tab.general': '基本',
  'settings.tab.capture': 'キャプチャ',
  'settings.tab.tag': 'タグ',
  'settings.tab.data': 'データ',
  'settings.tab.about': '情報',
  'settings.appearance': '外観',
  'settings.theme': 'テーマ',
  'settings.theme.system': 'システム',
  'settings.theme.dark': 'ダーク',
  'settings.theme.light': 'ライト',
  'settings.language': '言語',
  'settings.behavior': '動作',
  'settings.saving': '保存',
  'settings.library': 'ライブラリ',
  'settings.startOnLogin': 'ログイン時に自動で起動する',
  'settings.lowMemoryMode': 'ウィンドウを閉じたらメモリを解放する',
  'settings.lowMemoryModeHint': 'オンにすると、ウィンドウを開き直すときに少し時間がかかることがあります。',
  'settings.extension': '拡張機能',
  'settings.extReloadNeeded': '再読み込みが必要',
  'settings.extConnected': '受信中',
  'settings.extDisconnected': '未受信',
  'settings.extReloadHint': 'ブラウザの拡張機能ページで再読み込みすると最新版が反映されます。',
  'settings.extStatusHint': '対応サイトの動画ページから Shiori に情報が届いているかを表示します。',
  'settings.extPort': '接続ポート: {port}',
  'settings.extPortBlocked': 'ポートを確保できません',
  // 拡張の入れ直しでもページの再読み込みでも直らない状態。原因がアプリの外（OS のポート予約）に
  // あることと、実際に効く手（PC の再起動）を先に伝える。
  'settings.extPortBlockedHint': 'ブラウザ拡張と通信するポートが空いていません。PC を再起動すると直ることがあります（拡張の入れ直しやページの再読み込みでは直りません）。',
  'settings.hotkey': 'ホットキー',
  'settings.captureHotkey': 'キャプチャホットキー',
  'settings.notifications': '通知',
  'settings.notifyOnCapture': 'キャプチャ完了時に通知する',
  'settings.autoTagging': '自動タグ付け (WD Tagger)',
  'settings.autoTaggingHint': 'キャプチャするとAIがタグを付けます。',
  'settings.autoTaggingDownloadHint': '初回だけモデル（約360MB）のダウンロードが必要です。',
  'settings.taggerReady': '準備完了',
  'settings.deleteModel': 'モデルを削除',
  'settings.retag': '既存画像のタグ付け',
  'settings.model': 'モデル',
  'settings.retagHint': 'AIタグが付いていない既存画像をまとめて処理します。',
  'settings.retagButton': '既存画像にタグ付け...',
  'settings.downloadModel': 'モデルをダウンロード',
  'settings.showAiTags': 'AIタグもサイドバーに表示する',
  'settings.showAiTagsHint': '手動で付けたタグは、AIタグより上に表示されます。',
  'settings.storage': '保存場所',
  'settings.changeCapturesFolder': '変更...',
  'settings.chooseCapturesFolder': '保存先のフォルダを選択',
  'settings.captureRootChanged': '保存先を変更しました（{count} 件を移動）。',
  'settings.captureRootMissingSuffix': '{count} 件は元のファイルが見つからなかったため、移していません。',
  'settings.captureMoving': '移動中... {current} / {total}',
  'settings.captureMoveFailed': '移動できなかったため、何も変更していません。移動先の空き容量とドライブの接続を確認してください。',
  'settings.captureMoveConflict': '移動先に同じ名前のファイルがあるため、何も移していません（{path}）。そのファイルを別の場所へ移すか、空のフォルダを選んでください。',
  // 選べない場所（ドライブ直下・Shiori の設定が入っているフォルダの上位）。理由まで出す
  // ——「変更できません」だけだと、壊れているのか選び方が悪いのか分からない。
  'settings.captureRootInvalid': 'この場所はキャプチャと録画の保存場所にできません。ドライブの直下や、Shiori のデータが入っているフォルダ、Shiori のインストール先は選べません。',
  'settings.captureRootUnwritable': 'この場所に書き込めませんでした。別のフォルダを選ぶか、ドライブがつながっているか確認してください。',
  'settings.storageHint': 'キャプチャと録画の保存先です。変更すると、これまでの分も移します（移す前に件数と容量を確認します）。',
  'settings.usage': '使用量',
  'settings.usageCalculating': '計算中...',
  'settings.usageFailed': '使用量を取得できませんでした',
  'settings.usageCounts': '画像 {images}枚 ／ 動画 {videos}本',
  'settings.usageCaptures': 'キャプチャ（原本）',
  'settings.usageThumbnails': 'サムネイル（消しても再生成されます）',
  'settings.usageDatabase': 'データベース',
  'settings.usageModel': 'AIモデル',
  'settings.usageModelAbsent': '未取得',
  'settings.videoExport': '動画の書き出し',
  'settings.captureResize': '保存解像度の上限',
  'settings.resizeStill': '静止画',
  'settings.resizeVideo': '録画・リプレイ',
  'settings.captureResize.source': '自動',
  'settings.videoResize.fhd': '1080pまで（推奨）',
  'settings.videoResize.warning': '高解像度の映像では、PCの性能によって録画が追いつかず、コマが欠けることがあります。',
  'settings.captureResize.fhd': '1080pまで',
  'settings.captureResize.hd': '720pまで',
  'settings.captureResizeHint': '「自動」は配信元の解像度まで保存します。どの設定でも、配信元や画面上の映像より大きくはしません。',
  'settings.videoExportFormat': '書き出し形式',
  'settings.videoExportFormat.original': '元の形式',
  'settings.videoExportFormat.h264': 'すべて mp4',
  'settings.videoExportFormatHint': '元の形式は録画ファイル（mp4 / webm）を変換せず書き出します。すべて mp4 は、webm の動画だけを H.264（mp4）に変換して揃えます。',
  'settings.exportHint': 'キャプチャと取り込んだ素材を、タグ・メモ・タイムシートと一緒にフォルダへ保存します。',
  'settings.stoppedCount.one': '{count}枚で中止しました',
  'settings.stoppedCount.other': '{count}枚で中止しました',
  'settings.exportFailed': 'エクスポートが完了しませんでした。書き出し先はバックアップとして使えません。原本の保存先が接続されているか、空き容量があるか確認してください。',
  'settings.exporting': 'エクスポート中...',
  'settings.exportLibrary': 'ライブラリをエクスポート...',
  'settings.import': 'インポート',
  'settings.importHint': 'エクスポートしたフォルダを読み込んで、ライブラリに追加します。同じフォルダを2回読み込むと重複します。',
  'settings.importErrorSuffix': '（エラー{count}件）',
  'settings.importedCount.one': '{count}枚をインポートしました',
  'settings.importedCount.other': '{count}枚をインポートしました',
  'settings.importFailed': 'インポートに失敗しました',
  'settings.importing': 'インポート中...',
  'settings.importLibrary': 'ライブラリをインポート...',
  'settings.thumbRepair': 'サムネイルの修復',
  'settings.thumbRepairHint': '一覧にサムネイルが出ない画像があるときに使います。枚数が多いと時間がかかります。',
  'settings.repairFailSuffix': '（{count}枚は失敗）',
  'settings.repairedCount.one': '{count}枚のサムネイルを再生成しました',
  'settings.repairedCount.other': '{count}枚のサムネイルを再生成しました',
  'settings.repairNoIssues': '問題は見つかりませんでした',
  'settings.repairFailed': '修復に失敗しました',
  'settings.repairing': '検査中...',
  'settings.repairButton': 'サムネイルを修復...',
  'settings.version': 'バージョン',
  'settings.credits': 'クレジット',
  'settings.creditIcons': 'アイコン: ',
  'settings.creditTagger': '自動タグ付け: ',
  'settings.creditVideo': '動画処理: ',
  'settings.creditsHint': '各ライセンスの詳細は配布物に同梱の NOTICE.md を参照してください。',

  // ── Web デモ版（GitHub Pages）専用 ────────────────────────────
  // デスクトップ本体には存在しない画面なので、他の領域からは参照されない。
  'demo.welcome': 'Web デモ版です。表示・検索・タグ編集は実際に動きますが、キャプチャや録画などデスクトップ機能は使えません。編集内容はリロードで消えます。',
  'demo.unavailable': 'デモ版では利用できません（デスクトップアプリの機能です）',
  // 素材を 1 件も置いていないときの第一画面。デスクトップ版の初回案内（拡張機能フォルダを
  // 開く → 対応サイトで動画を開く → ホットキー）はデモでは全部空振りするので差し替える。
  'demo.emptyTitle': 'このデモには、まだ画像がありません',
  'demo.emptyHint': 'Shiori は、配信中のアニメを研究用途で記録するデスクトップアプリです。このデモでは実際の画面をブラウザで操作でき、表示・検索・タグ編集を試せます。配信画面のキャプチャはデモに掲載できないため、現在ライブラリは空です。',
  'demo.emptyRepo': 'GitHub でプロジェクトを見る',
} as const
