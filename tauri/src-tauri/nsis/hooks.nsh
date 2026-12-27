; Port of app/build/installer.nsh (v1.9.2/v1.9.3 safety guard) + Electron v1.9.x -> Tauri v2 migration:
; 1. Stops an upgrade before copying/replacing files if captures or recordings exist inside $INSTDIR
;    or inside a legacy Electron v1.9.x install dir (the recorded one, or %LOCALAPPDATA%\Programs\Shiori).
; 2. When safe (no user media in legacy dir), silently uninstalls legacy Electron v1.9.x BEFORE Tauri
;    writes its own files and shortcuts so upgraders never end up with duplicate "Shiori" apps, and
;    preserves the user's Windows login auto-start setting if it was enabled.
; 3. An automatic update then installs into the folder the old version was in, so its taskbar pin
;    and shortcuts keep working and are left alone.
;
; Extensions must stay in lockstep with system/paths.rs (verified by unit test).
LangString SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR 1033 "Captures or recordings are stored in Shiori's installation folder. Updating now would delete them, so the update was stopped.$\r$\n$\r$\nIn Settings > Data, change the save location to a different folder. When you change it, choose $\"Move$\" to move the captures and recordings in the installation folder to the new location too. Then try the update again."
LangString SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR 1041 "Shiori のインストール先に、キャプチャや録画が入っています。このまま更新すると消えてしまうため、更新を中止しました。$\r$\n$\r$\n設定 > データ で、保存先を別のフォルダに変更してください。変更するときに『移動する』を選ぶと、インストール先のキャプチャや録画も新しい保存先へ移ります。そのあと、もう一度更新してください。"

LangString SHIORI_UNSAFE_UPDATE 1033 "Shiori could not safely check or remove the previous installation. Close Shiori and check folder access. Do not delete your library."
LangString SHIORI_UNSAFE_UPDATE 1041 "以前のインストール先の安全確認または旧版の終了処理ができませんでした。ライブラリは削除せず、Shiori を終了してフォルダのアクセス権を確認してください。"

!ifndef BUILD_UNINSTALLER
!include "FileFunc.nsh"
; electron-builder stores InstallLocation here, not under the Uninstall key.
; test-scan.nsi overrides the key so it never touches a real installation.
!define /ifndef SHIORI_LEGACY_INSTALL_KEY "Software\fc11dcfd-5d64-5cbf-b27c-f2b7456b5e1f"
; "All users" installs are recorded here instead. The test overrides both.
!define /ifndef SHIORI_LEGACY_MACHINE_ROOT HKLM
!define /ifndef SHIORI_LEGACY_MACHINE_KEY "${SHIORI_LEGACY_INSTALL_KEY}"
!define /ifndef SHIORI_ELEVATE_VERB "runas"
!define SHIORI_RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"

Var shioriScanBase
Var shioriLegacyDir
Var shioriLegacyAllUsers
Var shioriReuseFolder
Var shioriShortcutFlag
Var shioriRestoreStartup

; Run before MUI_PAGE_WELCOME / PageReinstall so an interactive upgrade aborts
; BEFORE any previous uninstaller executes RMDir /r on $INSTDIR or the legacy Electron dir.
Page custom shioriPreReinstallCheck

Function shioriResolveLegacyDir
  StrCpy $shioriLegacyDir ""
  StrCpy $shioriLegacyAllUsers "0"
  ClearErrors
  ReadRegStr $shioriLegacyDir HKCU "${SHIORI_LEGACY_INSTALL_KEY}" "InstallLocation"
  ClearErrors
  StrCmp $shioriLegacyDir "" checkFallbackDir
  ; The record can outlive a manually deleted folder. shioriFindMedia reports a
  ; missing folder as unsafe, so trusting a stale record would block every update.
  IfFileExists "$shioriLegacyDir\Uninstall Shiori.exe" doneLegacyResolve
checkFallbackDir:
  IfFileExists "$LOCALAPPDATA\Programs\Shiori\Uninstall Shiori.exe" 0 checkAllUsersDir
  StrCpy $shioriLegacyDir "$LOCALAPPDATA\Programs\Shiori"
  Goto doneLegacyResolve
