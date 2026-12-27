; The Windows installer, made by scripts/package-windows. It installs for this person alone, so it never asks for an
; administrator. `/S` runs it unseen.
Unicode true
SetCompressor /SOLID lzma
RequestExecutionLevel user
ManifestDPIAware true
!include MUI2.nsh
!include LogicLib.nsh
!include WinVer.nsh
!include x64.nsh

!define ENTRY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Sanguine"
Name "Sanguine"
Caption "Install Sanguine"
UninstallCaption "Uninstall Sanguine"
OutFile "${OUT}"
BrandingText " "
ShowInstDetails nevershow
ShowUninstDetails nevershow
VIProductVersion "${VERSION}.0"
VIAddVersionKey ProductName "Sanguine"
VIAddVersionKey CompanyName "Sanguine"
VIAddVersionKey FileDescription "Sanguine installer"
VIAddVersionKey FileVersion "${VERSION}"
VIAddVersionKey ProductVersion "${VERSION}"
VIAddVersionKey LegalCopyright ""

!define MUI_ICON "sanguine.ico"
!define MUI_UNICON "sanguine.ico"
!define MUI_WELCOMEFINISHPAGE_BITMAP "installer.bmp"
!define MUI_WELCOMEFINISHPAGE_BITMAP_STRETCH FitControl
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "Sanguine is installed"
!define MUI_FINISHPAGE_TEXT "You can open it from the Start menu."
!define MUI_FINISHPAGE_BUTTON "Close"
!define MUI_FINISHPAGE_RUN "$INSTDIR\sanguine.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open Sanguine"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Ends a run that failed, and leaves the version that was there. Unseen, the exit code says so.
!macro Refuse words
  MessageBox MB_OK|MB_ICONEXCLAMATION "${words}" /SD IDOK
  SetErrorLevel 2
  Quit
!macroend

!macro GiveUp words
  RMDir /r "$INSTDIR.new"
  !insertmacro Refuse "${words}"
!macroend

; Two runs at once would delete each other's files.
!macro OnlyRun
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\SanguineInstaller") p .r9 ?e'
  Pop $0
  ${If} $0 <> 0
    !insertmacro Refuse "Sanguine is being installed or removed already. Wait until that is done, then try again."
  ${EndIf}
!macroend

; For when the work is done, as the last page may stay open for long.
!macro LetOthersRun
  System::Call 'kernel32::CloseHandle(p r9)'
!macroend

; Puts the folder aside, which Windows allows only while nothing in it is in use.
!macro PutAside
  RMDir /r "$INSTDIR.old"
  ClearErrors
  Rename "$INSTDIR" "$INSTDIR.old"
  ${If} ${Errors}
    !insertmacro GiveUp "Sanguine's folder is in use. Close other windows that show it, then try again."
  ${EndIf}
!macroend

; Says this over the bar, and not each file and folder.
!macro Only words
  SetDetailsPrint textonly
  DetailPrint "${words}"
  SetDetailsPrint none
!macroend

; Sets $0 to 1 if this program still runs, as Windows lets nobody write to it then.
!macro IfRuns program
  ${If} ${FileExists} "$INSTDIR\${program}"
    ClearErrors
    FileOpen $3 "$INSTDIR\${program}" a
    ${If} ${Errors}
      StrCpy $0 1
    ${Else}
      FileClose $3
    ${EndIf}
  ${EndIf}
!macroend

!macro Closing un
; Answers in $0 whether anything in the folder still runs.
Function ${un}Running
  StrCpy $0 0
  !insertmacro IfRuns "sanguine.exe"
  !insertmacro IfRuns "sanguine-engine.exe"
FunctionEnd

; Closes the Sanguine of this folder as its close button does, and waits for it and its engine to end.
Function ${un}CloseSanguine
  again:
  Call ${un}Running
  ${If} $0 = 0
    Return
  ${EndIf}
  StrCpy $4 0
  ${Do}
    FindWindow $4 "BloodUiWindowClass" "Sanguine" 0 $4
    ${If} $4 <> 0
      ; Another copy may be open from somewhere else.
      System::Call 'user32::GetWindowThreadProcessId(p r4, *i .r5)'
      System::Call 'kernel32::OpenProcess(i 0x1000, i 0, i r5) p .r6'
      StrCpy $8 ""
      System::Call 'kernel32::QueryFullProcessImageNameW(p r6, i 0, w .r8, *i ${NSIS_MAX_STRLEN})'
      System::Call 'kernel32::CloseHandle(p r6)'
      ${If} $8 == "$INSTDIR\sanguine.exe"
        System::Call 'user32::PostMessageW(p r4, i ${WM_CLOSE}, p 0, p 0)'
      ${EndIf}
    ${EndIf}
  ${LoopUntil} $4 = 0
  ${For} $7 1 60
    Sleep 250
    Call ${un}Running
    ${If} $0 = 0
      Return
    ${EndIf}
  ${Next}
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Sanguine is still open. Close it, then try again." /SD IDCANCEL IDRETRY again
  RMDir /r "$INSTDIR.new"
  SetErrorLevel 2
  Quit
