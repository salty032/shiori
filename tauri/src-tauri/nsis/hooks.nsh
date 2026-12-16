; Port of app/build/installer.nsh (v1.9.2/v1.9.3 safety guard):
; Stops an upgrade before copying/replacing files if captures or recordings exist inside $INSTDIR
; so updating never deletes user media stored inside the installation directory.
;
; Extensions must stay in lockstep with system/paths.rs (verified by unit test).
LangString SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR 1033 "Captures or recordings are stored in Shiori's installation folder. Updating now would delete them, so the update was stopped.$\r$\n$\r$\nIn Settings > Data, change the save location to a different folder. When you change it, choose $\"Move$\" to move the captures and recordings in the installation folder to the new location too. Then try the update again."
LangString SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR 1041 "Shiori のインストール先に、キャプチャや録画が入っています。このまま更新すると消えてしまうため、更新を中止しました。$\r$\n$\r$\n設定 > データ で、保存先を別のフォルダに変更してください。変更するときに『移動する』を選ぶと、インストール先のキャプチャや録画も新しい保存先へ移ります。そのあと、もう一度更新してください。"

!ifndef BUILD_UNINSTALLER
; Run before MUI_PAGE_WELCOME / PageReinstall so an interactive upgrade aborts
; BEFORE the previous uninstaller executes RMDir /r on $INSTDIR.
Page custom shioriPreReinstallCheck

Function shioriPreReinstallCheck
  StrCmp $INSTDIR "" skipPage
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" noMediaFound
  Pop $R9
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR)"
  Quit
noMediaFound:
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

  StrCmp $INSTDIR "" done
  ClearErrors
  FindFirst $R1 $R2 "$INSTDIR$R0\*.*"
  IfErrors done

  loop:
    StrCmp $R2 "" done
    StrCmp $R2 "." next
    StrCmp $R2 ".." next
    IfFileExists "$INSTDIR$R0\$R2\*.*" isDir isFile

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
    StrCpy $R3 "$INSTDIR$R0\$R2"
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
!endif

!macro NSIS_HOOK_PREINSTALL
  Push $R9
  Push ""
  Call shioriFindMedia
  Pop $R9
  StrCmp $R9 "" shioriCaptureCheckDone
  MessageBox MB_OK|MB_ICONSTOP|MB_TOPMOST "$(SHIORI_CAPTURE_ROOT_IN_INSTALL_DIR)"
  Abort
shioriCaptureCheckDone:
  Pop $R9
!macroend