checkAllUsersDir:
  ; The old 64-bit installer wrote to the 64-bit registry view.
  SetRegView 64
  ReadRegStr $shioriLegacyDir ${SHIORI_LEGACY_MACHINE_ROOT} "${SHIORI_LEGACY_MACHINE_KEY}" "InstallLocation"
  SetRegView lastused
  ClearErrors
  StrCmp $shioriLegacyDir "" clearLegacyDir
  IfFileExists "$shioriLegacyDir\Uninstall Shiori.exe" 0 clearLegacyDir
  StrCpy $shioriLegacyAllUsers "1"
  Goto doneLegacyResolve
clearLegacyDir:
  StrCpy $shioriLegacyDir ""
doneLegacyResolve:
FunctionEnd

Function shioriPreReinstallCheck
  StrCmp $INSTDIR "" checkLegacyInteractive
  IfFileExists "$INSTDIR\*.*" 0 checkLegacyInteractive
  StrCpy $shioriScanBase $INSTDIR
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" noInstMedia
  StrCmp $R9 "!unsafe" 0 +3
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
  Quit
  Pop $R9
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR)"
  Quit
noInstMedia:
  Pop $R9

checkLegacyInteractive:
  Call shioriResolveLegacyDir
  StrCmp $shioriLegacyDir "" skipPage
  StrCmp $shioriLegacyDir $INSTDIR skipPage
  StrCpy $shioriScanBase $shioriLegacyDir
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" noLegacyMedia
  StrCmp $R9 "!unsafe" 0 +3
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
  Quit
  Pop $R9
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR)"
  Quit
noLegacyMedia:
  Pop $R9
skipPage:
  ; Abort inside a custom page creator silently skips the page
  Abort
FunctionEnd

Function shioriFindMedia
  Exch $R0
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  Push $R5
  Push $R6
  StrCpy $R3 ""
  StrCpy $R1 -1
  ; WIN32_FIND_DATAW (592 bytes, cFileName at offset 44).
  ; FindNext alone cannot distinguish end-of-list from an I/O failure.
  System::Alloc 592
  Pop $R5
  StrCmp $R5 0 unsafe
  StrCpy $R6 "$shioriScanBase$R0"
  StrCmp $R6 "$APPDATA\Shiori" unsafe
  System::Call 'kernel32::GetFileAttributesW(w R6) i.R4'
  IntOp $R4 $R4 & 0x400
  StrCmp $R4 0 0 unsafe
  StrCpy $R6 "$shioriScanBase$R0\*"
  System::Call 'kernel32::FindFirstFileW(w R6, p R5) p.R1 ?e'
  Pop $R4
  StrCmp $R1 -1 0 loop
  ; ERROR_FILE_NOT_FOUND is valid only for an already checked empty directory.
  StrCmp $R4 2 done unsafe

  loop:
    IntOp $R6 $R5 + 44
    System::Call '*$R6(&w260 .R2)'
    StrCmp $R2 "" unsafe
    StrCmp $R2 "." next
    StrCmp $R2 ".." next
    System::Call '*$R5(i .R4)'
    IntOp $R6 $R4 & 0x400
    StrCmp $R6 0 0 unsafe
    IntOp $R6 $R4 & 0x10
    StrCmp $R6 0 isFile
    Push "$R0\$R2"
    Call shioriFindMedia
    Pop $R3
    StrCmp $R3 "" next done

  isFile:
    StrCmp $R2 "Shiori.db" unsafe
    StrCmp $R2 "Shiori.db-wal" unsafe
    StrCmp $R2 "settings.json" unsafe
    ; Only bundled icons are exempt, including in legacy Electron installations.
    StrCmp $R0 "\extension" icon
    StrCmp $R0 "\resources\extension" icon checkMedia
  icon:
    StrCmp $R2 "icon16.png" next
    StrCmp $R2 "icon32.png" next
    StrCmp $R2 "icon48.png" next
    StrCmp $R2 "icon128.png" next
  checkMedia:
    StrCpy $R4 $R2 "" -4
    StrCmp $R4 ".png" found
    StrCmp $R4 ".jpg" found
    StrCmp $R4 ".gif" found
    StrCmp $R4 ".mp4" found
    StrCpy $R4 $R2 "" -5
    StrCmp $R4 ".jpeg" found
    StrCmp $R4 ".webp" found
    StrCmp $R4 ".webm" found
    Goto next

  found:
    StrCpy $R3 "$shioriScanBase$R0\$R2"
    Goto done

  next:
    System::Call 'kernel32::FindNextFileW(p R1, p R5) i.R6 ?e'
    Pop $R4
    StrCmp $R6 0 0 loop
    StrCmp $R4 18 done ; ERROR_NO_MORE_FILES
  unsafe:
    StrCpy $R3 "!unsafe"
  done:
    StrCmp $R1 -1 +2
    System::Call 'kernel32::FindClose(p R1)'
    System::Free $R5
    Pop $R6
    Pop $R5
    StrCpy $R0 $R3
    Pop $R4
    Pop $R3
    Pop $R2
    Pop $R1
    Exch $R0
