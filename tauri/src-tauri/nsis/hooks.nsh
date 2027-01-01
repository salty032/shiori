; A legacy uninstaller removes the whole directory. Never invoke it on migration.
LangString SHIORI_REQUIRES_11 1033 "Shiori 2.0 requires Windows 11 or later. Your previous version was left in place."
LangString SHIORI_REQUIRES_11 1041 "Shiori 2.0 には Windows 11 以降が必要です。以前のバージョンはそのまま使えます。"
LangString SHIORI_UNSAFE_UPDATE 1033 "Shiori could not safely check or remove the previous installation. Close Shiori and check folder access. Do not delete your library."
LangString SHIORI_UNSAFE_UPDATE 1041 "以前のインストール先の安全確認または旧版の終了処理ができませんでした。ライブラリは削除せず、Shiori を終了してフォルダのアクセス権を確認してください。"

LangString SHIORI_BUSY 1033 "Shiori files are in use. Quit Shiori from the system tray, then run the same installer again."
LangString SHIORI_BUSY 1041 "Shiori のファイルが使用中です。タスクトレイから Shiori を終了し、同じインストーラーをもう一度実行してください。"
LangString SHIORI_UNKNOWN 1033 "The old installation does not match a supported release. Keep using your existing version. Do not uninstall it, as that may delete personal files."
LangString SHIORI_UNKNOWN 1041 "旧版のファイルが移行対象の配布物と一致しません。今の版を引き続きお使いください。旧版のアンインストールは個人のファイルも削除するおそれがあります。"

!ifndef BUILD_UNINSTALLER
!include "FileFunc.nsh"
; electron-builder stores InstallLocation here, not under the Uninstall key.
; test-scan.nsi overrides the key so it never touches a real installation.
!define /ifndef SHIORI_LEGACY_INSTALL_KEY "Software\fc11dcfd-5d64-5cbf-b27c-f2b7456b5e1f"
; "All users" installs are recorded here instead. The test overrides both.
!define /ifndef SHIORI_LEGACY_MACHINE_ROOT HKLM
!define /ifndef SHIORI_LEGACY_MACHINE_KEY "${SHIORI_LEGACY_INSTALL_KEY}"
!define /ifndef SHIORI_ELEVATE_VERB "runas"
!define /ifndef SHIORI_DEFAULT_LEGACY_DIR "$LOCALAPPDATA\Programs\Shiori"

!define /ifndef SHIORI_USER_V2_KEY "Software\shiori\Shiori"
!define /ifndef SHIORI_MACHINE_V2_KEY "${SHIORI_USER_V2_KEY}"
!define /ifndef SHIORI_MACHINE_UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Shiori"
Var shioriMachineDir
Var shioriWorker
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
  IfFileExists "${SHIORI_DEFAULT_LEGACY_DIR}\Uninstall Shiori.exe" 0 checkAllUsersDir
  StrCpy $shioriLegacyDir "${SHIORI_DEFAULT_LEGACY_DIR}"
  Goto doneLegacyResolve
checkAllUsersDir:
  Call shioriResolveMachineLegacy
doneLegacyResolve:
FunctionEnd

Function shioriResolveMachineLegacy
  StrCpy $shioriLegacyDir ""
  StrCpy $shioriLegacyAllUsers "0"
  ; The old 64-bit installer wrote to the 64-bit registry view.
  SetRegView 64
  ReadRegStr $shioriLegacyDir ${SHIORI_LEGACY_MACHINE_ROOT} "${SHIORI_LEGACY_MACHINE_KEY}" "InstallLocation"
  SetRegView lastused
  ClearErrors
  StrCmp $shioriLegacyDir "" clearLegacyDir
  IfFileExists "$shioriLegacyDir\Uninstall Shiori.exe" 0 clearLegacyDir
  StrCpy $shioriLegacyAllUsers "1"
  Goto machineDone
clearLegacyDir:
  StrCpy $shioriLegacyDir ""
machineDone:
FunctionEnd