FunctionEnd
!macroend
!insertmacro Closing ""
!insertmacro Closing "un."

Function .onInit
  ; Always here, whatever the command line says: all of it is replaced by an update and removed at the end.
  StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Sanguine"
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    !insertmacro Refuse "Sanguine needs 64-bit Windows 10 or 11."
  ${EndIf}
  !insertmacro OnlyRun
FunctionEnd

; When Windows can't write a file, NSIS ends the run by itself.
Function .onInstFailed
  ; Windows deletes no folder that this program works in.
  SetOutPath "$PROFILE"
  RMDir /r "$INSTDIR.new"
FunctionEnd

Section
  !insertmacro Only "Installing Sanguine"
  ; The new version is complete beside the old one before that is touched.
  RMDir /r "$INSTDIR.new"
  SetOutPath "$INSTDIR.new"
  ClearErrors
  File /r "${SOURCE}/*"
  WriteUninstaller "$INSTDIR.new\uninstall.exe"
  ; Not a folder that has to be moved. Sanguine starts here, too, and what it opens would keep its own folder in use.
  SetOutPath "$PROFILE"
  ${If} ${Errors}
    !insertmacro GiveUp "Sanguine couldn't be installed. Free up some disk space, then try again."
  ${EndIf}
  Call CloseSanguine
  ${If} ${FileExists} "$INSTDIR\*"
    !insertmacro PutAside
  ${EndIf}
  ClearErrors
  Rename "$INSTDIR.new" "$INSTDIR"
  ${If} ${Errors}
    Rename "$INSTDIR.old" "$INSTDIR"
    !insertmacro GiveUp "Sanguine couldn't be installed. Try again."
  ${EndIf}
  RMDir /r "$INSTDIR.old"

  CreateShortcut "$SMPROGRAMS\Sanguine.lnk" "$INSTDIR\sanguine.exe"
  SectionGetSize 0 $0
  WriteRegStr HKCU "${ENTRY}" DisplayName "Sanguine"
  WriteRegStr HKCU "${ENTRY}" DisplayVersion "${VERSION}"
  WriteRegStr HKCU "${ENTRY}" DisplayIcon "$INSTDIR\sanguine.exe"
  WriteRegStr HKCU "${ENTRY}" Publisher "Sanguine"
  WriteRegStr HKCU "${ENTRY}" URLInfoAbout "https://github.com/dtr00/sanguine"
  WriteRegStr HKCU "${ENTRY}" InstallLocation "$INSTDIR"
  WriteRegStr HKCU "${ENTRY}" UninstallString '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${ENTRY}" QuietUninstallString '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${ENTRY}" EstimatedSize $0
  WriteRegDWORD HKCU "${ENTRY}" NoModify 1
  WriteRegDWORD HKCU "${ENTRY}" NoRepair 1
  !insertmacro LetOthersRun
SectionEnd

; What is deleted besides the programs.
Var Unwanted

Function un.onInit
  StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Sanguine"
  !insertmacro OnlyRun
  ; Spotify's player is downloaded again when it is needed.
  StrCpy $Unwanted "$LOCALAPPDATA\Sanguine\soloist\bin"
  MessageBox MB_YESNOCANCEL|MB_ICONQUESTION|MB_DEFBUTTON2 "Also delete your login, settings and saved songs from this computer?" /SD IDNO IDNO keep IDYES all
  Quit
  all:
  StrCpy $Unwanted "$LOCALAPPDATA\Sanguine"
  keep:
FunctionEnd

Section Uninstall
  !insertmacro Only "Uninstalling Sanguine"
  Call un.CloseSanguine
  SetOutPath "$PROFILE"
  ; The programs go last, so that what couldn't be deleted can be tried again.
  ; The engine doesn't wait for Spotify's player to end, and its file can't be deleted until then.
  ${For} $7 1 20
    RMDir /r "$Unwanted"
    ${IfNot} ${FileExists} "$Unwanted\*"
      ${ExitFor}
    ${EndIf}
    Sleep 250
  ${Next}
  ${If} ${FileExists} "$Unwanted\*"
    !insertmacro GiveUp "Some of Sanguine's files are in use. Restart your computer, then try again."
  ${EndIf}
  !insertmacro PutAside
  RMDir /r "$INSTDIR.old"
  RMDir /r "$INSTDIR.new"
  Delete "$SMPROGRAMS\Sanguine.lnk"
  DeleteRegKey HKCU "${ENTRY}"
  !insertmacro LetOthersRun
SectionEnd
