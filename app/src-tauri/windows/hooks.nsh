; Biboo Desktop installer hooks (Tauri 2.13.1 NSIS template, see installer.nsi).
;
; These macros are expanded inside the template's sections, where UNINSTKEY,
; MAINBINARYNAME and the template's variables ($UpdateMode, $PassiveMode,
; $DeleteAppDataCheckboxState) are defined.
;
; There is no PREINSTALL or POSTINSTALL hook: stopping Biboo and setting up its stack
; happen in installer.nsi's install section, before any file is written.

!macro NSIS_HOOK_PREUNINSTALL
  ; A real uninstall stops Biboo and takes the stack down before any file is removed.
  ; Containers are removed, data folders are kept. With "Also delete my library"
  ; ticked, images and the library folder go too. If the stack can't be taken down
  ; (Docker unavailable) or Biboo doesn't exit, nothing is removed, and an error report
  ; is saved to the Desktop (BibooSaveReport in installer.nsi).
  ${If} $UpdateMode <> 1
  ${AndIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ${If} $DeleteAppDataCheckboxState = 1
      DetailPrint "Stopping ${PRODUCTNAME} and deleting its library..."
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --stop-stack --purge' $R2
    ${Else}
      DetailPrint "Stopping ${PRODUCTNAME}..."
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --stop-stack' $R2
    ${EndIf}
    ${If} $R2 <> 0
      ${If} $R2 = 2
        StrCpy $R3 "$(bibooUninstallStillRunning)"
      ${ElseIf} $R2 = 3
        StrCpy $R3 "$(bibooUninstallDockerUnavailable)"
      ${Else}
        StrCpy $R3 "$(bibooUninstallFailed)"
      ${EndIf}
      DetailPrint "$R3"
      !insertmacro BibooSaveReport "$INSTDIR\${MAINBINARYNAME}.exe" "$R3"
      DetailPrint "$BibooText"
      ${If} ${Silent}
      ${OrIf} $PassiveMode = 1
        !insertmacro WriteErrorToConsole "$BibooText$\n"
      ${Else}
        MessageBox MB_OK|MB_ICONSTOP "$BibooText"
      ${EndIf}
      SetErrorLevel $R2
      Abort "$R3"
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
