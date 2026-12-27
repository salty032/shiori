; Standalone regression test. Only the harmless stub below runs in $PLUGINSDIR.
Unicode true
RequestExecutionLevel user
SilentInstall silent
Name "Shiori scan tests"
OutFile "..\target\scan-test.exe"
!define SHIORI_LEGACY_INSTALL_KEY "Software\Shiori-scan-test"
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
