; CUL VMS installer hooks (included by the Tauri NSIS installer).
;
; All Windows accounts on a computer share one data folder,
; %ProgramData%\CUL VMS. The installer creates it, if it does not exist yet,
; with explicit permissions: SYSTEM and Administrators full control,
; signed-in users read and write, no inherited entries. Only the folder's
; owner can change these later, so it is done here, at creation. CUL VMS
; applies the same permissions itself if it has to create the folder.
;
; Uninstalling leaves the folder in place: it holds the database,
; recordings index, logs and backups.

!macro NSIS_HOOK_POSTINSTALL
  ReadEnvStr $0 "ProgramData"
  StrCmp $0 "" 0 +2
    StrCpy $0 "C:\ProgramData"
  IfFileExists "$0\CUL VMS\*.*" culvms_data_ready
    CreateDirectory "$0\CUL VMS"
    nsExec::ExecToLog '"$SYSDIR\icacls.exe" "$0\CUL VMS" /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F *S-1-5-11:(OI)(CI)M /Q'
    Pop $1
  culvms_data_ready:
!macroend

; CUL VMS adds itself to the signed-in user's Run key when the setting
; "Start CUL VMS when Windows starts" is on. Remove it for the user who
; uninstalls. Other Windows accounts keep an entry that points to the
; removed program; Windows skips it at sign-in.
!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "CUL VMS"
!macroend
