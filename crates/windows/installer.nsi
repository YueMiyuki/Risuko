Unicode True
SetCompressor /SOLID lzma
RequestExecutionLevel user
AllowSkipFiles off
Name "Risuko @VERSION@"
OutFile "@OUTPUT@"
InstallDir ""
!include MUI2.nsh
!include LogicLib.nsh
!include FileFunc.nsh
@ICONS@
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "TradChinese"

Var CurrentDir
Var LegacyDir
Var PrevDir
Var StagedNewDir
Var ShouldRelaunch

Function .onInit
  StrCpy $ShouldRelaunch "0"
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/RELAUNCH" $1
  IfErrors +2 0
    StrCpy $ShouldRelaunch "1"
  ClearErrors
  ReadRegStr $CurrentDir HKCU "@UNINSTALL_KEY@" "InstallLocation"
  ReadRegStr $PrevDir HKCU "@UNINSTALL_KEY@" "PreviousInstallLocation"
  ReadRegStr $LegacyDir HKCU64 "@LEGACY_KEY@" "InstallLocation"
  StrCmp $LegacyDir "" 0 +2
    ReadRegStr $LegacyDir HKCU32 "@LEGACY_KEY@" "InstallLocation"
  ; Tauri quotes InstallLocation, unlike the GPUI installer
  StrCpy $0 $LegacyDir 1
  StrCmp $0 '"' 0 +2
    StrCpy $LegacyDir $LegacyDir -1 1
  ${If} $LegacyDir != ""
    GetFullPathName $LegacyDir "$LegacyDir"
  ${EndIf}
  ${If} $CurrentDir != ""
    GetFullPathName $CurrentDir "$CurrentDir"
  ${EndIf}
  ${If} $PrevDir != ""
    GetFullPathName $PrevDir "$PrevDir"
    IfFileExists "$PrevDir\Risuko.exe" +2 0
      StrCpy $PrevDir ""
  ${EndIf}
  StrCmp $INSTDIR "" 0 done
  StrCpy $INSTDIR "$CurrentDir"
  StrCmp $INSTDIR "" 0 done
  StrCpy $INSTDIR "$LegacyDir"
  StrCmp $INSTDIR "" 0 done
  StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Risuko"
  done:
FunctionEnd

