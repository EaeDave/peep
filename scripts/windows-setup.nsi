; Bridge from the old Tauri app to the native one. Its updater downloads this setup through the
; release's latest.json, checks the minisign signature, runs it with /P /UPDATE /R /ARGS ... and
; exits. The flags are ignored: the setup is always silent and opens Peep at the end.
; It installs peep.exe where install.ps1 does, removes the Tauri app (its own uninstaller, silent,
; which keeps app data) and leaves the configuration in %APPDATA%\peep untouched.
; Build: makensis -DVERSION=X.Y.Z -DEXE=/path/to/peep-windows-x86_64.exe -DOUT=/path/to/setup.exe windows-setup.nsi
Unicode true
!include LogicLib.nsh

!ifndef VERSION
  !error "Define VERSION, EXE and OUT."
!endif
!ifndef EXE
  !error "Define VERSION, EXE and OUT."
!endif
!ifndef OUT
  !error "Define VERSION, EXE and OUT."
!endif

Name "Peep"
OutFile "${OUT}"
RequestExecutionLevel user
SilentInstall silent
InstallDir "$LOCALAPPDATA\Programs\Peep"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Peep"
VIAddVersionKey "FileDescription" "Peep setup"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "MIT"

!define TAURI_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Peep"

Section
  ; The old app exits right after starting this setup.
  Sleep 1500

  ; Tauri writes InstallLocation quoted.
  ReadRegStr $0 HKCU "${TAURI_KEY}" "InstallLocation"
  StrCpy $1 $0 1
  ${If} $1 == '"'
    StrCpy $0 $0 "" 1
    StrCpy $0 $0 -1
  ${EndIf}
  ${If} $0 != ""
  ${AndIf} ${FileExists} "$0\uninstall.exe"
    ; _?= keeps the uninstaller in place so ExecWait really waits; silent, it also closes the old app.
    ExecWait '"$0\uninstall.exe" /S _?=$0'
    Delete "$0\uninstall.exe"
    RMDir "$0"
  ${EndIf}

  SetOutPath "$INSTDIR"
  ; A running peep.exe cannot be overwritten, but it can be renamed away.
  Delete "$INSTDIR\peep.old.exe"
  Rename "$INSTDIR\peep.exe" "$INSTDIR\peep.old.exe"
  File "/oname=peep.exe" "${EXE}"
  Delete "$INSTDIR\peep.old.exe"
  CreateShortcut "$SMPROGRAMS\Peep.lnk" "$INSTDIR\peep.exe"
  Exec '"$INSTDIR\peep.exe"'
SectionEnd
