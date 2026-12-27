; The Windows installer, made by scripts/package-windows. It installs for this person alone, so it never asks for an
; administrator. `/S` runs it unseen, as the updater does.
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
!define MUI_INSTFILESPAGE_FINISHHEADER_TEXT "Sanguine is installed"
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "Sanguine is installed"
!define MUI_FINISHPAGE_TEXT "You can open it from the Start menu."
!define MUI_FINISHPAGE_BUTTON "Close"
!define MUI_FINISHPAGE_RUN "$INSTDIR\sanguine.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open Sanguine"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; What a failed run leaves is the version that was there. Unseen, the exit code says so.
!macro Refuse words
  MessageBox MB_OK|MB_ICONEXCLAMATION "${words}" /SD IDOK
  SetErrorLevel 2
  Quit
!macroend

; Says this over the bar, and not each file and folder.
!macro Only words
  SetDetailsPrint textonly
  DetailPrint "${words}"
  SetDetailsPrint none
!macroend

; Answers in $0 whether a program in the folder still runs, as Windows lets nobody write to it then.
!macro Running un
Function ${un}Running
  StrCpy $0 0
  ${For} $1 1 2
    StrCpy $2 "$INSTDIR\sanguine.exe"
    ${If} $1 = 2
      StrCpy $2 "$INSTDIR\sanguine-engine.exe"
    ${EndIf}
    ${If} ${FileExists} $2
      ClearErrors
      FileOpen $3 $2 a
      ${If} ${Errors}
        StrCpy $0 1
      ${Else}
        FileClose $3
      ${EndIf}
    ${EndIf}
  ${Next}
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
!insertmacro Running ""
!insertmacro Running "un."

Function .onInit
  ; Always here, whatever the command line says: all of it is replaced by an update and removed at the end.
  StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Sanguine"
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    !insertmacro Refuse "Sanguine needs 64-bit Windows 10 or 11."
  ${EndIf}
FunctionEnd

Section
  !insertmacro Only "Installing Sanguine"
  ; The new version is complete beside the old one before that is touched.
  RMDir /r "$INSTDIR.new"
  SetOutPath "$INSTDIR.new"
  ClearErrors
  File /r "${SOURCE}/*"
  WriteUninstaller "$INSTDIR.new\uninstall.exe"
  SetOutPath "$TEMP"
  ${If} ${Errors}
    RMDir /r "$INSTDIR.new"
    !insertmacro Refuse "Sanguine couldn't be installed. Free up some disk space, then try again."
  ${EndIf}
  Call CloseSanguine
  RMDir /r "$INSTDIR.old"
  ClearErrors
  ${If} ${FileExists} "$INSTDIR\*"
    Rename "$INSTDIR" "$INSTDIR.old"
  ${EndIf}
  ${IfNot} ${Errors}
    Rename "$INSTDIR.new" "$INSTDIR"
    ${If} ${Errors}
      Rename "$INSTDIR.old" "$INSTDIR"
      SetErrors
    ${EndIf}
  ${EndIf}
  ${If} ${Errors}
    RMDir /r "$INSTDIR.new"
    !insertmacro Refuse "Sanguine's folder is in use. Close other windows that show it, then try again."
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
SectionEnd

Var Everything

Function un.onInit
  StrCpy $INSTDIR "$LOCALAPPDATA\Programs\Sanguine"
  StrCpy $Everything 0
  MessageBox MB_YESNOCANCEL|MB_ICONQUESTION|MB_DEFBUTTON2 "Also delete your login, settings and saved songs from this computer?" /SD IDNO IDNO keep IDYES all
  Quit
  all:
  StrCpy $Everything 1
  keep:
FunctionEnd

Section Uninstall
  !insertmacro Only "Uninstalling Sanguine"
  Call un.CloseSanguine
  SetOutPath "$TEMP"
  Delete "$SMPROGRAMS\Sanguine.lnk"
  RMDir /r "$INSTDIR"
  RMDir /r "$INSTDIR.old"
  RMDir /r "$INSTDIR.new"
  ; Spotify's player is downloaded again when it is needed. The login stays unless the person said otherwise.
  RMDir /r "$LOCALAPPDATA\Sanguine\soloist\bin"
  ${If} $Everything = 1
    RMDir /r "$LOCALAPPDATA\Sanguine"
  ${EndIf}
  DeleteRegKey HKCU "${ENTRY}"
SectionEnd