Section "Install"
  ClearErrors
  StrCpy $StagedNewDir ""
  SetOutPath "$INSTDIR"
  IfErrors failed
  GetFullPathName $INSTDIR "$INSTDIR"
  IfErrors failed
  ${If} $INSTDIR != $CurrentDir
  ${AndIf} $INSTDIR != $LegacyDir
  ${AndIf} $INSTDIR != $PrevDir
    IfFileExists "$INSTDIR\Uninstall.exe" collision
    IfFileExists "$INSTDIR\Risuko.exe" collision
  ${EndIf}
  ${If} $CurrentDir != ""
  ${AndIf} $CurrentDir != $INSTDIR
    IfFileExists "$CurrentDir\Risuko.exe" 0 skip_check_current
    StrCpy $0 "$CurrentDir\Risuko.exe"
    Call CheckWritable
    StrCpy $0 "$CurrentDir\Uninstall.exe"
    Call CheckWritable
    skip_check_current:
  ${EndIf}
  ${If} $PrevDir != ""
  ${AndIf} $PrevDir != $INSTDIR
  ${AndIf} $PrevDir != $CurrentDir
    IfFileExists "$PrevDir\Risuko.exe" 0 skip_check_prev
    StrCpy $0 "$PrevDir\Risuko.exe"
    Call CheckWritable
    StrCpy $0 "$PrevDir\Uninstall.exe"
    Call CheckWritable
    skip_check_prev:
  ${EndIf}
  ${If} $LegacyDir != ""
  ${AndIf} $LegacyDir != $CurrentDir
    IfFileExists "$LegacyDir\Uninstall.exe" +2 0
      IfFileExists "$LegacyDir\Risuko.exe" failed 0
    StrCpy $0 "$LegacyDir\Risuko.exe"
    Call CheckWritable
    StrCpy $0 "$LegacyDir\Uninstall.exe"
    Call CheckWritable
  ${EndIf}
  GetTempFileName $0 "$INSTDIR"
  IfErrors failed
  Delete "$0"
  IfErrors failed
  ${If} $LegacyDir != ""
  ${AndIf} $LegacyDir != $CurrentDir
  ${AndIf} $INSTDIR == $LegacyDir
    Call UninstallLegacy
    IfErrors failed
  ${EndIf}
  ClearErrors
  SetOutPath "$INSTDIR"
  IfErrors failed
  ${If} $INSTDIR != $CurrentDir
  ${AndIf} $INSTDIR != $LegacyDir
  ${AndIf} $INSTDIR != $PrevDir
    StrCpy $StagedNewDir "$INSTDIR"
  ${EndIf}
  ${If} $INSTDIR == $CurrentDir
  ${OrIf} $INSTDIR == $LegacyDir
  ${OrIf} $INSTDIR == $PrevDir
    IfSilent 0 skip_wait_writable
      StrCpy $0 "$INSTDIR\Risuko.exe"
      Call WaitWritableSilent
    skip_wait_writable:
  ${EndIf}
  File "/oname=Risuko.exe" "@BINARY@"
  File "/oname=LICENSE.txt" "@LICENSE@"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  IfErrors failed
  ${If} $LegacyDir != ""
  ${AndIf} $LegacyDir != $CurrentDir
  ${AndIf} $INSTDIR != $LegacyDir
    Call UninstallLegacy
    IfErrors failed
  ${EndIf}
  ClearErrors
  ${If} $CurrentDir != ""
  ${AndIf} $CurrentDir != $INSTDIR
    ${If} $PrevDir == ""
    ${OrIf} $PrevDir == $INSTDIR
      WriteRegStr HKCU "@UNINSTALL_KEY@" "PreviousInstallLocation" "$CurrentDir"
      IfErrors failed
    ${EndIf}
  ${EndIf}
  WriteRegStr HKCU "@UNINSTALL_KEY@" "InstallLocation" "$INSTDIR"
  IfErrors install_loc_failed
  StrCpy $StagedNewDir ""
  ${If} $LegacyDir != ""
    DeleteRegKey HKCU64 "@LEGACY_KEY@"
    DeleteRegKey HKCU32 "@LEGACY_KEY@"
    DeleteRegValue HKCU64 "Software\risuko\Risuko" ""
    DeleteRegValue HKCU32 "Software\risuko\Risuko" ""
    ClearErrors
  ${EndIf}
  WriteRegStr HKCU "@UNINSTALL_KEY@" "DisplayName" "Risuko"
  WriteRegStr HKCU "@UNINSTALL_KEY@" "DisplayVersion" "@VERSION@"
  WriteRegStr HKCU "@UNINSTALL_KEY@" "Publisher" "YueMiyuki"
  WriteRegStr HKCU "@UNINSTALL_KEY@" "DisplayIcon" "$INSTDIR\Risuko.exe"
  WriteRegStr HKCU "@UNINSTALL_KEY@" "UninstallString" "$\"$INSTDIR\Uninstall.exe$\""
  WriteRegStr HKCU "@UNINSTALL_KEY@" "QuietUninstallString" "$\"$INSTDIR\Uninstall.exe$\" /S"
  WriteRegStr HKCU "@UNINSTALL_KEY@" "Architecture" "@ARCH@"
  WriteRegDWORD HKCU "@UNINSTALL_KEY@" "NoModify" 1
  WriteRegDWORD HKCU "@UNINSTALL_KEY@" "NoRepair" 1
  CreateShortcut "$SMPROGRAMS\Risuko.lnk" "$INSTDIR\Risuko.exe"
  WriteRegStr HKCU "@PROTOCOL_KEY@" "" "URL:risuko Protocol"
  WriteRegStr HKCU "@PROTOCOL_KEY@" "URL Protocol" ""
  WriteRegStr HKCU "@PROTOCOL_KEY@\DefaultIcon" "" "$INSTDIR\Risuko.exe,0"
  WriteRegStr HKCU "@PROTOCOL_KEY@\shell\open\command" "" "$\"$INSTDIR\Risuko.exe$\" $\"%1$\""
