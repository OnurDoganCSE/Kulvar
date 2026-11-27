; Kulvar uninstall: undo what the app changed outside its own folder
; (Discord settings.json key, autostart entry). Runs before files are removed.
!macro NSIS_HOOK_PREUNINSTALL
  ExecWait '"$INSTDIR\kulvar.exe" --cleanup'
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "kulvar"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "discordns"
!macroend