FunctionEnd

Function shioriDetectStartupBeforeLegacyUninstall
  Push $R0
  StrCpy $shioriRestoreStartup "0"

  ClearErrors
  ReadRegStr $R0 HKCU "${SHIORI_RUN_KEY}" "Shiori"
  IfErrors +3
  StrCmp $R0 "" +2
  StrCpy $shioriRestoreStartup "1"

  ClearErrors
  ReadRegStr $R0 HKCU "${SHIORI_RUN_KEY}" "com.shiori.app"
  IfErrors +3
  StrCmp $R0 "" +2
  StrCpy $shioriRestoreStartup "1"

  ClearErrors
  ReadRegStr $R0 HKCU "${SHIORI_RUN_KEY}" "electron.app.Shiori"
  IfErrors +3
  StrCmp $R0 "" +2
  StrCpy $shioriRestoreStartup "1"

  Pop $R0
FunctionEnd
!endif

; Call only after checking the installation directory. The test uses a
; WriteUninstaller stub in a private temporary folder, with no registry lookup.
!macro shioriWaitForLegacy success failure
  InitPluginsDir
  Push $R9
  ClearErrors
  CopyFiles /SILENT "$shioriLegacyDir\Uninstall Shiori.exe" "$PLUGINSDIR\shiori-old.exe"
  IfErrors legacyWaitFailed
  ExecWait '"$PLUGINSDIR\shiori-old.exe" /currentuser /S /KEEP_APP_DATA --updated$shioriShortcutFlag _?=$shioriLegacyDir' $R9
  IfErrors legacyWaitFailed
  StrCmp $R9 0 0 legacyWaitFailed
  IfFileExists "$shioriLegacyDir\Shiori.exe" legacyWaitFailed
  Pop $R9
  Goto ${success}
legacyWaitFailed:
  Pop $R9
  Goto ${failure}
!macroend

; An "all users" installation can only be removed with administrator rights, so
; Windows asks once. ExecShellWait gives no exit code: check what is left instead.
!macro shioriWaitForLegacyAllUsers success failure declined
  InitPluginsDir
  ClearErrors
  CopyFiles /SILENT "$shioriLegacyDir\Uninstall Shiori.exe" "$PLUGINSDIR\Uninstall Shiori.exe"
  IfErrors ${failure}
  ExecShellWait "${SHIORI_ELEVATE_VERB}" "$PLUGINSDIR\Uninstall Shiori.exe" '/allusers /S /KEEP_APP_DATA --updated _?=$shioriLegacyDir'
  IfErrors ${declined}
  IfFileExists "$shioriLegacyDir\Shiori.exe" ${failure} ${success}
!macroend

; An automatic update must stay in the folder the user already had. Keep $INSTDIR when
; the user picked it (wizard or /D=), when 2.0 is already there, or when the old folder
; is only writable by administrators (every later update would ask for permission).
; Decide before the removal: the old uninstaller must be told to leave the shortcuts.
!macro shioriDecideFolder requestedDir
  StrCpy $shioriReuseFolder "0"
  StrCpy $shioriShortcutFlag ""
  IfSilent 0 shioriFolderDecided
  StrCmp $shioriLegacyAllUsers "1" shioriFolderDecided
  StrCmp $INSTDIR $shioriLegacyDir shioriFolderReused
  StrCmp "${requestedDir}" "" 0 shioriFolderDecided
  IfFileExists "$INSTDIR\uninstall.exe" shioriFolderDecided
shioriFolderReused:
  StrCpy $shioriReuseFolder "1"
  ; Same check as electron-builder's own updates. An uninstaller that does not know the
  ; flag removes the shortcuts, and then 2.0 has to create them again.
  ReadRegStr $shioriShortcutFlag HKCU "${SHIORI_LEGACY_INSTALL_KEY}" "KeepShortcuts"
  StrCmp $shioriShortcutFlag "true" 0 +3
  StrCpy $shioriShortcutFlag " --keep-shortcuts"
  Goto shioriFolderDecided
  StrCpy $shioriShortcutFlag ""
