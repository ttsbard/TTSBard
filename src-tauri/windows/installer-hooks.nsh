!include "LogicLib.nsh"
!include "WordFunc.nsh"

; Release toolchain's Microsoft.VCRedistVersion.default.txt
!define TTSBARD_MIN_VC "14.50.35710"
!define TTSBARD_VC_SCRIPT "${__FILEDIR__}\install-vcredist.ps1"

!macro TTSBARD_OFFER_VC
  Push $R0
  Push $R1
  ; Tauri's SetContext already selects the x64 registry view.
  ReadRegDWORD $R0 HKLM "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Installed"
  ${If} $R0 = 1
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64" "Version"
    StrCpy $R1 $R0 1
    ${If} $R1 == "v"
      StrCpy $R0 $R0 "" 1
    ${EndIf}
    ${VersionCompare} "$R0" "${TTSBARD_MIN_VC}" $R1
    ${If} $R1 != 2
      IfFileExists "$WINDIR\Sysnative\msvcp140.dll" ttsbard_vc_done
    ${EndIf}
  ${EndIf}

  MessageBox MB_YESNO|MB_ICONQUESTION "TTSBard requires Microsoft Visual C++ Redistributable (x64). A compatible version was not detected.$\r$\n$\r$\nDownload and install it from Microsoft now? Windows may ask for administrator permission." /SD IDNO IDNO ttsbard_vc_skip
  ttsbard_vc_download:
  DetailPrint "Downloading and verifying Microsoft Visual C++ Redistributable (x64)..."
  InitPluginsDir
  File "/oname=$PLUGINSDIR\install-vcredist.ps1" "${TTSBARD_VC_SCRIPT}"
  nsExec::ExecToStack '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File "$PLUGINSDIR\install-vcredist.ps1"'
  Pop $R0
  Pop $R1
  ${If} $R0 == "0"
    Goto ttsbard_vc_done
  ${ElseIf} $R0 == "3010"
    SetRebootFlag true
    MessageBox MB_OK|MB_ICONINFORMATION "Restart Windows before launching TTSBard to finish installing Microsoft Visual C++." /SD IDOK
    Goto ttsbard_vc_done
  ${EndIf}
  DetailPrint "Microsoft Visual C++ setup failed ($R0): $R1"
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Microsoft Visual C++ setup failed or was cancelled. Retry, or click Cancel to continue without it." /SD IDCANCEL IDRETRY ttsbard_vc_download
  ttsbard_vc_skip:
    MessageBox MB_OK|MB_ICONEXCLAMATION "TTSBard may not start until you install Microsoft Visual C++ Redistributable (x64) from https://aka.ms/vc14/vc_redist.x64.exe" /SD IDOK
  ttsbard_vc_done:
    ClearErrors
    Pop $R1
    Pop $R0
!macroend

; The template checks the same executable name immediately after this hook.
; Give an in-app update time to shut down before that check can force a close.
; The bundled wizard uses English. Literal messages avoid creating a partial
; language table before the template loads its Modern UI language.
!macro NSIS_HOOK_PREINSTALL
  ${If} $UpdateMode = 1
    Push $R0
    Push $R1
    ttsbard_update_retry:
      StrCpy $R1 0
    ttsbard_update_wait:
      !if "${INSTALLMODE}" == "currentUser"
        nsis_tauri_utils::FindProcessCurrentUser "${MAINBINARYNAME}.exe"
      !else
        nsis_tauri_utils::FindProcess "${MAINBINARYNAME}.exe"
      !endif
      Pop $R0
      StrCmp $R0 1 ttsbard_update_ready
      IntOp $R1 $R1 + 1
      ${If} $R1 >= 64
        IfSilent ttsbard_update_abort 0
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "TTSBard is still running. Close it and click Retry, or click Cancel to stop the update." /SD IDCANCEL IDRETRY ttsbard_update_retry IDCANCEL ttsbard_update_abort
        Goto ttsbard_update_abort
      ${EndIf}
      Sleep 250
      Goto ttsbard_update_wait
    ttsbard_update_abort:
      Pop $R1
      Pop $R0
      Abort "The update was cancelled because TTSBard did not close."
    ttsbard_update_ready:
      Pop $R1
      Pop $R0
  ${ElseIf} $PassiveMode <> 1
  ${AndIfNot} ${Silent}
    !if "${ARCH}" == "x64"
      !insertmacro TTSBARD_OFFER_VC
    !endif
  ${EndIf}
!macroend

; Clean up only TTSBard's own per-user autostart entry on full uninstall
; (ROADMAP-150 review 002). The `Run` value is deleted only when it still
; starts with the quoted absolute path of the executable this installer
; installed ($INSTDIR\${MAINBINARYNAME}.exe) and nothing else follows except
; arguments after a space. A value pointing elsewhere (another copy), a missing
; or unreadable one, and an unparsable one all stay untouched: the entry and
; the system StartupApproved choice belong to the user, and unclear ownership
; must never delete it. Updates ($UpdateMode = 1) always preserve both the
; registration and its StartupApproved block state.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Push $R0
    Push $R1
    Push $R2
    Push $R3
    ReadRegStr $R0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "TTSBard"
    ${IfNot} ${Errors}
      ; The app always writes `"$INSTDIR\...\${MAINBINARYNAME}.exe" --autostart`
      ; with a quoted path, so prefix comparison identifies its own entry.
      ; NSIS string comparison is case-insensitive, which absorbs drive-letter
      ; and directory-case differences.
      StrCpy $R1 '"$INSTDIR\${MAINBINARYNAME}.exe"'
      StrLen $R2 $R1
      StrCpy $R3 $R0 $R2 0
      ${If} $R3 == $R1
        ; The remainder must be empty (bare own path) or start with a space
        ; (arguments); anything else means unclear ownership.
        StrCpy $R3 $R0 1 $R2
        ${If} $R3 == " "
        ${OrIf} $R0 == $R1
          DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "TTSBard"
          DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "TTSBard"
        ${EndIf}
      ${EndIf}
    ${EndIf}
    Pop $R3
    Pop $R2
    Pop $R1
    Pop $R0
  ${EndIf}
!macroend
