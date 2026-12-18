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

  ; Installs from the old .msi are registered by product code, machine-wide: remove them too
  ; (msiexec asks for elevation). The app data in %APPDATA% stays.
  StrCpy $3 0
  ${Do}
    EnumRegKey $4 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall" $3
    ${If} $4 == ""
      ${Break}
    ${EndIf}
    IntOp $3 $3 + 1
    ReadRegStr $5 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$4" "DisplayName"
    ReadRegDWORD $6 HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\$4" "WindowsInstaller"
    ${If} $5 == "Peep"
    ${AndIf} $6 == 1
      ExecShellWait "runas" "msiexec.exe" "/x $4 /passive /norestart"
    ${EndIf}
  ${Loop}

  ; "Start with the system" in the old app: keep the choice, pointing at the new app (same value
  ; name and format as the native app writes).
  ReadRegStr $7 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Peep"
  ${If} $7 != ""
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Peep" '"$INSTDIR\peep.exe" --background'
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