shioriFolderDecided:
  ClearErrors
!macroend

!macro shioriApplyFolder
  StrCmp $shioriReuseFolder "1" 0 shioriFolderApplied
  StrCmp $INSTDIR $shioriLegacyDir shioriFolderApplied
  RMDir "$INSTDIR" ; only the empty default folder the installer has just created
  StrCpy $INSTDIR $shioriLegacyDir
shioriFolderApplied:
!macroend

!macro NSIS_HOOK_PREINSTALL
  ; 1. Protect user media inside target $INSTDIR
  StrCpy $shioriScanBase $INSTDIR
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" shioriInstCaptureCheckDone
  StrCmp $R9 "!unsafe" 0 +3
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
  Quit
  Pop $R9
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR)"
  Abort
shioriInstCaptureCheckDone:
  Pop $R9

  ; 2. Detect legacy Electron v1.9.x, verify it holds no user media, then uninstall it cleanly
  ;    BEFORE Tauri creates its own shortcuts and Uninstall entry.
  Call shioriResolveLegacyDir
  StrCmp $shioriLegacyDir "" shioriLegacyCleanupDone
  ; Without administrator rights 2.0 could not be written there after the removal.
  StrCmp $shioriLegacyAllUsers "1" 0 +2
  StrCmp $shioriLegacyDir $INSTDIR shioriLegacyFailed

  StrCpy $shioriScanBase $shioriLegacyDir
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" shioriLegacyMediaSafe
  StrCmp $R9 "!unsafe" 0 +3
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
  Quit
  Pop $R9
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR)"
  Abort
shioriLegacyMediaSafe:
  Pop $R9

  IfFileExists "$shioriLegacyDir\Uninstall Shiori.exe" 0 shioriLegacyCleanupDone
  ; Our working folder would keep the old folder from being removed.
  SetOutPath $TEMP
  !insertmacro shioriDecideFolder $CmdLineInstallDir
  Call shioriDetectStartupBeforeLegacyUninstall
  StrCmp $shioriLegacyAllUsers "1" shioriRemoveAllUsers
  ; Run a copy with _?= so ExecWait observes the real NSIS uninstaller.
  ; --updated selects electron-builder's rollback-on-busy path.
  !insertmacro shioriWaitForLegacy shioriLegacyRemoved shioriLegacyFailed
shioriRemoveAllUsers:
  !insertmacro shioriWaitForLegacyAllUsers shioriLegacyRemoved shioriLegacyFailed shioriLegacyDeclined
shioriLegacyDeclined:
  ; The user answered "No". Nothing was changed, so the old version still works.
  RMDir "$INSTDIR"
  Abort
shioriLegacyFailed:
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
  Abort
shioriLegacyRemoved:
  !insertmacro shioriApplyFolder
  ; Same as /NS. Otherwise 2.0 would bring back a desktop icon the user had deleted.
  StrCmp $shioriShortcutFlag "" +2
  StrCpy $NoShortcutMode 1
  SetOutPath $INSTDIR
shioriLegacyCleanupDone:
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; 1. If legacy Electron had Windows login auto-start enabled and its uninstaller removed the Run
  ;    entry, restore auto-start pointing to the newly installed Tauri shiori.exe --hidden.
  StrCmp $shioriRestoreStartup "1" 0 shioriPostInstallStartupDone
  WriteRegStr HKCU "${SHIORI_RUN_KEY}" "Shiori" '"$INSTDIR\shiori.exe" --hidden'
  DeleteRegValue HKCU "${SHIORI_RUN_KEY}" "com.shiori.app"
  DeleteRegValue HKCU "${SHIORI_RUN_KEY}" "electron.app.Shiori"
shioriPostInstallStartupDone:

  ; 2. Compatibility with Electron v1.9.x electron-updater: when invoked silently with
  ;    `/S --updated --force-run`, relaunch the newly installed Tauri shiori.exe.
  Push $R0
  Push $R1
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "--force-run" $R1
  IfErrors shioriPostInstallRelaunchDone
  Exec '"$INSTDIR\shiori.exe"'
shioriPostInstallRelaunchDone:
  Pop $R1
  Pop $R0
!macroend
