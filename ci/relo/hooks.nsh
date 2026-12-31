!include WinVer.nsh

; Relo has no legacy installation to remove. Leave other clients' services,
; shortcuts, registry entries and data directories alone.
!macro NSIS_HOOK_PREINSTALL
  ${IfNot} ${AtLeastWin10}
    MessageBox MB_OK|MB_ICONSTOP "Relo requires Windows 10 or later with the Microsoft Edge WebView2 Runtime."
    Abort
  ${EndIf}
  nsExec::ExecToLog 'sc stop ReloDesktopService'
  Pop $0
  StrCpy $1 0
  relo_wait_service:
    nsExec::Exec 'cmd /C sc query ReloDesktopService | findstr /R /C:"RUNNING" /C:"STOP_PENDING" /C:"START_PENDING"'
    Pop $0
    ${If} $0 == 0
      IntOp $1 $1 + 1
      ${If} $1 < 15
        Sleep 200
        Goto relo_wait_service
      ${EndIf}
    ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  SetRegView 64
  WriteRegStr HKLM "Software\Classes\CLSID\{A2F8B9A4-E96F-4200-B933-AFCC197DD3A7}\InprocServer32" "" "$INSTDIR\camera\kuku_camera.dll"
  WriteRegStr HKLM "Software\Classes\CLSID\{A2F8B9A4-E96F-4200-B933-AFCC197DD3A7}\InprocServer32" "ThreadingModel" "Both"
  SetRegView lastused
  nsExec::ExecToLog '"$INSTDIR\relo-desktop.exe" --ensure-windows-service'
  Pop $0
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  SetRegView 64
  ReadRegStr $0 HKLM "Software\Classes\CLSID\{A2F8B9A4-E96F-4200-B933-AFCC197DD3A7}\InprocServer32" ""
  StrCmp $0 "$INSTDIR\camera\kuku_camera.dll" 0 +2
    DeleteRegKey HKLM "Software\Classes\CLSID\{A2F8B9A4-E96F-4200-B933-AFCC197DD3A7}"
  SetRegView lastused
  nsExec::ExecToLog 'sc stop ReloDesktopService'
  Pop $0
  nsExec::ExecToLog 'sc delete ReloDesktopService'
  Pop $0
!macroend
