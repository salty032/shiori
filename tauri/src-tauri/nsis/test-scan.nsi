; Standalone regression test. Only the harmless stub below runs in $PLUGINSDIR.
Unicode true
RequestExecutionLevel user
SilentInstall silent
Name "Shiori scan tests"
OutFile "..\target\scan-test.exe"
!define SHIORI_LEGACY_INSTALL_KEY "Software\Shiori-scan-test"
!define SHIORI_LEGACY_MACHINE_ROOT HKCU
!define SHIORI_LEGACY_MACHINE_KEY "Software\Shiori-scan-test-all"
!define SHIORI_USER_V2_KEY "Software\Shiori-scan-test\v2"
!define SHIORI_MACHINE_V2_KEY "Software\Shiori-scan-test-all\v2"
!define SHIORI_MACHINE_UNINST_KEY "Software\Shiori-scan-test-all\uninstall"
!define SHIORI_DEFAULT_LEGACY_DIR "$PLUGINSDIR\empty"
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
  SetRegView 64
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
  StrCmp "$shioriLegacyAllUsers$shioriLegacyDir" "1$2" +3
  SetErrorLevel 32
  Quit
  ; New setup and the elevated child must agree, even when the administrator
  ; has a separate private installation and /D points somewhere else.
  Call shioriChooseScope
  StrCmp "$shioriMachineDir|$INSTDIR" "$2|$2" +3
  SetErrorLevel 50
  Quit
  StrCpy $5 "$PLUGINSDIR\private"
  CreateDirectory "$5"
  FileOpen $1 "$5\uninstall.exe" w
  FileClose $1
  WriteRegStr HKCU "${SHIORI_USER_V2_KEY}" "" "$5"
  SetShellVarContext current
  StrCpy $INSTDIR $5
  Call shioriChooseScope
  StrCmp "$shioriMachineDir|$INSTDIR" "|$5" +3
  SetErrorLevel 51
  Quit
  StrCpy $shioriWorker "1"
  Call shioriSelectScope
  StrCmp "$shioriMachineDir|$INSTDIR" "$2|$2" +3
  SetErrorLevel 52
  Quit
  DeleteRegKey HKCU "${SHIORI_LEGACY_INSTALL_KEY}"
  DeleteRegKey HKCU "${SHIORI_LEGACY_MACHINE_KEY}"
  FileOpen $1 "$2\uninstall.exe" w
  FileClose $1
  WriteRegStr HKCU "${SHIORI_MACHINE_V2_KEY}" "" "$2"
  WriteRegStr HKCU "${SHIORI_MACHINE_UNINST_KEY}" "UninstallString" '$\"$2\uninstall.exe$\"'
  StrCpy $INSTDIR $5
  Call shioriChooseScope
  StrCmp "$shioriMachineDir|$INSTDIR" "$2|$2" +3
  SetErrorLevel 53
  Quit
  WriteRegStr HKCU "${SHIORI_MACHINE_UNINST_KEY}" "UninstallString" '$\"$5\uninstall.exe$\"'
  SetShellVarContext current
  StrCpy $INSTDIR $5
  Call shioriChooseScope
  DeleteRegKey HKCU "${SHIORI_LEGACY_MACHINE_KEY}"
  StrCmp "$shioriMachineDir|$INSTDIR" "|$5" +3
  SetErrorLevel 54
  Quit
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
