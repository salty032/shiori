; A legacy uninstaller removes the whole directory. Never invoke it on migration.
LangString SHIORI_REQUIRES_11 1033 "Shiori 2.0 requires Windows 11 or later. Your previous version was left in place."
LangString SHIORI_REQUIRES_11 1041 "Shiori 2.0 には Windows 11 以降が必要です。以前のバージョンはそのまま使えます。"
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

Var shioriLegacyDir
Var shioriLegacyAllUsers
Var shioriReuseFolder

; Run before MUI_PAGE_WELCOME / PageReinstall so an interactive upgrade aborts
; before the reinstall page can run any previous uninstaller.
Page custom shioriPreReinstallCheck

Function shioriResolveLegacyDir
  StrCpy $shioriLegacyDir ""
  StrCpy $shioriLegacyAllUsers "0"
  ClearErrors
  ReadRegStr $shioriLegacyDir HKCU "${SHIORI_LEGACY_INSTALL_KEY}" "InstallLocation"
  ClearErrors
  StrCmp $shioriLegacyDir "" checkFallbackDir
  ; Ignore stale InstallLocation entries.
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

!macro shioriCheckOS
  Push $R8
  ReadRegStr $R8 HKLM "Software\Microsoft\Windows NT\CurrentVersion" "CurrentBuildNumber"
  IntCmp $R8 22000 +4 0 +4
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_REQUIRES_11)"
  SetErrorLevel 1
  Quit
  Pop $R8
!macroend

Function shioriPreReinstallCheck
  !insertmacro shioriCheckOS
  Abort
FunctionEnd

!macro shioriDecideFolder requestedDir
  StrCpy $shioriReuseFolder "0"
  IfSilent 0 shioriFolderDecided
  StrCmp $shioriLegacyAllUsers "1" shioriFolderDecided
  StrCmp $INSTDIR $shioriLegacyDir shioriFolderReused
  StrCmp "${requestedDir}" "" 0 shioriFolderDecided
  IfFileExists "$INSTDIR\uninstall.exe" shioriFolderDecided
shioriFolderReused:
  StrCpy $shioriReuseFolder "1"
shioriFolderDecided:
  ClearErrors
!macroend

!macro shioriApplyFolder
  StrCmp $shioriReuseFolder "1" 0 shioriFolderApplied
  StrCmp $INSTDIR $shioriLegacyDir shioriFolderApplied
  RMDir "$INSTDIR"
  StrCpy $INSTDIR $shioriLegacyDir
shioriFolderApplied:
!macroend
!endif

!macro shioriHelper
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "/oname=shiori-maintenance.exe" "${MAINBINARYSRCPATH}"
  File "${TAURIDIR}\redist\*.dll"
!macroend

!macro shioriRetarget link
  !insertmacro IsShortcutTarget "${link}" "$shioriLegacyDir\Shiori.exe"
  Pop $R8
  ${If} $R8 = 1
    !insertmacro SetShortcutTarget "${link}" "$INSTDIR\shiori.exe"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro shioriCheckOS
  Call shioriResolveLegacyDir
  StrCmp $shioriLegacyDir "" shioriReady
  ; A per-user setup must never remove an installation shared by other users.
  StrCmp $shioriLegacyAllUsers "1" shioriUnsafe
  !insertmacro shioriDecideFolder $CmdLineInstallDir
  !insertmacro shioriApplyFolder
  !insertmacro shioriHelper
  SetOutPath "$PLUGINSDIR\payload"
  File "${MAINBINARYSRCPATH}"
  File "${TAURIDIR}\redist\*.dll"
  File "${TAURIDIR}\redist\THIRD-PARTY-LICENSES.txt"
  File "${TAURIDIR}\..\..\app\resources\ffmpeg.exe"
  File "${TAURIDIR}\..\..\app\resources\ffmpeg-LICENSE.txt"
  File "/oname=LICENSE.txt" "${TAURIDIR}\..\..\LICENSE"
  File "${TAURIDIR}\..\..\NOTICE.md"
  SetOutPath "$PLUGINSDIR\payload\resources\extension"
  File "${TAURIDIR}\..\..\extension\*.js"
  File "${TAURIDIR}\..\..\extension\*.json"
  File "${TAURIDIR}\..\..\extension\*.png"
  SetOutPath "$PLUGINSDIR"
  ClearErrors
  ExecWait '"$PLUGINSDIR\shiori-maintenance.exe" prepare "$shioriLegacyDir" "$INSTDIR"' $R8
  IfErrors shioriUnsafe
  StrCmp $R8 0 0 shioriUnsafe
  StrCpy $NoShortcutMode 1
  ; Files have already been placed with no-clobber semantics. Redirect the
  ; template's relative File commands to our staging folder, not the library.
  SetOutPath "$PLUGINSDIR\payload"
  Goto shioriReady