@EXTRA_PROTOCOLS_INSTALL@
@FILE_ASSOCS_INSTALL@
  IfErrors failed
  ${If} $CurrentDir != ""
  ${AndIf} $CurrentDir != $INSTDIR
    IfFileExists "$CurrentDir\Risuko.exe" 0 skip_retire_current
    ClearErrors
    Delete "$CurrentDir\Risuko.exe"
    IfErrors failed
    Delete "$CurrentDir\Uninstall.exe"
    IfErrors failed
    Delete "$CurrentDir\LICENSE.txt"
    RMDir "$CurrentDir"
    skip_retire_current:
  ${EndIf}
  ${If} $PrevDir != ""
  ${AndIf} $PrevDir != $INSTDIR
  ${AndIf} $PrevDir != $CurrentDir
    IfFileExists "$PrevDir\Risuko.exe" 0 skip_retire_prev
    ClearErrors
    Delete "$PrevDir\Risuko.exe"
    IfErrors failed
    Delete "$PrevDir\Uninstall.exe"
    IfErrors failed
    Delete "$PrevDir\LICENSE.txt"
    RMDir "$PrevDir"
    skip_retire_prev:
  ${EndIf}
  DeleteRegValue HKCU "@UNINSTALL_KEY@" "PreviousInstallLocation"
  ClearErrors
  ${If} $ShouldRelaunch == "1"
    Exec '"$INSTDIR\Risuko.exe"'
  ${EndIf}
  Goto done
  install_loc_failed:
    ${If} $PrevDir == ""
      DeleteRegValue HKCU "@UNINSTALL_KEY@" "PreviousInstallLocation"
    ${ElseIf} $PrevDir == $INSTDIR
      WriteRegStr HKCU "@UNINSTALL_KEY@" "PreviousInstallLocation" "$PrevDir"
    ${EndIf}
    Goto failed
  collision:
    StrCpy $0 "$INSTDIR"
    MessageBox MB_ICONSTOP|MB_OK "$(^CantWrite)$0" /SD IDOK
  failed:
    ${If} $StagedNewDir != ""
      Delete "$StagedNewDir\Risuko.exe"
      Delete "$StagedNewDir\Uninstall.exe"
      Delete "$StagedNewDir\LICENSE.txt"
      RMDir "$StagedNewDir"
    ${EndIf}
    SetErrorLevel 1
    Abort
  done:
SectionEnd

Function UninstallLegacy
  ClearErrors
  IfFileExists "$LegacyDir\Uninstall.exe" 0 check_gone
  ; _?= waits for the uninstaller; silent mode leaves the data-removal checkbox off
  ExecWait '"$LegacyDir\Uninstall.exe" /S _?=$LegacyDir' $1
  IfFileExists "$LegacyDir\Risuko.exe" fail
  StrCpy $StagedNewDir ""
  Delete "$LegacyDir\Uninstall.exe"
  RMDir "$LegacyDir"
  ClearErrors
  Return
  check_gone:
    IfFileExists "$LegacyDir\Risuko.exe" fail
    StrCpy $StagedNewDir ""
    RMDir "$LegacyDir"
    ClearErrors
    Return
  fail:
    SetErrors
FunctionEnd

Function WaitWritableSilent
  IfFileExists "$0" 0 wait_done
  StrCpy $2 0
  wait_loop:
    ClearErrors
    FileOpen $1 "$0" a
    IfErrors wait_retry
    FileClose $1
    Goto wait_done
  wait_retry:
    IntOp $2 $2 + 1
    IntCmp $2 20 wait_done 0 wait_done
    Sleep 250
    Goto wait_loop
  wait_done:
FunctionEnd

Function CheckWritable
  IfFileExists "$0" 0 done
  retry:
    ClearErrors
    FileOpen $1 "$0" a
    IfErrors locked
    FileClose $1
    Goto done
  locked:
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(^FileError_NoIgnore)" /SD IDCANCEL IDRETRY retry
    SetErrorLevel 1
    Abort
  done:
FunctionEnd

Section "Uninstall"
  ReadRegStr $0 HKCU "@UNINSTALL_KEY@" "InstallLocation"
  StrCmp $0 $INSTDIR 0 done
  ClearErrors
  Delete "$INSTDIR\Risuko.exe"
  IfErrors 0 +3
    SetErrorLevel 1
    Abort
  Delete "$INSTDIR\Uninstall.exe"
  Delete "$INSTDIR\LICENSE.txt"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Risuko.lnk"
  DeleteRegKey HKCU "@UNINSTALL_KEY@"
  ReadRegStr $0 HKCU "@PROTOCOL_KEY@\shell\open\command" ""
  StrCmp $0 '$\"$INSTDIR\Risuko.exe$\" $\"%1$\"' 0 skip_risuko_proto
  DeleteRegKey HKCU "@PROTOCOL_KEY@"
  skip_risuko_proto:
@EXTRA_PROTOCOLS_UNINSTALL@
@FILE_ASSOCS_UNINSTALL@
  done:
SectionEnd
