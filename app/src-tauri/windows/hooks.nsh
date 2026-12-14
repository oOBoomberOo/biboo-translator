; Biboo Desktop installer hooks (Tauri 2.13.1 NSIS template, see installer.nsi).
;
; These macros are expanded inside the template's sections, where UNINSTKEY,
; MAINBINARYNAME and the template's variables ($UpdateMode,
; $DeleteAppDataCheckboxState) are defined.

!macro NSIS_HOOK_PREINSTALL
  ; Ask a running Biboo to pause translation after the current page and exit.
  ; The app waits for the tray instance itself (at most 60 s), so the template's
  ; force-close that follows finds nothing to kill.
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    DetailPrint "Stopping ${PRODUCTNAME}..."
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --quit-for-update' $R2
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; A real uninstall (not the uninstall step of an update) stops the stack.
  ; Containers are removed, data folders are kept. With "Also delete my library"
  ; ticked, images and the library folder go too.
  ${If} $UpdateMode <> 1
  ${AndIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ${If} $DeleteAppDataCheckboxState = 1
      DetailPrint "Stopping ${PRODUCTNAME} and deleting its library..."
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --stop-stack --purge' $R2
    ${Else}
      DetailPrint "Stopping ${PRODUCTNAME}..."
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --stop-stack' $R2
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; The library lives in %LOCALAPPDATA%\BibooDesktop, outside the app-data folder
  ; the template deletes, so it survives an uninstall unless the box was ticked.
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    SetShellVarContext current
    RmDir /r "$LOCALAPPDATA\BibooDesktop"
  ${EndIf}
!macroend
