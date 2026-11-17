; CUL VMS installer hooks (included by the Tauri NSIS installer).
;
; All Windows accounts that use CUL VMS on a computer share one data
; folder, %ProgramData%\CUL VMS. It holds the recorder passwords (DPAPI
; machine scope) and the CUL VMS user database, so only the local group
; "CUL VMS Operators" may use it, plus SYSTEM and Administrators (audit
; lead culvms:programdata-acl-authenticated-users-modify, SEC-03, OPS-11).
;
; On every install or upgrade the installer:
;   1. creates the folder if needed;
;   2. creates the group (needs administrator rights; a per-user install
;      without them skips this) and adds the installing account;
;   3. grants SYSTEM, Administrators, the group and the installing account
;      itself (group membership only takes effect at the next Windows
;      sign-in, the direct entry lets the installing account work at once);
;   4. only then removes the old "Authenticated Users" entry, so access is
;      never cut off half-way. Applied even when the folder already exists.
; Another Windows account is admitted by an administrator with:
;   net localgroup "CUL VMS Operators" <account> /add
;
; Uninstalling leaves the folder and the group in place: the folder holds
; the database, recordings index, logs and backups.

!macro NSIS_HOOK_POSTINSTALL
  ReadEnvStr $0 "ProgramData"
  StrCmp $0 "" 0 +2
    StrCpy $0 "C:\ProgramData"
  ReadEnvStr $2 "USERNAME"
  ReadEnvStr $3 "USERDOMAIN"
  StrCmp $3 "" 0 +3
    StrCpy $4 "$2"
    Goto +2
    StrCpy $4 "$3\$2"
  CreateDirectory "$0\CUL VMS"
  nsExec::ExecToLog '"$SYSDIR\net.exe" localgroup "CUL VMS Operators" /add /comment:"May use CUL VMS on this computer"'
  Pop $1
  nsExec::ExecToLog '"$SYSDIR\net.exe" localgroup "CUL VMS Operators" "$4" /add'
  Pop $1
  nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$0\CUL VMS" /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F "$4:(OI)(CI)M" /Q'
  Pop $1
  nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$0\CUL VMS" /grant:r "CUL VMS Operators:(OI)(CI)M" /Q'
  Pop $1
  ; Remove the pre-1.0 grant only once the new entries are in place.
  StrCmp $1 "0" 0 culvms_acl_done
    nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$0\CUL VMS" /remove:g *S-1-5-11 /Q'
    Pop $1
  culvms_acl_done:
!macroend

; CUL VMS adds itself to the signed-in user's Run key when the setting
; "Start CUL VMS when Windows starts" is on. Remove it for the user who
; uninstalls. Other Windows accounts keep an entry that points to the
; removed program; Windows skips it at sign-in.
!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "CUL VMS"
!macroend
