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

!macro assertScan expected code
  Push ""
  Call shioriFindMedia
  Pop $0
  StrCmp $0 "${expected}" +3
  SetErrorLevel ${code}
  Quit
!macroend

Function checkWait
  !insertmacro shioriWaitForLegacy waited stopped
  waited:
    Push "ok"
    Return
  stopped:
    Push "blocked"
FunctionEnd

Function checkWaitAllUsers
  !insertmacro shioriWaitForLegacyAllUsers waited stopped declined
  waited:
    Push "ok"
    Return
  stopped:
    Push "blocked"
    Return
  declined:
    Push "declined"
FunctionEnd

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

!macro testWait folder expected code
  StrCpy $shioriLegacyDir "$PLUGINSDIR\旧版 テスト ${folder}"
  CreateDirectory "$shioriLegacyDir"
  WriteUninstaller "$shioriLegacyDir\Uninstall Shiori.exe"
  FileOpen $1 "$shioriLegacyDir\fixture-${folder}" w
  FileClose $1
  Call checkWait
  Pop $0
  StrCmp $0 "${expected}" 0 +2
  IfFileExists "$shioriLegacyDir\finished" +3
  SetErrorLevel ${code}
  Quit
!macroend

Section
  InitPluginsDir
  StrCpy $shioriScanBase "$PLUGINSDIR\test"
  !insertmacro assertScan "!unsafe" 10
  CreateDirectory "$shioriScanBase\resources\extension"
  CreateDirectory "$shioriScanBase\extension\画像"
  FileOpen $1 "$shioriScanBase\resources\extension\icon128.png" w
  FileClose $1
  !insertmacro assertScan "" 11
  FileOpen $1 "$shioriScanBase\extension\画像\cap_test.WEBM" w
  FileClose $1
  !insertmacro assertScan "$shioriScanBase\extension\画像\cap_test.WEBM" 12
  StrCpy $shioriScanBase "$PLUGINSDIR\legacy"
  CreateDirectory "$shioriScanBase"
  FileOpen $1 "$shioriScanBase\Shiori.db" w
  FileClose $1
  !insertmacro assertScan "!unsafe" 13
  !insertmacro testWait success ok 20
  !insertmacro testWait error blocked 21
  !insertmacro testWait leftover blocked 22
  ; A custom install folder is found through its record.
  StrCpy $2 "$PLUGINSDIR\旧版 テスト success"
  WriteRegStr HKCU "${SHIORI_LEGACY_INSTALL_KEY}" "InstallLocation" "$2"
  Call shioriResolveLegacyDir
  StrCpy $3 $shioriLegacyDir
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
  Delete "$2\finished"
  StrCpy $shioriLegacyDir $2
  Call checkWaitAllUsers
  Pop $0
  StrCmp $0 "ok" 0 +2
  IfFileExists "$2\finished" +3
  SetErrorLevel 33
  Quit
  StrCpy $shioriLegacyDir "$PLUGINSDIR\旧版 テスト leftover"
  Call checkWaitAllUsers
  Pop $0
  StrCmp $0 "blocked" +3
  SetErrorLevel 34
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

  ; Shortcuts (and the taskbar pin) stay only when the folder stays and the old
  ; uninstaller knows the flag.
  StrCpy $shioriShortcutFlag "stale"
  !insertmacro testFolder "$2" "" 0 "$2" 46
  StrCmp $shioriShortcutFlag "" +3
  SetErrorLevel 47
  Quit
  Delete "$2\finished"
  Call checkWait
  Pop $0
  IfFileExists "$2\kept-shortcuts" 0 +3
  SetErrorLevel 48
  Quit
  WriteRegStr HKCU "${SHIORI_LEGACY_INSTALL_KEY}" "KeepShortcuts" "true"
  !insertmacro testFolder "$PLUGINSDIR\installed" "" 0 "$PLUGINSDIR\installed" 49
  StrCpy $5 $shioriShortcutFlag
  !insertmacro testFolder "$2" "" 0 "$2" 50
  DeleteRegKey HKCU "${SHIORI_LEGACY_INSTALL_KEY}"
  StrCmp $5 "" +3
  SetErrorLevel 51
  Quit
  Call checkWait
  Pop $0
  IfFileExists "$2\kept-shortcuts" +3
  SetErrorLevel 52
  Quit
  SetErrorLevel 0
SectionEnd

Section "Uninstall"
  ; No deletion or system changes. A marker proves we waited for the actual
  ; process and that _?= selected the right folder despite spaces and Unicode.
  IfFileExists "$INSTDIR\fixture-success" run
  IfFileExists "$INSTDIR\fixture-error" run
  IfFileExists "$INSTDIR\fixture-leftover" run
  SetErrorLevel 91
  Quit
  run:
    Sleep 100
    FileOpen $1 "$INSTDIR\finished" w
    FileClose $1
    ${GetParameters} $0
    ClearErrors
    ${GetOptions} $0 "--keep-shortcuts" $1
    IfErrors +3
    FileOpen $1 "$INSTDIR\kept-shortcuts" w
    FileClose $1
    IfFileExists "$INSTDIR\fixture-error" failed
    IfFileExists "$INSTDIR\fixture-leftover" 0 done
    FileOpen $1 "$INSTDIR\Shiori.exe" w
    FileClose $1
  done:
    SetErrorLevel 0
    Quit
  failed:
    SetErrorLevel 42
SectionEnd