; Only a verified HKLM location can enter the shared worker. No path or
; user profile is forwarded across UAC (the approving account may differ).
Function shioriChooseScope
  StrCpy $shioriMachineDir ""
  StrCpy $shioriWorker "0"
  ${GetParameters} $R8
  ClearErrors
  ${GetOptions} $R8 "/SHIORI-MACHINE" $R7
  IfErrors primary
  StrCpy $shioriWorker "1"
  IfSilent 0 badScope
  UserInfo::GetAccountType
  Pop $R8
  StrCmp $R8 "Admin" primary badScope
badScope:
  SetErrorLevel 1
  Quit
primary:
  Call shioriSelectScope
FunctionEnd

Function shioriSelectScope
  StrCpy $shioriMachineDir ""
  StrCmp $shioriWorker "1" machineOnly
  ; An existing private installation takes precedence over a shared one.
  ReadRegStr $R8 HKCU "${SHIORI_USER_V2_KEY}" ""
  StrCmp $R8 "" +2
  IfFileExists "$R8\uninstall.exe" private
  Call shioriResolveLegacyDir
  StrCmp $shioriLegacyAllUsers "1" machineOnly
  StrCmp $shioriLegacyDir "" machineOnly private
machineOnly:
  Call shioriResolveMachineLegacy
  StrCpy $shioriMachineDir $shioriLegacyDir
  StrCmp $shioriMachineDir "" 0 shared
  ReadRegStr $R8 ${SHIORI_LEGACY_MACHINE_ROOT} "${SHIORI_MACHINE_V2_KEY}" ""
  StrCmp $R8 "" private
  IfFileExists "$R8\uninstall.exe" 0 private
  ReadRegStr $R7 ${SHIORI_LEGACY_MACHINE_ROOT} "${SHIORI_MACHINE_UNINST_KEY}" "UninstallString"
  StrCmp $R7 '$\"$R8\uninstall.exe$\"' 0 private
  StrCpy $shioriMachineDir $R8
shared:
  StrCpy $INSTDIR $shioriMachineDir
  SetShellVarContext all
  ClearErrors
  Return
private:
  StrCmp $shioriWorker "1" badScope
  StrCpy $shioriLegacyDir ""
  StrCpy $shioriLegacyAllUsers "0"
  ClearErrors
  Return
badScope:
  SetErrorLevel 1
  Quit
FunctionEnd

!macro shioriDelegateInstall
  StrCmp $shioriMachineDir "" shioriLocal
  !insertmacro shioriCheckOS
  StrCmp $shioriWorker "1" shioriLocal
  ClearErrors
  ExecShellWait "${SHIORI_ELEVATE_VERB}" "$EXEPATH" "/S /SHIORI-MACHINE /NS /UPDATE"
  IfErrors shioriDelegateFailed
  ; ExecShellWait doesn't return an exit code. Check the actual registration,
  ; including removal of the old uninstaller, before reporting success.
  IfFileExists "$INSTDIR\Uninstall Shiori.exe" shioriDelegateFailed
  IfFileExists "$INSTDIR\uninstall.exe" 0 shioriDelegateFailed
  IfFileExists "$INSTDIR\${MAINBINARYNAME}.exe" 0 shioriDelegateFailed
  ReadRegStr $R8 ${SHIORI_LEGACY_MACHINE_ROOT} "${SHIORI_MACHINE_V2_KEY}" ""
  StrCmp $R8 $INSTDIR 0 shioriDelegateFailed
  ReadRegStr $R8 ${SHIORI_LEGACY_MACHINE_ROOT} "${SHIORI_MACHINE_UNINST_KEY}" "DisplayVersion"
  StrCmp $R8 "${VERSION}" 0 shioriDelegateFailed
  StrCpy $NoShortcutMode 1
  Call shioriLegacyRelaunch
  Goto shioriInstalled
shioriDelegateFailed:
  SetErrorLevel 1
  Quit
shioriLocal:
!macroend