shioriUnsafe:
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
  SetErrorLevel 1
  Quit
shioriReady:
!macroend

!macro NSIS_HOOK_POSTINSTALL
  StrCmp $shioriLegacyDir "" shioriPostInstallStartupDone
  SetOutPath "$INSTDIR"
  ClearErrors
  ExecWait '"$PLUGINSDIR\shiori-maintenance.exe" finish "$shioriLegacyDir" "$INSTDIR"' $R8
  IfErrors shioriFailedCleanup
  StrCmp $R8 0 0 shioriFailedCleanup
  StrCmp $INSTDIR $shioriLegacyDir shioriRemoveLegacyRegistration
  !insertmacro shioriRetarget "$DESKTOP\Shiori.lnk"
  !insertmacro shioriRetarget "$SMPROGRAMS\Shiori.lnk"
  !insertmacro shioriRetarget "$SMPROGRAMS\Shiori\Shiori.lnk"
shioriRemoveLegacyRegistration:
  ReadRegStr $R8 HKCU "${SHIORI_LEGACY_INSTALL_KEY}" "InstallLocation"
  StrCmp $R8 $shioriLegacyDir 0 shioriPostInstallStartupDone
  DeleteRegKey HKCU "${SHIORI_LEGACY_INSTALL_KEY}"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\fc11dcfd-5d64-5cbf-b27c-f2b7456b5e1f"
  Goto shioriPostInstallStartupDone
shioriFailedCleanup:
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
  SetErrorLevel 1
  Quit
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

LangString SHIORI_REMOVE_FAILED 1033 "Shiori could not finish removing data. Check folder access and try again."
LangString SHIORI_REMOVE_FAILED 1041 "データを削除できませんでした。フォルダーへのアクセスを確認してください。"

Var shioriRemoveLibrary
!macro NSIS_HOOK_PREUNINSTALL
  StrCpy $shioriRemoveLibrary $DeleteAppDataCheckboxState
  ; Never let the default template delete whole directories.
  StrCpy $DeleteAppDataCheckboxState 0
  StrCmp $UpdateMode 1 shioriKeepData
  ; NSIS removes _?= from CMDLINE. A chained uninstaller runs in place.
  StrCmp $EXEDIR $INSTDIR shioriChained
  ${GetParameters} $R8
  ClearErrors
  ${GetOptions} $R8 "_?=" $R7
  IfErrors +2
  Goto shioriKeepData
  IfSilent shioriKeepData
  StrCmp $PassiveMode 1 shioriKeepData
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  !insertmacro shioriHelper
  ClearErrors
  ExecWait '"$PLUGINSDIR\shiori-maintenance.exe" uninstall "$shioriRemoveLibrary" "$LANGUAGE"' $R8
  IfErrors shioriRemoveFailed
  StrCmp $R8 0 shioriKeepData
  StrCmp $R8 2 shioriCancelRemove
shioriRemoveFailed:
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_REMOVE_FAILED)"
shioriCancelRemove:
  SetErrorLevel 1
  Quit
shioriChained:
  StrCpy $UpdateMode 1
shioriKeepData:
!macroend
