; Standalone regression test. Only the harmless stub below runs in $PLUGINSDIR.
Unicode true
RequestExecutionLevel user
SilentInstall silent
Name "Shiori scan tests"
OutFile "..\target\scan-test.exe"
!define SHIORI_LEGACY_INSTALL_KEY "Software\Shiori-scan-test"
!define SHIORI_LEGACY_MACHINE_ROOT HKCU
!define SHIORI_LEGACY_MACHINE_KEY "Software\Shiori-scan-test-all"
!define SHIORI_ELEVATE_VERB "open" ; no permission prompt in the test
!include "hooks.nsh"
Var CmdLineInstallDir
!insertmacro NSIS_HOOK_PREFINISHPAGE

Function keepFolder
  !insertmacro shioriDecideFolder $4
  !insertmacro shioriApplyFolder
FunctionEnd

; $4 = folder given with /D=
!macro testFolder current requested allUsers expected code
  StrCpy $INSTDIR "${current}"
  StrCpy $4 "${requested}"
  StrCpy $shioriLegacyAllUsers "${allUsers}"
  Call keepFolder
  StrCmp $INSTDIR "${expected}" +3
  SetErrorLevel ${code}
  Quit
!macroend

Section
  InitPluginsDir
  StrCpy $2 "$PLUGINSDIR\旧版 テスト success"
  CreateDirectory "$2"
  FileOpen $1 "$2\Uninstall Shiori.exe" w
  FileClose $1
  WriteRegStr HKCU "${SHIORI_LEGACY_INSTALL_KEY}" "InstallLocation" "$2"
  Call shioriResolveLegacyDir
  StrCpy $3 $shioriLegacyDir
  StrCpy $INSTDIR "$PLUGINSDIR\default"
  StrCpy $CmdLineInstallDir ""
  Call shioriSelectDefault
  StrCmp $INSTDIR $2 +3
  SetErrorLevel 33
  Quit
  StrCpy $INSTDIR "$PLUGINSDIR\requested"
  StrCpy $CmdLineInstallDir $INSTDIR
  Call shioriSelectDefault
  StrCmp $INSTDIR "$PLUGINSDIR\requested" +3
  SetErrorLevel 34
  Quit
  StrCpy $CmdLineInstallDir ""
  StrCpy $INSTDIR "$PLUGINSDIR\v2"
  CreateDirectory $INSTDIR
  FileOpen $1 "$INSTDIR\uninstall.exe" w
  FileClose $1
  Call shioriSelectDefault
  StrCmp $INSTDIR "$PLUGINSDIR\v2" +3
  SetErrorLevel 35
  Quit
  ; A record for a folder without the old uninstaller must be ignored.
  WriteRegStr HKCU "${SHIORI_LEGACY_INSTALL_KEY}" "InstallLocation" "$PLUGINSDIR\missing"
  Call shioriResolveLegacyDir
  DeleteRegKey HKCU "${SHIORI_LEGACY_INSTALL_KEY}"
  StrCmp $3 $2 +3
  SetErrorLevel 30
  Quit
  StrCmp $shioriLegacyDir "$PLUGINSDIR\missing" 0 +3
  SetErrorLevel 31
  Quit
  ; An "all users" record is used only when there is no per-user one.
  WriteRegStr HKCU "${SHIORI_LEGACY_MACHINE_KEY}" "InstallLocation" "$2"
  Call shioriResolveLegacyDir
  DeleteRegKey HKCU "${SHIORI_LEGACY_MACHINE_KEY}"
  ; This PC may really have the old version in the default folder.
  IfFileExists "$LOCALAPPDATA\Programs\Shiori\Uninstall Shiori.exe" allUsersChecked
  StrCmp "$shioriLegacyAllUsers$shioriLegacyDir" "1$2" +3
  SetErrorLevel 32
  Quit
allUsersChecked:
  StrCpy $shioriLegacyDir $2
  CreateDirectory "$PLUGINSDIR\default"
  !insertmacro testFolder "$PLUGINSDIR\default" "" 0 "$2" 40
  IfFileExists "$PLUGINSDIR\default\*.*" 0 +3
  SetErrorLevel 41
  Quit
  !insertmacro testFolder "$PLUGINSDIR\default" "$PLUGINSDIR\default" 0 "$PLUGINSDIR\default" 42
  !insertmacro testFolder "$PLUGINSDIR\default" "" 1 "$PLUGINSDIR\default" 43
  !insertmacro testFolder "$2" "" 0 "$2" 44
  CreateDirectory "$PLUGINSDIR\installed"
  FileOpen $1 "$PLUGINSDIR\installed\uninstall.exe" w
  FileClose $1
  !insertmacro testFolder "$PLUGINSDIR\installed" "" 0 "$PLUGINSDIR\installed" 45

  SetErrorLevel 0
SectionEnd