!macro shioriCheckOS
  Push $R8
  ReadRegStr $R8 HKLM "Software\Microsoft\Windows NT\CurrentVersion" "CurrentBuildNumber"
  IntCmp $R8 22000 +4 0 +4
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_REQUIRES_11)"
  SetErrorLevel 1
  Quit
  Pop $R8
!macroend

; The template declares CmdLineInstallDir after including this file.
!macro NSIS_HOOK_PREFINISHPAGE
Function shioriPreReinstallCheck
  !insertmacro shioriCheckOS
  StrCmp $shioriMachineDir "" 0 +2
  Call shioriSelectDefault
  Abort
FunctionEnd

Function shioriSelectDefault
  ; Default to the current user's old directory. Respect /D and an existing v2.
  StrCmp $CmdLineInstallDir "" 0 shioriDefaultDone
  IfFileExists "$INSTDIR\uninstall.exe" shioriDefaultDone
  Call shioriResolveLegacyDir
  StrCmp $shioriLegacyDir "" shioriDefaultDone
  StrCmp $shioriLegacyAllUsers "1" shioriDefaultDone
  StrCpy $INSTDIR $shioriLegacyDir
shioriDefaultDone:
  ClearErrors
FunctionEnd
!macroend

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

; Only called for an explicit choice on the interactive finish page.
!macro shioriCreateRequestedLink desktop
  ${IfNot} ${FileExists} "${desktop}\Shiori.lnk"
    CreateShortcut "${desktop}\Shiori.lnk" "$INSTDIR\shiori.exe"
    !ifmacrodef SetLnkAppUserModelId
      !insertmacro SetLnkAppUserModelId "${desktop}\Shiori.lnk"
    !endif
  ${EndIf}
!macroend

!macro shioriHelper
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "/oname=shiori-maintenance.exe" "${MAINBINARYSRCPATH}"
  File "${TAURIDIR}\redist\*.dll"
!macroend

!macro shioriRetarget link
  ; Electron set both the target and the icon. Keep custom icons, arguments
  ; and working directories intact, including on unrelated same-name links.
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
  ${If} $0 P<> 0
    ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
    ${If} $1 P<> 0
      ${IPersistFile::Load} $1 '("${link}",${STGM_READWRITE}).r5'
      ${If} $5 = 0
        ${IShellLink::GetPath} $0 '(.r2,${NSIS_MAX_STRLEN},0,4).r5'
        ${If} $5 = 0
        ${AndIf} $2 == "$shioriLegacyDir\Shiori.exe"
          ${IShellLink::GetIconLocation} $0 '(.r3,${NSIS_MAX_STRLEN},.r4)'
          ${IShellLink::GetWorkingDirectory} $0 '(.r2,${NSIS_MAX_STRLEN})'
          ${IShellLink::SetPath} $0 '(w "$INSTDIR\shiori.exe")'
          ${If} $3 == "$shioriLegacyDir\Shiori.exe"
          ${AndIf} $4 = 0
            ${IShellLink::SetIconLocation} $0 '(w "$INSTDIR\shiori.exe",0)'
          ${EndIf}
          ${If} $2 == $shioriLegacyDir
            ${IShellLink::SetWorkingDirectory} $0 '(w "$INSTDIR")'
          ${EndIf}
          ${IPersistFile::Save} $1 '("${link}",1)'
        ${EndIf}
      ${EndIf}
      ${IUnknown::Release} $1 ""
    ${EndIf}
    ${IUnknown::Release} $0 ""
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro shioriCheckOS
  StrCmp $shioriWorker "1" shioriResolved
  Call shioriResolveLegacyDir
  StrCmp $shioriLegacyAllUsers "1" 0 shioriResolved
  StrCpy $shioriLegacyDir ""
