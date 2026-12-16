import type { ja } from './ja'

// English message catalogue. Keys are defined by ja.ts; the Record type below makes a
// missing or misspelled key a compile error, so `npm run typecheck` is the guard against
// half-translated builds.
//
// Writing rules — follow these instead of translating the Japanese literally:
//   * Sentence case for every label and button ("Export selected", never "Export Selected").
//   * Buttons are verb phrases; labels, toggles and headings are noun phrases.
//   * Errors state what happened, then what the user should do about it.
//   * Address the user as "you"; call the app "Shiori", never "the application".
//   * Prefer plain words over jargon: "folder" not "directory", "delete" not "remove".
//
// Fixed terminology (do not vary within the UI):
//   キャプチャ → capture        録画       → recording    取り込み → import
//   書き出し   → export         タグ付け   → tagging      スマートフォルダ → smart folder
//   サムネイル → thumbnail      元の位置   → source       作品タイトル → title
//   撮り逃し   → missed         元の動画   → the original video
//   「クリップ」は使わない（自分で録ったもの＝recording、ファイル一般＝video）。
//   ラベルは uppercase で表示されるため、同じ意味でも英語の方が横幅を食う。
//   詳細パネルの 2 列（source / length）は特に狭いので、長い語を置かないこと。
//   ブラウザ拡張 → browser extension (not "Chrome extension" — Firefox is supported too)
export const en: Record<keyof typeof ja, string> = {
  // ── Tray / native menus ──────────────────────────────────────
  'menu.open': 'Open',
  'menu.settings': 'Settings',
  'menu.quit': 'Quit',
  'tray.recording': 'Shiori — Recording',

  // ── Native dialogs ───────────────────────────────────────────
  'dialog.updateBusy.title': 'Confirm update',
  'dialog.updateBusy.message': 'Still running: {tasks}',
  'dialog.updateBusy.detail': 'Updating restarts Shiori and cancels anything in progress.',
  'dialog.updateBusy.proceed': 'Stop and update',
  'dialog.updateBusy.cancel': 'Cancel',
  'dialog.quitBusy.title': 'Confirm quit',
  'dialog.quitBusy.detail': 'Quitting cancels anything in progress.',
  'dialog.quitBusy.proceed': 'Stop and quit',
  'dialog.exportFolder': 'Choose a folder to export to',
  'dialog.moveCaptures.title': 'Change save location',
  'dialog.moveCaptures.message': 'Move {count} files ({size}) to {dest}?',
  'dialog.moveCaptures.detail':
    'This copies the files, so it can take several minutes. The destination needs twice the space while it runs.\n\n' +
    'If you stop it or it fails, the save location and your records stay as they were.',
  'dialog.moveCaptures.proceed': 'Move',
  'dialog.exportMissing.message': '{missing} of the selected images can’t be exported because their original files are missing. Export the other {rest}?',
  'dialog.exportMissing.proceed': 'Export',
  'dialog.importFolder': 'Choose a folder to import',
  'dialog.importLibrary.title': 'Import library',
  'dialog.importLibrary.message': 'Choose how to import.',
  'dialog.importLibrary.restore': 'Restore as my library',
  'dialog.importLibrary.restoreHint': 'Restores everything exactly as it was when exported.\nUse this when moving to a new PC.',
  'dialog.importLibrary.receive': 'Add as received items',
  'dialog.importLibrary.receiveHint': 'Adds everything as imported items, dated today.\nUse this for folders someone else gave you.',
  'list.separator': ', ',

  // ── Running task labels (shown in update/quit dialogs) ───────
  'busy.recording': 'Recording',
  'busy.import': 'Import',
  'busy.libraryImport': 'Library import',
  'busy.export': 'Export',
  'busy.retag': 'AI tagging',
  'busy.modelDownload': 'AI model download',
  'busy.thumbRepair': 'Thumbnail repair',
  'busy.captureMove': 'Moving captures',
  'busy.trim': 'Video editing',

  // ── Fatal startup errors ─────────────────────────────────────
  'error.dbOpen':
    'Shiori could not start because its database could not be opened.\n\n' +
    'Check that no other program is locking the file, or restart your PC and try again.',
  'error.dbVersionTooNew':
    'This database was updated by a newer version of Shiori and cannot be opened by this version.\n\n' +
    'Shiori stopped without changing your data. Install the latest version, then try again.\n\n' +
    'Database schema: {stored} / supported schema: {supported}',
  'error.dbMigrationBackupFailed':
    'Shiori could not back up your database before updating its structure, so it stopped without changing your data.\n\n' +
    'Check free disk space and your antivirus software, then try again.\n\n' +
    '{path}',
  'error.startupFailed':
    'Shiori could not open because its startup stopped partway.\n\n' +
    'Restart your PC and try again.\n\n' +
    'Cause: {detail}',
  'error.startupPartial':
    'Shiori did not finish starting up.\n\n' +
    'The window is open, but some parts such as the capture hotkey or the browser link may\n' +
    'not work. Please restart Shiori.\n\n' +
    'Cause: {detail}',
  'notice.settingsCorrupt': 'Your settings file was damaged, so Shiori started with default settings.',
  'notice.settingsUnreadable':
    'Shiori could not read your settings file, so it started with default settings.\n' +
    'To protect the original file, settings changed during this session will not be saved. Restart Shiori.',
  'dialog.dbRestore.title': 'Restore the database',
  'dialog.dbRestore.message': 'Your database is damaged',
  'dialog.dbRestore.detail':
    'Shiori can restore the backup taken on {date}, then start itself again.\n\n' +
    'Tags, memos and timesheet entries added after that will be lost. The damaged file is kept\n' +
    'in the backups folder, so it can still be examined later.\n\n' +
    'Your images and videos are separate files and are not affected either way.',
  'dialog.dbRestore.restore': 'Restore backup',
  'dialog.dbRestore.quit': 'Quit',
  'error.dbCorruptNoBackup':
    'Your database is damaged and there is no backup to restore.\n\n' +
    'Your images and videos are separate files and are still there. Tags, memos and timesheet\n' +
    'entries will be lost. Move the file below somewhere safe, then start Shiori again.\n\n' +
    '{path}',
  'error.dbRestoreFailed':
    'Shiori could not restore the database from a backup.\n\n' +
    'Check free disk space and your antivirus software, then start Shiori again.\n\n' +
    '{detail}',
  'notice.dbRestored':
    'Your database was damaged, so Shiori restored the backup from {date}. Anything added after that is not included.',
  'notice.dbBackupFailed':
    'Shiori could not back up your database before changing its structure, so it cannot be rolled back. Check your free disk space.',
  'notice.settingsPersistFailed':
    'Shiori could not write your settings to disk. This change will be lost when you quit. Check your antivirus software and free disk space.',
  'notice.portInUse':
    'Shiori cannot connect to the browser extension. Ports {ports} are all taken by other apps or reserved by Windows. Restarting your PC often clears this.',
  'notice.updated': 'Shiori updated to v{version}',
  'notice.extensionUpdated':
    'The browser extension was updated from {from} to {to}. It keeps running the old version until you reload it on your browser’s extensions page.',

  // ── Capture ──────────────────────────────────────────────────
  'notice.captureTargetNotFound':
    'Nothing to capture. Open a video page on a supported site and check that the browser extension is enabled.',
  'notice.captureCovered': 'Not captured because another window is covering the video',
  'notice.captureBlackScreen':
    'The captured frame came out black. Turn off hardware acceleration in your browser settings.',
  'notice.captureSaveFailed': 'Could not save the capture',
  'notice.tagsNotSaved': 'Could not save the tags. The capture itself was saved.',
  'notice.captureSaved': 'Capture saved',
  'error.captureFailed': 'Capture failed. Please try again.',
  'error.captureRootUnavailable': 'Shiori cannot reach the folder it saves to. Check that the drive is connected, or choose another folder in Settings > Data.',
  'error.hotkeyRegisterFailed':
    'Could not register the {hotkey} hotkey. Another app may already be using it.',
  'error.clipHotkeyRegisterFailed':
    'Could not register the {hotkey} recording hotkey. Another app may already be using it.',

  // ── Recording / clips ────────────────────────────────────────
  'notice.recordingNoAudio': 'Recording without audio — the audio device could not be started.',
  'notice.videoRegionNotFound': 'Could not find the video area. Reload the page and try again.',
  'notice.recordingEmpty': 'The recording was empty. Very short recordings are not saved.',
  'notice.screenCapturePermission':
    'Shiori does not have screen recording permission. Turn off hardware acceleration in Chrome and try again.',
  'notice.recordingError': 'Recording error: {message}',
  'notice.recordingDataInvalid': 'The recording was damaged, so it could not be saved.',
  'notice.clipSaveFailed': 'Could not save the recording',
  'notice.clipSaved': 'Recording saved ({duration}{notes})',
  'notice.clipSavedWithMissed': 'Recording saved ({duration}{notes}, missed frames: {count})',
  'notice.clipSavedChecking': 'Recording saved ({duration}{notes}, missed frames: checking)',
  'notice.clipSavedNoMissed': 'Recording saved ({duration}{notes}, missed frames: none)',
  'notice.clipNoteStartGap': ', possible gap at the start',
  'notice.clipNoteArming': ', the preparation message may appear at the start',
  'notice.videoNotDetected':
    'No video found. Open a video page on a supported site and check that the browser extension is enabled.',
  'notice.recorderPrepareFailed': 'Could not start the recorder. Please try again.',
  'notice.recordingSourceNotFound': 'No recording source found',
  'notice.recordingDisplayUncertain':
    'Could not tell which display to record. Another monitor may have been captured.',
  'notice.recordingTimeout': 'Recording timed out. Please try again.',

  // ── Library export / import ──────────────────────────────────
  'error.metadataTooLarge': 'metadata.jsonl is too large ({mb} MB limit)',
  'error.metadataMissing': 'metadata.jsonl not found',

  // ── Shortcut list (sidebar flyout) ──────────────
  'shortcuts.heading': 'Shortcuts',
  'shortcuts.hint': 'You can change these in Settings → Capture',
  'help.whatsNew': 'See what’s new',
  'help.feedback': 'Report a bug or idea',
  'help.feedbackHint': 'Opens the report form in your browser. Nothing is sent from the app.',
  'shortcuts.group.capture': 'Capture (while a video plays in the browser)',
  'shortcuts.captureStill': 'Capture a still',
  'shortcuts.captureClip': 'Record a clip (press again to stop)',
  'shortcuts.group.global': 'Global',
  'shortcuts.group.viewer': 'Viewer',
  'shortcuts.group.timesheet': 'Timesheet',
  'shortcuts.keys.doubleClick': 'Double-click',
  'shortcuts.focusSearch': 'Focus the search box',
  'shortcuts.quickTag': 'Quick-tag the focused image',
  'shortcuts.openSettings': 'Open settings',
  'shortcuts.copySelected': 'Copy the selected images',
  'shortcuts.pasteFromClipboard': 'Import an image from the clipboard',
  'shortcuts.deleteSelected': 'Delete the selected images',
  'shortcuts.undoGrid': 'Undo (a delete or a selection change)',
  'shortcuts.redo': 'Redo',
  'shortcuts.prevNext': 'Previous / next image',
  'shortcuts.toggleMute': 'Mute / unmute',
  'shortcuts.viewerVolume': 'Volume up / down by {percent}%',
  'shortcuts.toggleZoom': 'Toggle zoom (images)',
  'shortcuts.zoomInOutReset': 'Zoom in / out / reset',
  'shortcuts.toggleDetails': 'Show or hide the details panel',
  'shortcuts.deleteCurrent': 'Delete the current image',
  'shortcuts.undoRedo': 'Undo / redo',

  // ── Shared actions ──────────────────────
  'action.delete': 'Delete',
  'action.undo': 'Undo',

  // ── Confirmation dialogs ─────────────────
  'confirm.deleteTag.title': 'Delete tag',
  'confirm.deleteTag.message.one': 'Remove the tag “{tag}” from {count} image? This cannot be undone.',
  'confirm.deleteTag.message.other': 'Remove the tag “{tag}” from all {count} images? This cannot be undone.',
  'confirm.deleteModel.title': 'Delete AI tagging model',
  'confirm.deleteModel.message': 'Using it again means downloading the roughly 360 MB model a second time. Every AI tag added so far will also be removed from your whole library — manual tags are kept. This cannot be undone.',
  'confirm.bulkDelete.title': 'Delete images',
  'confirm.bulkDelete.message': 'Delete {count} items? You can undo with Ctrl+Z within {seconds} seconds.',

  // ── Toasts ────────────────────────────
  'toast.captureRegisterFailed': 'Could not add the capture to your library. Restart Shiori and try again.',
  'toast.captureAddFailed': 'Could not add the capture to the grid',
  'toast.tagRemovedFromAll.one': 'Removed the tag “{tag}” from {count} image',
  'toast.tagRemovedFromAll.other': 'Removed the tag “{tag}” from {count} images',
  'toast.tagRemoveFailed': 'Could not delete the tag',
  'toast.pastedFromClipboard': 'Imported from the clipboard',
  'toast.clipboardEmpty': 'No image on the clipboard',
  'toast.pasteFailed': 'Could not import from the clipboard',
  'toast.videoCopyUnsupported': 'Videos cannot be copied to the clipboard',
  'toast.copiedToClipboard': 'Copied to the clipboard',
  'toast.copyFailed': 'Could not copy the image',
  'toast.deleting.one': 'Deleting {count} image…',
  'toast.deleting.other': 'Deleting {count} images…',
  'toast.deleted.one': 'Image deleted (Ctrl+Z also undoes this)',
  'toast.deleted.other': 'Deleted {count} images (Ctrl+Z also undoes this)',
  'toast.deletedPartial': 'Deleted {deleted}. Could not delete {failed}.',
  'toast.deleteFailed': 'Could not delete the images. Check whether the files are still available.',
  'toast.deleteUndone': 'Delete undone',
  'toast.selectAllTruncated': 'Only {shown} of {total} could be selected because of the display limit',
  'toast.exportBusy': 'Wait for the other export to finish, then try again',
  'toast.exportNothingSelected': 'Select images to export first',
  'toast.exportStopped.one': 'Export stopped after {count} image',
  'toast.exportStopped.other': 'Export stopped after {count} images',
  'toast.exported.one': 'Exported {count} image',
  'toast.exported.other': 'Exported {count} images',
  'toast.exportTruncatedSuffix': ' (some were left out because of the limit)',
  'toast.exportAllMissing': 'None of the selected images can be exported because their original files are missing',
  'toast.exportWriteFailed': 'Nothing was exported because the files could not be saved to the destination',
  'toast.exportNotConvertedSuffix': ' ({count} of them could not be converted to H.264 and were written as recorded)',
  'toast.exportFailed': 'Export failed. Check the destination folder and the files.',
  'toast.startupToggleFailed': 'Could not change the start-on-login setting',
  'toast.taggingError': 'AI tagging failed: {message}',
  'toast.taggingStopped.one': 'Stopped after {count} image',
  'toast.taggingStopped.other': 'Stopped after {count} images',
  'toast.tagged.one': 'Added AI tags to {count} image',
  'toast.tagged.other': 'Added AI tags to {count} images',
  'toast.aiTagsRemoved.one': 'Removed {count} AI tag',
  'toast.aiTagsRemoved.other': 'Removed {count} AI tags',
  'toast.modelDownloadFailed': 'Could not download the AI model',
  'toast.modelDownloadCanceled': 'AI model download canceled',
  'toast.loadImagesFailed': 'Could not load your images',
  'toast.loadTimelineFailed': 'Could not load the timeline',
  'toast.settingsSaveFailed': 'Could not save your settings',

  // ── Shared actions (added) ──
  'action.close': 'Close',
  'action.cancel': 'Cancel',
  'action.confirm': 'Set',
  'action.change': 'Change',
  'action.copy': 'Copy',
  'action.export': 'Export',
  'action.clear': 'Clear',
  'action.stop': 'Stop',
  'action.showInFolder': 'Show in Explorer',
  'state.working': 'Working…',
  'state.loading': 'Loading…',

  // ── Tags ──
  'tag.addHint': 'Add (Enter)',
  'tag.normalizePreview': 'Adds as “{tag}”',
  'tag.addTitle': 'Add tag',
  'tag.namePlaceholder': 'Tag name',
  'tag.quickHint': 'Enter to add · Shift+Enter to keep adding · Esc to close',
  'tag.addFailed': 'Could not add the tag',
  'tag.sectionTitle': 'Tags',
  'tag.clickToFilter': 'Click to filter, click again to clear',
  'tag.rightClickToDelete': ' (right-click to delete)',
  'tag.deleteNamed': 'Delete the tag “{tag}”',
  'tag.addPlaceholder': 'Add a tag…',
  'tag.addChip': '+ Tag',
  'tag.kindAi': 'AI tag',
  'tag.kindManual': 'Manual tag',

  // ── Viewer ──
  'viewer.endHint': 'End jumps to the last loaded image',
  'viewer.close': 'Close (Esc)',
  'viewer.prev': 'Previous (←)',
  'viewer.next': 'Next (→)',
  'viewer.frameIndex': 'Frame {cur} / {total}',
  'viewer.frameIndexFile': 'File frame {cur} / {total}',
  'viewer.frameNeedsReview': 'missed',
  'viewer.frameUnreliable': 'unreliable',
  'viewer.frameUnguaranteed': 'accuracy not guaranteed',
  'viewer.statusUnguaranteed': 'Frame accuracy is not guaranteed for sources above 30fps, because not every frame can be captured.',
  'viewer.statusLabelGap': 'gap',
  'viewer.statusMisaligned': 'Out of step with the original video from frame {from} on ({count} in all).',
  'viewer.statusMissingSevere': 'Missing from the recording: {count} of the {total} frames of the original video ({pct}%).',
  'viewer.statusGap': 'Gaps: {places}, with {count} frames missing in all (first after frame {from}).',
  'viewer.statusGapUnknown': 'Gaps of unknown length: {places} (first after frame {from}).',
  'viewer.statusReused': 'Pictures not captured: {count} (first at frame {from}); the previous picture is shown.',
  'viewer.statusClean': 'No missed frames, gaps or misalignment were found.',
  'viewer.frameGapAfterEstimated': '~{count} frames missing',
  'viewer.frameGapUnknown': 'gap - frame count unknown',
  'viewer.frameInGapEstimated': 'estimated gap - no picture',
  'viewer.frameLoading': 'Loading frame table',
  'viewer.frameEstimated': 'Frame positions unknown ({fps}fps estimate)',

  // Frame playback (stepping on a timer). The speed is held as "how long one frame stays on
  // screen" — that is what you actually experience, so no conversion is needed to read it.
  'viewer.frameHold': '{sec}s / frame',
  'viewer.frameHoldShort': '{sec}s',
  'viewer.frameHoldGroup': 'Time per frame',
  'viewer.speedNormal': 'Normal',
  'viewer.speedNormalHint': 'Plays at the normal speed.',
  'viewer.framePlayHint': 'Playing steps through the original video one frame at a time, holding each for {sec}s.',

  // ── Timesheet ──
  'timesheet.title': 'Timesheet',
  'timesheet.toggle': 'Show or hide the timesheet',
  'timesheet.count': '{marks} drawings / {total} frames',
  'timesheet.reused': '{frames} frames missed',
  'timesheet.reusedHint': 'These frames could not be captured and show the previous frame instead. The frame numbers are correct, but if a new drawing starts on one of them, you cannot see it on screen.',
  'timesheet.loadFailed': 'Could not load the timesheet. Input is stopped so the saved one is not overwritten.',
  'timesheet.copy': 'Copy',
  'timesheet.copied': 'Copied',
  'timesheet.copyHint': 'Copies in a form you can paste into timesheet software ({sec}s {frames}f)',
  'shortcuts.viewerTimesheet': 'Type a drawing number / confirm and step on',
  'shortcuts.viewerTimesheetSymbols': '○ inbetween / ● reverse sheet / × empty cell (numpad / - * also work)',
  'shortcuts.group.trim': 'Trimming',
  'shortcuts.frameStep': 'Step a frame',
  'shortcuts.trimInOut': 'Set the current position as start / end',
  'shortcuts.playPause': 'Play / pause',

  // ── What's New ──
  'whatsNew.title': 'What’s new in Shiori v{version}',
  'whatsNew.historyTitle': 'What’s new',

  // ── Grid / timeline ──
  'grid.noMatches': 'No images match your filters',
  'grid.noMatchesHint': 'Try a shorter search term, or drop one of the filters.',
  'grid.empty': 'No images yet',
  'grid.loadFailed': 'Could not load the library',
  'thumb.loadFailed': 'Can’t load image',
  'grid.loadFailedHint': 'Your images are still there. Try loading again, and restart Shiori if it keeps failing.',
  'grid.reload': 'Load again',
  'grid.untitled': 'Untitled',
  'timeline.displaying': 'Showing {shown} of {total}',
  'timeline.loadOlder': 'Load older items',
  'timeline.loadNewer': 'Load newer items',
  'timeline.loadMore': 'Load more items',
  'timeline.loadingMore': 'Loading...',

  // ── Sort ──
  'sort.newest': 'Newest first',
  'sort.oldest': 'Oldest first',
  'sort.random': 'Random',

  // ── Search ──
  'search.placeholder': 'Search titles and notes — press / to focus',
  'search.focusHint': 'Press / to focus search',
  'search.clear': 'Clear search',
  'search.noSuggestions': 'No suggestions',
  'search.recent': 'Recent searches',
  'search.removeFromHistory': 'Remove from history',
  'search.dateHint': 'Filter by date — e.g. 2026-01-01 / 2026-01 / 2026',
  'search.prefix.tag': 'Filter by tag',
  'search.prefix.from': 'Set a start date',
  'search.prefix.to': 'Set an end date',
  'search.prefix.site': 'Filter by site',
  'search.prefix.type': 'Filter by type',
  'search.type.image': 'Image',
  'search.type.video': 'Video',

  // ── Sidebar ──
  'sidebar.imageCount.one': '{count} image',
  'sidebar.imageCount.other': '{count} images',
  'sidebar.clearTagFilters': 'Clear all tag filters',
  'sidebar.aiTagSuffix': ' (AI tag)',
  'sidebar.tagDeleteHint': ' (right-click or Shift+F10 to delete the tag itself)',
  'sidebar.collapseTags': 'Show fewer',
  'sidebar.showHiddenTags': '+{count} (used on fewer than {min})',
  'sidebar.deleteTagEverywhere': 'Delete the tag “{tag}” from every image',
  'sidebar.thumbnailSize': 'Thumbnail size',
  'sidebar.sizeSmall': 'S',
  'sidebar.sizeMedium': 'M',
  'sidebar.sizeLarge': 'L',
  'sidebar.viewGrid': 'Grid',
  'sidebar.viewTimeline': 'Timeline',
  'sidebar.setupLink': 'How to use',
  'sidebar.setupProgress': 'Setup {completed}/{total}',

  // ── Hotkey / clip settings ──
  'hotkey.unsupportedCombo': 'That key combination cannot be used',
  'hotkey.pressKeys': 'Press a key combination…',
  'hotkey.conflict': 'Already in use',
  'clip.notifyOnFinish': 'Notify when a recording finishes',
  'clip.hotkeyLabel': 'Recording hotkey',
  'clip.hotkeyTroubleshoot': 'If it does not work, another app (a recording tool such as the NVIDIA App) may be using the same key. Pick a different key.',

  // ── Video editing (cut range, audio) ──
  'video.trim': 'Edit video',
  // Readout for , / . in the browser. The extension carries no wording of its own
  'video.stepBlocked': 'Cannot step any further',
  'video.stepDropped': 'Too fast — dropped {count}',
  'video.clipArming': 'Getting ready to record',
  'trim.selection': 'Selection: {seconds}s',
  'trim.seekHint': 'Click to seek',
  'trim.setIn': 'Set start',
  'trim.setOut': 'Set end',
  'trim.analyzing': 'Analyzing frames…',
  'trim.analyzeFailed': 'Frame analysis failed (lower frame precision)',
  'trim.shortcutHint': ', . step a frame · I/O set in/out · Space play/pause · M mute',
  'trim.workingPercent': 'Saving... {percent}%',
  'trim.finishing': 'Finishing up...',
  'trim.tooShort': 'The selected range is too short ({seconds} seconds minimum).',
  'trim.errNotFound': 'This video could not be found.',
  'trim.errRange': 'The selected range is not valid.',
  'trim.errBusy': 'This video is already being saved.',
  'trim.errPath': 'The original video file could not be opened.',
  'trim.error': 'Error: {message}',
  'trim.working': 'Saving…',
  'trim.save': 'Save as new clip',
  'trim.audioOnTitle': 'Saves with audio. Click to remove it.',
  'trim.audioOffTitle': 'Saves without audio. Click to bring it back.',
  'trim.discardTitle': 'Discard edits',
  'trim.discardMessage': 'Your changes will not be saved. Close anyway?',

  // ── Details panel ──
  'detail.titleHint': 'Click to expand / double-click or F2 to edit',
  'detail.titleSaveFailed': 'Could not save the title',
  'detail.titleRetry': 'Retry',
  'detail.editTitle': 'Edit title',
  'detail.timecode': 'Position',
  'detail.duration': 'Duration',
  'detail.fps': 'FPS',
  'detail.resolution': 'Resolution',
  'detail.unreliable': 'unreliable',
  'detail.uncapturedFrames': '{count} frames missed',
  'detail.memo': 'Notes',
  'detail.memoUnsaved': 'Unsaved',
  'detail.memoSaving': 'Saving…',
  'detail.memoSaved': 'Saved',
  'detail.memoSaveFailed': 'Save failed',
  'detail.memoPlaceholder': 'Add a note…',
  'detail.site': 'Site',
  'detail.capturedAt': 'Captured',
  'detail.emptyTitle': 'Select an image',
  'detail.emptyHint1': 'Click to select, double-click to enlarge',
  'detail.emptyHint2': 'Click a tag to filter',
  'detail.emptyHint3': 'Press T to tag the selection',
  'detail.selectedCount.one': '{count} selected',
  'detail.selectedCount.other': '{count} selected',
  'detail.bulkTags': 'Tags (bulk edit)',
  'detail.partialTagHint': ' · on some images only (click to add to all)',
  'detail.bulkTagPlaceholder': 'Add a tag to every selected image…',
  'detail.imageCount.one': '{count} image',
  'detail.imageCount.other': '{count} images',

  // ── Toasts (App) ──
  'toast.importTruncatedSuffix': ' (over the {max}-item limit, so some were left out)',
  'toast.importFailedSuffix': ' ({count} could not be imported)',
  'toast.imported.one': 'Imported {count} item',
  'toast.imported.other': 'Imported {count} items',
  'toast.importAllFailed': 'Nothing could be imported ({count} failed)',
  'toast.dragTruncated': 'Dragged only {copied} of {requested} (some were left out because of the limit)',
  'toast.tagAdded.one': 'Added the tag “{tag}”',
  'toast.tagAdded.other': 'Added the tag “{tag}” to {count} images',

  // ── Running-task banner (App) ──
  'task.modelDownloading': 'Downloading AI model',
  'task.retagging': 'Tagging existing images with AI',
  'task.libraryImporting': 'Importing library',
  'task.libraryExporting': 'Exporting library',
  'task.exporting': 'Exporting',

  // ── Drop / update banner / onboarding ──
  'drop.overlay': 'Drop to import',
  'update.ready': 'v{version} is ready to install',
  'update.restart': 'Restart and update',
  'update.later': 'Not now',
  'onboarding.openExtensionFolder': 'Open the extension folder',
  'onboarding.dropHint': 'Or drop a folder or images here to import them',
  'onboarding.lead': 'We’ll guide you through three browser setup steps before your first capture.',
  'onboarding.startSetup': 'Start setup',

  // ── Setup guide ──
  'setup.title': 'Set up Shiori',
  'setup.progress': '{completed} of {total} complete',
  'setup.intro': 'No browser store installation is needed. Load the bundled extension into your browser once to get started.',
  'setup.browserTitle': 'Change your browser video setting',
  'setup.browserBody': 'Turn off hardware acceleration, then restart the browser. If it remains enabled, the video area will be saved as a black image.',
  'setup.browserDetail': 'Chrome: Settings → System\nEdge: Settings → System and performance\nTurn off “Use hardware acceleration when available”',
  'setup.browserConfirm': 'I turned it off and restarted the browser',
  'setup.extensionTitle': 'Load the bundled extension',
  'setup.extensionBody': 'Open the folder below, then load it from your browser’s extensions page.',
  'setup.extensionDetail': '1. Open chrome://extensions in Chrome (edge://extensions in Edge)\n2. Turn on Developer mode\n3. Choose “Load unpacked” and select the folder that opened\n4. Open a video on a supported site',
  'setup.receiving': 'Receiving from the video page',
  'setup.detectedBefore': 'Connection verified',
  'setup.waiting': 'Waiting for a video page',
  'setup.captureTitle': 'Save your first moment',
  'setup.captureBody': 'Play a video on a supported site and capture the moment you want to keep. This step completes automatically when it succeeds.',
  'setup.captureDetail': 'Capture hotkey: {hotkey}',
  'setup.captureDone': 'First capture saved',
  'setup.captureWaiting': 'Waiting for a capture',
  'setup.finish': 'Done',
  'setup.closeForNow': 'Close for now',
  'tour.start': 'Try the interface guide',
  'tour.startHint': 'Uses an existing item without changing its contents.',
  'tour.needsItem': 'Available after your first capture or import.',
  'tour.progress': 'Interface guide {current} of {total}',
  'tour.selectTitle': 'Click one item',
  'tour.selectBody': 'Selecting an item shows its title, tags and notes in the details panel on the right.',
  'tour.openTitle': 'Double-click the selected item',
  'tour.openBody': 'The viewer opens. Use the arrow keys to move through nearby items.',
  'tour.viewerTitle': 'Close the viewer and return to the library',
  'tour.viewerBody': 'Click the × in the top right. You can also press Escape.',
  'tour.viewerWaiting': 'Use × or Escape to continue',
  'tour.memoTitle': 'Click the Notes field on the right',
  'tour.memoBody': 'This is where you can record your observations. Just click it this time; you do not need to enter anything.',
  'tour.timelineTitle': 'Click Timeline view at the bottom of the sidebar',
  'tour.timelineBody': 'Items are grouped by title and placed in chronological order, making a sequence easier to follow.',
  'tour.searchTitle': 'Click the search field at the top',
  'tour.searchBody': 'Search titles and notes, or narrow results with tag:, site:, type: and date filters.',
  'tour.exit': 'Exit guide',
  'tour.skipStep': 'Skip this step',
  'tour.completed': 'Interface guide complete',
  'tour.offer': 'Your first capture is ready. Want to try the library interface?',
  'tour.offerAction': 'Try it',

  // ── Settings modal ──
  'settings.tab.general': 'General',
  'settings.tab.capture': 'Capture',
  'settings.tab.tag': 'Tags',
  'settings.tab.data': 'Data',
  'settings.tab.about': 'About',
  'settings.appearance': 'Appearance',
  'settings.theme': 'Theme',
  'settings.theme.system': 'System',
  'settings.theme.dark': 'Dark',
  'settings.theme.light': 'Light',
  'settings.language': 'Language',
  'settings.behavior': 'Behavior',
  'settings.saving': 'Saving',
  'settings.library': 'Library',
  'settings.startOnLogin': 'Start on login',
  'settings.lowMemoryMode': 'Free memory when the window is closed',
  'settings.lowMemoryModeHint': 'When on, opening the window or starting a recording may take a moment.',
  'settings.extension': 'Browser extension',
  'settings.extReloadNeeded': 'Reload needed',
  'settings.extConnected': 'Connected',
  'settings.extDisconnected': 'Not connected',
  'settings.extReloadHint': 'Reload the extension on your browser’s extensions page to pick up the latest version.',
  'settings.extStatusHint': 'Shows whether Shiori is receiving data from video pages on supported sites.',
  'settings.extPort': 'Port in use: {port}',
  'settings.extPortBlocked': 'No port available',
  'settings.extPortBlockedHint': 'The port used to talk to the browser extension is not free. Restarting your PC may fix it (reinstalling the extension or reloading the page will not).',
  'settings.hotkey': 'Hotkeys',
  'settings.captureHotkey': 'Capture hotkey',
  'settings.notifications': 'Notifications',
  'settings.notifyOnCapture': 'Notify when a capture finishes',
  'settings.autoTagging': 'Auto tagging (WD Tagger)',
  'settings.autoTaggingHint': 'AI tags each capture.',
  'settings.autoTaggingDownloadHint': 'The model (about 360 MB) is downloaded once, the first time.',
  'settings.taggerReady': 'Ready',
  'settings.deleteModel': 'Delete model',
  'settings.retag': 'Tagging existing images',
  'settings.model': 'Model',
  'settings.retagHint': 'Tags every existing image that has no tags yet.',
  'settings.retagButton': 'Tag existing images…',
  'settings.downloadModel': 'Download model',
  'settings.showAiTags': 'Show AI tags in the sidebar too',
  'settings.showAiTagsHint': 'Tags you added yourself are shown above AI tags.',
  'settings.storage': 'Storage location',
  'settings.changeCapturesFolder': 'Change...',
  'settings.chooseCapturesFolder': 'Choose a folder to save captures in',
  'settings.captureRootChanged': 'Save location changed ({count} files moved).',
  'settings.captureRootMissingSuffix': ' {count} files were not moved because the originals could not be found.',
  'settings.captureMoving': 'Moving... {current} / {total}',
  'settings.captureMoveFailed': 'Nothing was changed because the move could not finish. Check free space on the destination and that the drive is connected.',
  'settings.captureMoveConflict': 'Nothing was moved because a file of the same name is already in the destination ({path}). Move that file elsewhere, or choose an empty folder.',
  'settings.captureRootInvalid': 'This folder cannot be used to save captures and recordings. A drive root, a folder containing Shiori’s data, or Shiori’s installation folder cannot be chosen.',
  'settings.captureRootUnwritable': 'Shiori could not write here. Choose another folder, or check that the drive is connected.',
  'settings.storageHint': 'Where captures and recordings are saved. Changing it also moves what you already have (Shiori shows how many files and how much space first).',
  'settings.usage': 'Disk usage',
  'settings.usageCalculating': 'Calculating...',
  'settings.usageFailed': 'Could not read disk usage. Try reopening settings.',
  // Written so the numbers need no plural agreement — the counts can be anything including 0 or 1.
  'settings.usageCounts': 'Images {images} / Videos {videos}',
  'settings.usageCaptures': 'Captures (originals)',
  'settings.usageThumbnails': 'Thumbnails (regenerated if deleted)',
  'settings.usageDatabase': 'Database',
  'settings.usageModel': 'AI model',
  'settings.usageModelAbsent': 'Not downloaded',
  'settings.videoExport': 'Video export',
  'settings.captureResize': 'Saved resolution',
  'settings.captureResize.source': 'Auto',
  'settings.captureResize.fhd': '1080p',
  'settings.captureResize.hd': '720p',
  'settings.captureResize.screen': 'No limit',
  'settings.captureResizeHint': 'Auto matches the stream’s resolution and does not save upscaled pixels. With 1080p or 720p, quality drops when the stream is higher.',
  'settings.videoExportFormat': 'Export format',
  'settings.videoExportFormat.original': 'webm',
  'settings.videoExportFormat.h264': 'mp4',
  'settings.videoExportFormatHint': 'webm is exported as recorded. mp4 is converted to H.264, so quality drops slightly.',
  'settings.exportHint': 'Saves your captures and imported items to a folder, together with tags, notes and timesheets.',
  'settings.stoppedCount.one': 'Stopped after {count} item',
  'settings.stoppedCount.other': 'Stopped after {count} items',
  'settings.exportFailed': 'Export failed',
  'settings.exporting': 'Exporting…',
  'settings.exportLibrary': 'Export library…',
  'settings.import': 'Import',
  'settings.importHint': 'Adds an exported folder to your library. Importing the same folder twice creates duplicates.',
  'settings.importErrorSuffix': ' ({count} errors)',
  'settings.importedCount.one': 'Imported {count} item',
  'settings.importedCount.other': 'Imported {count} items',
  'settings.importFailed': 'Import failed',
  'settings.importing': 'Importing…',
  'settings.importLibrary': 'Import library…',
  'settings.thumbRepair': 'Repair thumbnails',
  'settings.thumbRepairHint': 'Use this if some images have no thumbnail in the grid. It can take a while with many images.',
  'settings.repairFailSuffix': ' ({count} failed)',
  'settings.repairedCount.one': 'Regenerated {count} thumbnail',
  'settings.repairedCount.other': 'Regenerated {count} thumbnails',
  'settings.repairNoIssues': 'No problems found',
  'settings.repairFailed': 'Repair failed',
  'settings.repairing': 'Checking…',
  'settings.repairButton': 'Repair thumbnails…',
  'settings.version': 'Version',
  'settings.credits': 'Credits',
  'settings.creditIcons': 'Icons: ',
  'settings.creditTagger': 'Auto tagging: ',
  'settings.creditVideo': 'Video processing: ',
  'settings.creditsHint': 'See NOTICE.md included with the download for full license details.',

  'demo.welcome': 'This is the web demo. Browsing, search and tag editing really work, but desktop features such as capture and recording do not. Edits are lost on reload.',
  'demo.unavailable': 'Not available in the demo (desktop app feature)',
  'demo.emptyTitle': 'This demo has no images yet',
  'demo.emptyHint': 'Shiori is a desktop app for recording streaming anime for research use. This demo lets you try its interface in a browser — browsing, search and tag editing really work. Captures of streaming players cannot be published here, so the library is empty.',
  'demo.emptyRepo': 'View the project on GitHub',
}
