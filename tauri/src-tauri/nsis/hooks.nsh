; Port of app/build/installer.nsh (v1.9.2/v1.9.3 safety guard) + Electron v1.9.x -> Tauri v2 migration:
; 1. Stops an upgrade before copying/replacing files if captures or recordings exist inside $INSTDIR
;    or inside a legacy Electron v1.9.x install dir (%LOCALAPPDATA%\Programs\Shiori).
; 2. When safe (no user media in legacy dir), silently uninstalls legacy Electron v1.9.x BEFORE Tauri
;    writes its own files and shortcuts so upgraders never end up with duplicate "Shiori" apps, and
;    preserves the user's Windows login auto-start setting if it was enabled.
;
; Extensions must stay in lockstep with system/paths.rs (verified by unit test).
LangString SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR 1033 "Captures or recordings are stored in Shiori's installation folder. Updating now would delete them, so the update was stopped.$\r$\n$\r$\nIn Settings > Data, change the save location to a different folder. When you change it, choose $\"Move$\" to move the captures and recordings in the installation folder to the new location too. Then try the update again."
LangString SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR 1041 "Shiori のインストール先に、キャプチャや録画が入っています。このまま更新すると消えてしまうため、更新を中止しました。$\r$\n$\r$\n設定 > データ で、保存先を別のフォルダに変更してください。変更するときに『移動する』を選ぶと、インストール先のキャプチャや録画も新しい保存先へ移ります。そのあと、もう一度更新してください。"

!ifndef BUILD_UNINSTALLER
!include "FileFunc.nsh"
!define SHIORI_LEGACY_UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\fc11dcfd-5d64-5cbf-b27c-f2b7456b5e1f"
!define SHIORI_RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"

Var shioriScanBase
Var shioriLegacyDir
Var shioriRestoreStartup

; Run before MUI_PAGE_WELCOME / PageReinstall so an interactive upgrade aborts
; BEFORE any previous uninstaller executes RMDir /r on $INSTDIR or the legacy Electron dir.
Page custom shioriPreReinstallCheck

Function shioriResolveLegacyDir
  StrCpy $shioriLegacyDir ""
  ClearErrors
  ReadRegStr $shioriLegacyDir HKCU "${SHIORI_LEGACY_UNINSTALL_KEY}" "InstallLocation"
  IfErrors 0 checkLegacyExists
  ClearErrors
  StrCpy $shioriLegacyDir ""
checkLegacyExists:
  StrCmp $shioriLegacyDir "" checkFallbackDir
  IfFileExists "$shioriLegacyDir\*.*" doneLegacyResolve
checkFallbackDir:
  IfFileExists "$LOCALAPPDATA\Programs\Shiori\Uninstall Shiori.exe" 0 clearLegacyDir
  StrCpy $shioriLegacyDir "$LOCALAPPDATA\Programs\Shiori"
  Goto doneLegacyResolve
clearLegacyDir:
  StrCpy $shioriLegacyDir ""
doneLegacyResolve:
FunctionEnd

Function shioriPreReinstallCheck
  StrCmp $INSTDIR "" checkLegacyInteractive
  StrCpy $shioriScanBase $INSTDIR
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" noInstMedia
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
  StrCpy $R3 ""

  StrCmp $shioriScanBase "" done
  ClearErrors
  FindFirst $R1 $R2 "$shioriScanBase$R0\*.*"
  IfErrors done

  loop:
    StrCmp $R2 "" done
    StrCmp $R2 "." next
    StrCmp $R2 ".." next
    IfFileExists "$shioriScanBase$R0\$R2\*.*" isDir isFile

  isDir:
    StrCmp "$R0\$R2" "\extension" next
    StrCmp "$R0\$R2" "\resources\extension" next
    Push "$R0\$R2"
    Call shioriFindMedia
    Pop $R3
    StrCmp $R3 "" next done

  isFile:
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
    FindNext $R1 $R2
    Goto loop

  done:
    FindClose $R1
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

!macro NSIS_HOOK_PREINSTALL
  ; 1. Protect user media inside target $INSTDIR
  StrCpy $shioriScanBase $INSTDIR
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" shioriInstCaptureCheckDone
  Pop $R9
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR)"
  Abort
shioriInstCaptureCheckDone:
  Pop $R9

  ; 2. Detect legacy Electron v1.9.x, verify it holds no user media, then uninstall it cleanly
  ;    BEFORE Tauri creates its own shortcuts and Uninstall entry.
  Call shioriResolveLegacyDir
  StrCmp $shioriLegacyDir "" shioriLegacyCleanupDone
  StrCmp $shioriLegacyDir $INSTDIR shioriLegacyCleanupDone

  StrCpy $shioriScanBase $shioriLegacyDir
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" shioriLegacyMediaSafe
  Pop $R9
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR)"
  Abort
shioriLegacyMediaSafe:
  Pop $R9

  IfFileExists "$shioriLegacyDir\Uninstall Shiori.exe" 0 shioriLegacyCleanupDone
  Call shioriDetectStartupBeforeLegacyUninstall
  ; electron-builder per-user NSIS uninstaller accepts /currentuser /S
  ExecWait '"$shioriLegacyDir\Uninstall Shiori.exe" /currentuser /S'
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