shioriResolved:
  StrCmp $shioriLegacyDir "" shioriReady
  !insertmacro shioriDecideFolder $CmdLineInstallDir
  !insertmacro shioriApplyFolder
  !insertmacro shioriHelper
  SetOutPath "$PLUGINSDIR\payload"
  ClearErrors
  WriteUninstaller "$PLUGINSDIR\payload\uninstall.exe"
  IfErrors shioriUnsafe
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
  StrCmp $R8 3 shioriUnsupported
  StrCmp $R8 4 shioriBusy
  StrCmp $R8 0 0 shioriUnsafe
  StrCpy $NoShortcutMode 1
  ; Files have already been placed with no-clobber semantics. Redirect the
  ; template's relative File commands to our staging folder, not the library.
  SetOutPath "$PLUGINSDIR\payload"
  Goto shioriReady
shioriBusy:
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_BUSY)"
  Goto shioriStop
shioriUnsupported:
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNKNOWN)"
  Goto shioriStop
shioriUnsafe:
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
shioriStop:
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
  ReadRegStr $R8 SHCTX "${SHIORI_LEGACY_INSTALL_KEY}" "InstallLocation"
  StrCmp $R8 $shioriLegacyDir 0 shioriPostInstallStartupDone
  DeleteRegKey SHCTX "${SHIORI_LEGACY_INSTALL_KEY}"
  DeleteRegKey SHCTX "Software\Microsoft\Windows\CurrentVersion\Uninstall\fc11dcfd-5d64-5cbf-b27c-f2b7456b5e1f"
  Goto shioriPostInstallStartupDone
shioriFailedCleanup:
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_UNSAFE_UPDATE)"
  SetErrorLevel 1
  Quit
shioriPostInstallStartupDone:
  StrCmp $shioriWorker "1" +2
  Call shioriLegacyRelaunch
!macroend

!macro shioriRelaunchFunction
Function shioriLegacyRelaunch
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
FunctionEnd
!macroend

LangString SHIORI_REMOVE_FAILED 1033 "Shiori could not finish removing data. Check folder access and try again."
LangString SHIORI_REMOVE_FAILED 1041 "データを削除できませんでした。フォルダーへのアクセスを確認してください。"

; Keep these names in sync with system/startup.rs. The same name may
; belong to a different installation. Never touch StartupApproved.
!define /ifndef SHIORI_RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!macro shioriRemoveLoginEntry name
  ClearErrors
  ReadRegStr $R8 HKCU "${SHIORI_RUN_KEY}" "${name}"
  ${If} $R8 == '"$INSTDIR\shiori.exe" --hidden'
  ${OrIf} $R8 == '"$INSTDIR\shiori.exe"'
  ${OrIf} $R8 == "$INSTDIR\shiori.exe --hidden"
  ${OrIf} $R8 == "$INSTDIR\shiori.exe"
    DeleteRegValue HKCU "${SHIORI_RUN_KEY}" "${name}"
  ${EndIf}
  ClearErrors
!macroend

!macro shioriRemoveLoginEntries
  ${If} $UpdateMode <> 1
    !insertmacro shioriRemoveLoginEntry "Shiori"
    !insertmacro shioriRemoveLoginEntry "com.shiori.app"
    !insertmacro shioriRemoveLoginEntry "electron.app.Shiori"
  ${EndIf}
!macroend

Var shioriRemoveLibrary
Var shioriProfilePending

; Check the result of ExecShellWait immediately, before touching the caller's profile.
!macro shioriRequireMachineRemoval root key binary failure
  IfErrors ${failure}
  IfFileExists "$INSTDIR\uninstall.exe" ${failure}
  IfFileExists "$INSTDIR\${binary}.exe" ${failure}
  ReadRegStr $R8 ${root} "${key}" "UninstallString"
  StrCmp $R8 "" +2
  Goto ${failure}
  ClearErrors
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  StrCpy $shioriProfilePending 0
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
  ${If} $shioriMachineDir == ""
    ExecWait '"$PLUGINSDIR\shiori-maintenance.exe" uninstall "$shioriRemoveLibrary" "$LANGUAGE"' $R8
  ${Else}
    StrCpy $shioriProfilePending 1
    ExecWait '"$PLUGINSDIR\shiori-maintenance.exe" uninstall-prepare "$shioriRemoveLibrary" "$LANGUAGE"' $R8
  ${EndIf}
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
