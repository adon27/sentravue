; Sentravue installer hooks (included by the Tauri NSIS installer).
;
; All Windows accounts that use Sentravue on a computer share one data
; folder, %ProgramData%\Sentravue. It holds the recorder passwords (DPAPI
; machine scope) and the Sentravue user database, so only the local group
; "Sentravue Operators" may use it, plus SYSTEM and Administrators.
;
; On every install or upgrade the installer:
;   1. creates the folder if needed;
;   2. creates the group (needs administrator rights; a per-user install
;      without them skips this) and adds the installing account;
;   3. grants SYSTEM, Administrators, the group and the installing account
;      itself (group membership only takes effect at the next Windows
;      sign-in, the direct entry lets the installing account work at once);
;   4. does the same for the person signed in to Windows. On a desk PC that
;      is often a standard account while an administrator only approves the
;      prompt: the installer then runs as the administrator, and Sentravue
;      refused the very person it was installed for;
;   5. only then removes the old "Authenticated Users" entry, so access is
;      never cut off half-way. Applied even when the folder already exists.
; Another Windows account is admitted by an administrator with:
;   net localgroup "Sentravue Operators" <account> /add
;
; Uninstalling leaves the folder and the group in place: the folder holds
; the database, recordings index, logs and backups.
;
; Upgrading a computer that runs CUL VMS (this project's former name):
;   a. CUL VMS is uninstalled silently. Its uninstaller closes it if it is
;      running and keeps its data; its own hook removes its Run entry.
;   b. %ProgramData%\CUL VMS is renamed to %ProgramData%\Sentravue.
;   c. The group "CUL VMS Operators" is renamed to "Sentravue Operators".
;      Renaming keeps the group's SID, so its members and every permission
;      that names it keep working.
; Each step is skipped when it does not apply or cannot be done (for example
; a per-user install without administrator rights); Sentravue then moves the
; data itself at first start (src-tauri/src/legacy.rs).

!define SENTRAVUE_OLD_UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\CUL VMS"

!macro SENTRAVUE_UNINSTALL_CUL_VMS ROOT
  ReadRegStr $5 ${ROOT} "${SENTRAVUE_OLD_UNINSTKEY}" "UninstallString"
  ReadRegStr $6 ${ROOT} "${SENTRAVUE_OLD_UNINSTKEY}" "InstallLocation"
  ${If} $5 != ""
  ${AndIf} $6 != ""
    ; InstallLocation is stored in quotes.
    StrCpy $7 $6 1
    ${If} $7 == '"'
      StrCpy $6 $6 -1 1
    ${EndIf}
    ClearErrors
    ; _?= makes ExecWait wait for the uninstaller itself to finish.
    ExecWait '$5 /S _?=$6' $7
    ${IfNot} ${Errors}
    ${AndIf} $7 = 0
      Delete "$6\uninstall.exe"
      RMDir "$6"
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ReadEnvStr $0 "ProgramData"
  StrCmp $0 "" 0 +2
    StrCpy $0 "C:\ProgramData"

  ; a. Retire CUL VMS.
  !insertmacro SENTRAVUE_UNINSTALL_CUL_VMS HKCU
  !insertmacro SENTRAVUE_UNINSTALL_CUL_VMS HKLM
  ; b. Take over its data folder.
  ${If} ${FileExists} "$0\CUL VMS\*.*"
  ${AndIfNot} ${FileExists} "$0\Sentravue\*.*"
    Rename "$0\CUL VMS" "$0\Sentravue"
  ${EndIf}
  ; c. Rename its group. 64-bit PowerShell: the LocalAccounts module is not
  ;    available to the 32-bit one that a 32-bit installer would start.
  StrCpy $8 "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  ${If} ${FileExists} "$WINDIR\sysnative\WindowsPowerShell\v1.0\powershell.exe"
    StrCpy $8 "$WINDIR\sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ${EndIf}
  nsExec::ExecToLog `"$8" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$o = Get-LocalGroup -Name 'CUL VMS Operators' -ErrorAction SilentlyContinue; if ($$o -and -not (Get-LocalGroup -Name 'Sentravue Operators' -ErrorAction SilentlyContinue)) { Rename-LocalGroup -InputObject $$o -NewName 'Sentravue Operators' }"`
  Pop $1

  ReadEnvStr $2 "USERNAME"
  ReadEnvStr $3 "USERDOMAIN"
  StrCmp $3 "" 0 +3
    StrCpy $4 "$2"
    Goto +2
    StrCpy $4 "$3\$2"
  CreateDirectory "$0\Sentravue"
  nsExec::ExecToLog '"$SYSDIR\net.exe" localgroup "Sentravue Operators" /add /comment:"May use Sentravue on this computer"'
  Pop $1
  nsExec::ExecToLog '"$SYSDIR\net.exe" localgroup "Sentravue Operators" "$4" /add'
  Pop $1
  nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$0\Sentravue" /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F "$4:(OI)(CI)M" /Q'
  Pop $1
  nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$0\Sentravue" /grant:r "Sentravue Operators:(OI)(CI)M" /Q'
  Pop $1
  Push $1
  ; The owner of the desktop (explorer.exe) in this Windows session, by SID.
  ; None when software deployment runs the installer as SYSTEM.
  nsExec::ExecToLog `"$8" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$s = (Get-Process -Id $$PID).SessionId; Get-CimInstance Win32_Process | Where-Object { $$_.Name -eq 'explorer.exe' -and $$_.SessionId -eq $$s } | ForEach-Object { $$i = (Invoke-CimMethod -InputObject $$_ -MethodName GetOwnerSid).Sid; if ($$i) { Add-LocalGroupMember -Name 'Sentravue Operators' -Member $$i -ErrorAction SilentlyContinue; icacls.exe ($$env:ProgramData + '\Sentravue') /grant:r ('*' + $$i + ':(OI)(CI)M') /Q } }"`
  Pop $9
  Pop $1
  ; Remove the pre-1.0 grant only once the new entries are in place.
  StrCmp $1 "0" 0 sentravue_acl_done
    nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$0\Sentravue" /remove:g *S-1-5-11 /Q'
    Pop $1
  sentravue_acl_done:
!macroend

; Sentravue adds itself to the signed-in user's Run key when the setting
; "Start Sentravue when Windows starts" is on. Remove it for the user who
; uninstalls. Other Windows accounts keep an entry that points to the
; removed program; Windows skips it at sign-in.
!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Sentravue"
!macroend
