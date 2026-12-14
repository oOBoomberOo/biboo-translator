; Biboo Desktop installer template.
;
; A copy of the stock template of tauri-bundler 2.11.1 (Tauri CLI 2.13.1,
; crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi at tag
; tauri-cli-v2.13.1) with the changes below, each marked "Biboo:" where it is made.
; When the Tauri CLI is updated, diff the new stock template against that tag and
; carry the changes over.
;
; 1. No reinstall page. The stock page pre-selects "Uninstall before installing",
;    which runs the old uninstaller as a real uninstall in the middle of an upgrade
;    (the stack is taken down and "Also delete my library" is offered), and it
;    offers uninstall-then-install when the installed version is newer, which is a
;    downgrade. Here the same or a newer version is always installed in place over
;    the existing one, and the old uninstaller is never run.
; 2. No version comparison anywhere (the stock .onInit refuses downgrades in silent,
;    passive and update mode). Any version installs over any other; the install
;    record in %LOCALAPPDATA%\BibooDesktop\state\install.json says which version set
;    up the stack, and nothing reads it to decide what to do.
; 3. With an existing installation the directory page is skipped, so the new
;    version always replaces the old one instead of landing next to it.
; 4. The install section sets Biboo up before it writes anything: the new Biboo.exe
;    and the stack's build files are extracted to $PLUGINSDIR, then
;      Biboo.exe --preflight        Docker installed and running, Compose v2, free disk
;      Biboo.exe --quit-for-update  a running Biboo is stopped
;      Biboo.exe --provision        the stack is set up, or switched with a backup,
;                                   health check and rollback
;    Only when that succeeded are the app's files, registry values and shortcuts
;    written. On any failure the installer stops with a message and an exit code,
;    nothing of the installation is changed, and a Biboo that was running is started
;    again.
; 5. While Biboo.exe --provision runs, it drives the install page's progress bar and
;    status text itself: an interactive installer passes it the handles of those
;    controls (BibooFindUi). Silent and passive installs pass none.
; 6. Cancel works during --preflight and --provision, the two long steps before
;    anything is installed (BibooAllowCancel, BibooOnCancel, BibooCancelled). The
;    installer owns a named event and passes its name to both steps; a confirmed click
;    sets it through Biboo.exe --cancel-provision. The step stops, removes what it
;    created and exits with 17; the installer then says so and closes, without an
;    error report. --provision turns Cancel off itself once stopping is no longer safe.
Target {{installer_target}}
Unicode {{unicode}}
ManifestDPIAware true
; Add in `dpiAwareness` `PerMonitorV2` to manifest for Windows 10 1607+ (note this should not affect lower versions since they should be able to ignore this and pick up `dpiAware` `true` set by `ManifestDPIAware true`)
; Currently undocumented on NSIS's website but is in the Docs folder of source tree, see
; https://github.com/kichik/nsis/blob/5fc0b87b819a9eec006df4967d08e522ddd651c9/Docs/src/attributes.but#L286-L300
; https://github.com/tauri-apps/tauri/pull/10106
ManifestDPIAwareness PerMonitorV2

!if "{{compression}}" == "none"
  SetCompress off
!else
  ; Set the compression algorithm. We default to LZMA.
  SetCompressor /SOLID "{{compression}}"
!endif

; Keep above !include to stay ahead of any plugin command
; see https://github.com/tauri-apps/tauri/pull/15422#discussion_r3289239624
{{#if signed_plugins_path}}
!addplugindir "{{signed_plugins_path}}"
{{else}}
{{#each additional_plugins_paths}}
!addplugindir "{{this}}"
{{/each}}
{{/if}}

!include MUI2.nsh
!include FileFunc.nsh
!include x64.nsh
!include WordFunc.nsh
!include "FileAssociation.nsh"
!include "Win\COM.nsh"
!include "Win\Propkey.nsh"
!include "Win\RestartManager.nsh"
; Biboo: the stock template declares StrCase and StrLoc here for pages\reinstall.nsh,
; which is not included.

; The tauri directory, i.e. the one holding `tauri.conf.json`. Defined here
; rather than with the other defines below because the installer hooks are
; included on the next line and a hook can only use what is already defined,
; and pointing at a file kept next to the config is what a hook needs it for:
;   !define MUI_UNICON "${TAURIDIR}\nsis\uninstall.ico"
{{#if tauri_dir}}
!define TAURIDIR "{{tauri_dir}}"
{{/if}}

{{#if installer_hooks}}
!include "{{installer_hooks}}"
{{/if}}

!define MANUFACTURER "{{manufacturer}}"
!define PRODUCTNAME "{{product_name}}"
!define VERSION "{{version}}"
!define VERSIONWITHBUILD "{{version_with_build}}"
!define HOMEPAGE "{{homepage}}"
!define INSTALLMODE "{{install_mode}}"
!define LICENSE "{{license}}"
!define INSTALLERICON "{{installer_icon}}"
!define SIDEBARIMAGE "{{sidebar_image}}"
!define HEADERIMAGE "{{header_image}}"
!define UNINSTALLERICON "{{uninstaller_icon}}"
!define UNINSTALLERHEADERIMAGE "{{uninstaller_header_image}}"
!define MAINBINARYNAME "{{main_binary_name}}"
!define MAINBINARYSRCPATH "{{main_binary_path}}"
!define BUNDLEID "{{bundle_id}}"
!define COPYRIGHT "{{copyright}}"
!define OUTFILE "{{out_file}}"
!define ARCH "{{arch}}"
!define ALLOWDOWNGRADES "{{allow_downgrades}}"
!define DISPLAYLANGUAGESELECTOR "{{display_language_selector}}"
!define INSTALLWEBVIEW2MODE "{{install_webview2_mode}}"
!define WEBVIEW2INSTALLERARGS "{{webview2_installer_args}}"
!define WEBVIEW2BOOTSTRAPPERPATH "{{webview2_bootstrapper_path}}"
!define WEBVIEW2INSTALLERPATH "{{webview2_installer_path}}"
!define MINIMUMWEBVIEW2VERSION "{{minimum_webview2_version}}"
!define WINDOWSUNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall"
!define UNINSTKEY "${WINDOWSUNINSTKEY}\${PRODUCTNAME}"
!define MANUKEY "Software\${MANUFACTURER}"
!define MANUPRODUCTKEY "${MANUKEY}\${PRODUCTNAME}"
!define UNINSTALLERSIGNCOMMAND "{{uninstaller_sign_cmd}}"
!define ESTIMATEDSIZE "{{estimated_size}}"
!define STARTMENUFOLDER "{{start_menu_folder}}"

# additional plugins
;
; Keep above the includes below, they use plugin commands
!addplugindir "${ADDITIONALPLUGINSPATH}"

; Command line arguments without the executable path
Var InstallerArgs

; Command line flags, set to 1 when the flag was passed to the installer
Var PassiveMode    ; /P
Var UpdateMode     ; /UPDATE
Var NoShortcutMode ; /NS

; Start menu folder picked in the start menu page,
; also used by the uninstaller to find the shortcut to delete
Var AppStartMenuFolder

; Uninstall registry key of a previous WiX installation,
; empty when we are not migrating away from WiX
; Biboo: always empty (there never was a WiX installer); shortcuts.nsh reads it.
Var WixUninstallKey

; Install directory of a previous installation, read from the registry
Var PreviousInstallDir

; Main binary name of a previous installation, read from the registry.
; We used to use the product name as main binary name,
; so this is not necessarily `${MAINBINARYNAME}.exe`
Var OldMainBinaryName

; Install directory passed with `/D=`, empty if there is none.
; Kept because `MULTIUSER_INIT` overwrites $INSTDIR when install mode is `both`
Var CmdLineInstallDir

; Biboo: the stock ExistingVersion and VersionCompareResult variables are not declared;
; nothing compares versions.

; Biboo: the new Biboo.exe extracted to $PLUGINSDIR for the steps before installing,
; and 1 when a running Biboo was stopped for the install (started again on failure).
Var BibooExe
Var BibooWasRunning
; Biboo: the error report saved when the install or uninstall fails (BibooSaveReport),
; and the message shown for the failure.
Var BibooReportCode
Var BibooReportPath
Var BibooReportName
Var BibooReportDir
Var BibooText
; Biboo: the install page's controls and the cancel event of an interactive install
; (BibooFindUi), as arguments for Biboo.exe; empty for silent and passive installs.
Var BibooPage
Var BibooBar
Var BibooStatus
Var BibooCancelButton
Var BibooCancelEvent
Var BibooCancelHandle
Var BibooCancelArg
Var BibooUiArgs
; Biboo: 1 while a step that can be stopped runs, 2 once the installation itself has
; begun, 3 after a confirmed click, otherwise 0; and 1 once the user confirmed a Cancel.
Var BibooCancelable
Var BibooCancelRequested

; Macros and variables only, with no instructions and no dependency on installer
; state, so that they stay safe to include from anywhere in a template
!include "console.nsh"
!include "context.nsh"
!include "dpi.nsh"
!include "process.nsh"
!include "shell.nsh"

; Functions built on top of the macros above
!include "shortcuts.nsh"

Name "${PRODUCTNAME}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"

; We don't actually use this value as default install path,
; it's just for nsis to append the product name folder in the directory selector
; https://nsis.sourceforge.io/Reference/InstallDir
!define PLACEHOLDER_INSTALL_DIR "placeholder\${PRODUCTNAME}"
InstallDir "${PLACEHOLDER_INSTALL_DIR}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${PRODUCTNAME}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

; Uninstaller signing command
!if "${UNINSTALLERSIGNCOMMAND}" != ""
  !uninstfinalize '${UNINSTALLERSIGNCOMMAND}'
!endif

; Handle install mode, `perUser`, `perMachine` or `both`
!if "${INSTALLMODE}" == "perMachine"
  RequestExecutionLevel admin
!endif

!if "${INSTALLMODE}" == "currentUser"
  RequestExecutionLevel user
!endif

!if "${INSTALLMODE}" == "both"
  !define MULTIUSER_MUI
  !define MULTIUSER_INSTALLMODE_INSTDIR "${PRODUCTNAME}"
  !define MULTIUSER_INSTALLMODE_COMMANDLINE
  !if "${ARCH}" == "x64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !else if "${ARCH}" == "arm64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !endif
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_KEY "${UNINSTKEY}"
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_VALUENAME "CurrentUser"
  !define MULTIUSER_INSTALLMODEPAGE_SHOWUSERNAME
  !define MULTIUSER_INSTALLMODE_FUNCTION SetMultiUserInstallLocation
  !define MULTIUSER_EXECUTIONLEVEL Highest
  !include MultiUser.nsh
!endif

; Installer icon, unless an installer hook already defined one
!if "${INSTALLERICON}" != ""
  !ifndef MUI_ICON
    !define MUI_ICON "${INSTALLERICON}"
  !endif
!endif

; Installer sidebar image
!if "${SIDEBARIMAGE}" != ""
  !define MUI_WELCOMEFINISHPAGE_BITMAP "${SIDEBARIMAGE}"
!endif

; Enable header images for installer and uninstaller pages when either image is configured.
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
!else if "${UNINSTALLERHEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
!endif

; Installer header image
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE_BITMAP "${HEADERIMAGE}"
!endif

; Uninstaller header image
!if "${UNINSTALLERHEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE_UNBITMAP "${UNINSTALLERHEADERIMAGE}"
!endif

; Uninstaller icon, unless an installer hook already defined one
!if "${UNINSTALLERICON}" != ""
  !ifndef MUI_UNICON
    !define MUI_UNICON "${UNINSTALLERICON}"
  !endif
!endif

; Biboo: Cancel and the window's X button go through BibooOnCancel (.onUserAbort).
!define MUI_CUSTOMFUNCTION_ABORT BibooOnCancel

; Define registry key to store installer language
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${MANUPRODUCTKEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "Installer Language"

; Installer pages, must be ordered as they appear
; 1. Welcome Page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_WELCOME

; 2. License Page (if defined)
!if "${LICENSE}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MUI_PAGE_LICENSE "${LICENSE}"
!endif

; 3. Install mode (if it is set to `both`)
!if "${INSTALLMODE}" == "both"
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MULTIUSER_PAGE_INSTALLMODE
!endif

; 4. Biboo: no reinstall page (stock: pages\reinstall.nsh, PageReinstall). An existing
;    installation is replaced in place; .onInit refuses a downgrade.

; 5. Choose install directory page
; Biboo: also skipped when an existing installation is being replaced.
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassiveOrReplacing
!insertmacro MUI_PAGE_DIRECTORY

; 6. Start menu shortcut page
!if "${STARTMENUFOLDER}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !define MUI_STARTMENUPAGE_DEFAULTFOLDER "${STARTMENUFOLDER}"
!else
  !define MUI_PAGE_CUSTOMFUNCTION_PRE Skip
!endif
!insertmacro MUI_PAGE_STARTMENU Application $AppStartMenuFolder

; 7. Installation page
!insertmacro MUI_PAGE_INSTFILES

; 8. Finish page
;
; Don't auto jump to finish page after installation page,
; because the installation page has useful info that can be used debug any issues with the installer.
!define MUI_FINISHPAGE_NOAUTOCLOSE
; Use show readme button in the finish page as a button create a desktop shortcut
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateOrUpdateDesktopShortcut
; Show run app after installation.
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION RunMainBinary
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
; Allow hooks to `!undef` or redefine the finish page defines above
!ifmacrodef NSIS_HOOK_PREFINISHPAGE
  !insertmacro NSIS_HOOK_PREFINISHPAGE
!endif
!insertmacro MUI_PAGE_FINISH

Function RunMainBinary
  nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
FunctionEnd

; Uninstaller Pages
; 1. Confirm uninstall page
!include "pages\uninstall-confirm.nsh"
!define MUI_PAGE_CUSTOMFUNCTION_SHOW un.ConfirmShow
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE un.ConfirmLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE un.SkipIfPassive
!insertmacro MUI_UNPAGE_CONFIRM

; 2. Uninstalling Page
!insertmacro MUI_UNPAGE_INSTFILES

;Languages
; PageReinstall reads the misspelled `choowHowToInstall` as a fallback, and makensis warns
; about a language string that is read but never set, so default it to an empty string for
; every language. This runs before the language files are included, so a custom language
; file that only defines the old spelling overrides the default and the fallback shows its
; text. `0` as the language id means the language inserted right above.
; TODO: remove the `choowHowToInstall` fallback in a future major version
{{#each languages}}
!insertmacro MUI_LANGUAGE "{{this}}"
LangString choowHowToInstall 0 ""
{{/each}}
!insertmacro MUI_RESERVEFILE_LANGDLL
{{#each language_files}}
  !include "{{this}}"
{{/each}}

Function .onInit
  ${GetParameters} $InstallerArgs
  ${GetOptions} $InstallerArgs "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}

  ${GetOptions} $InstallerArgs "/NS" $NoShortcutMode
  ${IfNot} ${Errors}
    StrCpy $NoShortcutMode 1
  ${EndIf}

  ${GetOptions} $InstallerArgs "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}

  !if "${DISPLAYLANGUAGESELECTOR}" == "true"
    !insertmacro MUI_LANGDLL_DISPLAY
  !endif

  !insertmacro SetContext

  ; Biboo: never migrating from WiX (see the variable's declaration)
  StrCpy $WixUninstallKey ""

  ${If} $INSTDIR != "${PLACEHOLDER_INSTALL_DIR}"
    ; Remember the install dir passed with `/D=`,
    ; `MULTIUSER_INIT` overwrites $INSTDIR when install mode is `both`
    StrCpy $CmdLineInstallDir $INSTDIR
  ${Else}
    ; Set default install location
    !if "${INSTALLMODE}" == "perMachine"
      ${If} ${RunningX64}
        !if "${ARCH}" == "x64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else if "${ARCH}" == "arm64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else
          StrCpy $INSTDIR "$PROGRAMFILES32\${PRODUCTNAME}"
        !endif
      ${Else}
        StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
      ${EndIf}
    !else if "${INSTALLMODE}" == "currentUser"
      StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
    !endif

    Call RestorePreviousInstallLocation
  ${EndIf}


  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_INIT
  !endif

  ; Biboo: no downgrade check (stock: SemverCompare against DisplayVersion).
FunctionEnd

; Biboo: after a failure, `<exe> --save-report` writes an error report to the Desktop and
; prints its path. $BibooText becomes the failure's sentence and where the report is, or,
; when no report could be saved, the sentence and the log folder. Used by the install
; (BibooStop) and the uninstall (hooks.nsh); `exe` is the Biboo.exe that can run there.
!macro BibooSaveReport exe message
  DetailPrint "$(bibooSavingReport)"
  nsExec::ExecToStack '"${exe}" --save-report'
  Pop $BibooReportCode
  Pop $BibooReportPath
  ${If} $BibooReportCode == 0
  ${AndIf} ${FileExists} "$BibooReportPath"
    ${GetFileName} "$BibooReportPath" $BibooReportName
    ${GetParent} "$BibooReportPath" $BibooReportDir
    ${If} $BibooReportDir == $DESKTOP
      StrCpy $BibooText "${message}  $(bibooReportDesktop)"
    ${Else}
      StrCpy $BibooText "${message}  $(bibooReportSaved)"
    ${EndIf}
  ${Else}
    ; The exe's output is its plain error message here.
    DetailPrint "$(bibooReportFailed)"
    StrCpy $BibooText "${message}$\n$(bibooLogs)"
  ${EndIf}
!macroend

; Biboo: stops the install after a failed step before anything was installed: an error
; report, the message (a box when interactive, the console when silent or passive), the
; step's exit code, and a Biboo that was stopped for the install runs again from the
; files that are still in place.
!macro BibooStop message code
  DetailPrint "${message}"
  !insertmacro BibooSaveReport "$BibooExe" "${message}"
  DetailPrint "$BibooText"
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
    !insertmacro WriteErrorToConsole "$BibooText$\n"
  ${Else}
    MessageBox MB_OK|MB_ICONSTOP "$BibooText"
  ${EndIf}
  ${If} $BibooWasRunning = 1
  ${AndIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "--hidden"
  ${EndIf}
  SetErrorLevel ${code}
  Abort "${message}"
!macroend

; Biboo: an interactive install finds its install page's progress bar (1004) and status
; text (1006) and the window's Cancel button (2), and creates the cancel event (manual
; reset, kept until the installer exits, named after this process so that two
; installers never share one). $BibooUiArgs and $BibooCancelArg carry them to Biboo.exe.
!macro BibooFindUi
  StrCpy $BibooUiArgs ""
  StrCpy $BibooCancelArg ""
  StrCpy $BibooCancelButton 0
  StrCpy $BibooCancelable 0
  StrCpy $BibooCancelRequested 0
  ${IfNot} ${Silent}
  ${AndIf} $PassiveMode <> 1
    FindWindow $BibooPage "#32770" "" $HWNDPARENT
    GetDlgItem $BibooBar $BibooPage 1004
    GetDlgItem $BibooStatus $BibooPage 1006
    GetDlgItem $BibooCancelButton $HWNDPARENT 2
    System::Call 'kernel32::GetCurrentProcessId() i .s'
    Pop $BibooCancelEvent
    StrCpy $BibooCancelEvent "Local\app.biboo.desktop.setup.cancel.$BibooCancelEvent"
    System::Call 'kernel32::CreateEventW(p 0, i 1, i 0, w "$BibooCancelEvent") p .s'
    Pop $BibooCancelHandle
    StrCpy $BibooCancelArg '--cancel-event "$BibooCancelEvent"'
    StrCpy $BibooUiArgs "--ui-progress $BibooBar --ui-status $BibooStatus --ui-cancel $BibooCancelButton $BibooCancelArg"
  ${EndIf}
!macroend

; Biboo: turns the Cancel button on (1) for a step that can be stopped, or off (0).
!macro BibooAllowCancel on
  ${If} $BibooCancelButton <> 0
    StrCpy $BibooCancelable ${on}
    EnableWindow $BibooCancelButton ${on}
  ${EndIf}
!macroend

; Biboo: the step was cancelled and has put everything back. No error report; the
; message, exit code 17, and a Biboo that was stopped for the install runs again.
!macro BibooCancelled
  StrCpy $BibooCancelable 0
  DetailPrint "$(bibooCancelled)"
  ${If} ${Silent}
  ${OrIf} $PassiveMode = 1
    !insertmacro WriteErrorToConsole "$(bibooCancelled)$\n"
  ${Else}
    MessageBox MB_OK|MB_ICONINFORMATION "$(bibooCancelled)"
  ${EndIf}
  ${If} $BibooWasRunning = 1
  ${AndIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "--hidden"
  ${EndIf}
  SetErrorLevel 17
  Quit
!macroend

; Biboo: a click on Cancel or the window's X (.onUserAbort, through
; MUI_CUSTOMFUNCTION_ABORT). Outside the steps that can be stopped it does what the
; stock installer does: close. During one it asks once and then sets the cancel event;
; the installer stays open until the step has stopped and reported it (BibooCancelled).
;
; This runs on the window's thread while the install thread waits for Biboo.exe, so it
; uses only its own variables and built-in instructions: no plugin call and nothing on
; the stack, which the install thread is using.
Function BibooOnCancel
  ${If} $BibooCancelable = 0
    Return
  ${EndIf}
  ${If} $BibooCancelable = 1
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "$(bibooCancelAsk)" IDYES biboo_cancel_confirmed
    Abort
    biboo_cancel_confirmed:
  ${EndIf}
  ; The step may have ended while the question was open.
  ${If} $BibooCancelable = 1
    StrCpy $BibooCancelRequested 1
    StrCpy $BibooCancelable 3
    EnableWindow $BibooCancelButton 0
    SendMessage $BibooStatus ${WM_SETTEXT} 0 "STR:$(bibooCancelling)"
    Exec '"$BibooExe" --cancel-provision $BibooCancelArg'
  ${ElseIf} $BibooCancelable = 2
    MessageBox MB_OK|MB_ICONINFORMATION "$(bibooCancelTooLate)"
  ${EndIf}
  Abort
FunctionEnd

; Sections run in the order they are declared,
; so this has to stay above `Section Install`
!include "webview2.nsh"

; Size of the installation in KB and the amount of files and directories
; it contains, only the size is used but `${GetSize}` needs all three
Var InstalledSize
Var InstalledFileCount
Var InstalledDirCount

Section Install
  ; Biboo: set Biboo up before anything is installed (see 4. at the top). Only
  ; $PLUGINSDIR, which the installer deletes when it exits, is written until the
  ; provisioning succeeded.
  StrCpy $BibooWasRunning 0
  InitPluginsDir
  SetOutPath "$PLUGINSDIR\provision"
  File "/oname=$PLUGINSDIR\provision\${MAINBINARYNAME}.exe" "${MAINBINARYSRCPATH}"
  {{#each resources_dirs}}
    CreateDirectory "$PLUGINSDIR\provision\\{{this}}"
  {{/each}}
  {{#each resources}}
    File /a "/oname={{this.[1]}}" "{{no-escape @key}}"
  {{/each}}
  StrCpy $BibooExe "$PLUGINSDIR\provision\${MAINBINARYNAME}.exe"
  !insertmacro BibooFindUi

  ; Docker installed and running (started and waited for if it is stopped), Compose
  ; v2 and free disk space. Changes nothing. Can be cancelled.
  DetailPrint "$(bibooChecking)"
  !insertmacro BibooAllowCancel 1
  nsExec::ExecToLog '"$BibooExe" --preflight $BibooCancelArg'
  Pop $R0
  !insertmacro BibooAllowCancel 0
  ${If} $R0 == 17
    !insertmacro BibooCancelled
  ${ElseIf} $R0 == 10
    !insertmacro BibooStop "$(bibooDockerUnavailable)" 10
  ${ElseIf} $R0 == 11
    !insertmacro BibooStop "$(bibooNotEnoughDisk)" 11
  ${ElseIf} $R0 != 0
    !insertmacro BibooStop "$(bibooFailed)" 12
  ${EndIf}
  ; A click confirmed just as the checks finished still counts: nothing has changed.
  ${If} $BibooCancelRequested = 1
    !insertmacro BibooCancelled
  ${EndIf}

  ; A running Biboo pauses translation after the current page and exits (the new
  ; exe reaches it through fixed mutex and event names, whatever its version).
  DetailPrint "$(bibooStopping)"
  nsExec::ExecToLog '"$BibooExe" --quit-for-update'
  Pop $R0
  ${If} $R0 == 0
    StrCpy $BibooWasRunning 1
  ${ElseIf} $R0 == 20
    StrCpy $BibooWasRunning 0
  ${Else}
    !insertmacro BibooStop "$(bibooStillRunning)" 15
  ${EndIf}

  ; First install: configure, build and pull images, start, health check, record.
  ; Existing setup: back up, build what changed, switch, health check, and go back to
  ; the previous containers if anything fails. Progress lines go to the details list,
  ; and the progress bar and status text are driven by Biboo.exe. Can be cancelled
  ; until Biboo.exe turns Cancel off (an update's switch, a first install's last step).
  DetailPrint "$(bibooProvisioning)"
  !insertmacro BibooAllowCancel 1
  nsExec::ExecToLog '"$BibooExe" --provision --resources "$PLUGINSDIR\provision\resources\stack" --install-dir "$INSTDIR" $BibooUiArgs'
  Pop $R0
  !insertmacro BibooAllowCancel 0
  ${If} $R0 == 17
    !insertmacro BibooCancelled
  ${ElseIf} $R0 == 10
    !insertmacro BibooStop "$(bibooDockerUnavailable)" 10
  ${ElseIf} $R0 == 11
    !insertmacro BibooStop "$(bibooNotEnoughDisk)" 11
  ${ElseIf} $R0 == 12
    !insertmacro BibooStop "$(bibooFailed)" 12
  ${ElseIf} $R0 == 13
    !insertmacro BibooStop "$(bibooRolledBack)" 13
  ${ElseIf} $R0 == 14
    !insertmacro BibooStop "$(bibooRollbackFailed)" 14
  ${ElseIf} $R0 == 15
    !insertmacro BibooStop "$(bibooStillRunning)" 15
  ${ElseIf} $R0 != 0
    !insertmacro BibooStop "$(bibooFailed)" 12
  ${EndIf}
  ; Biboo is set up. A click that came too late to stop it is answered, not obeyed:
  ; the installation has to match what now runs.
  StrCpy $BibooCancelable 2
  ${If} $BibooCancelRequested = 1
    DetailPrint "$(bibooCancelTooLate)"
  ${EndIf}

  SetOutPath $INSTDIR

  !ifmacrodef NSIS_HOOK_PREINSTALL
    !insertmacro NSIS_HOOK_PREINSTALL
  !endif

  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  ; Copy main executable
  File "${MAINBINARYSRCPATH}"

  ; Copy resources
  {{#each resources_dirs}}
    CreateDirectory "$INSTDIR\\{{this}}"
  {{/each}}
  {{#each resources}}
    File /a "/oname={{this.[1]}}" "{{no-escape @key}}"
  {{/each}}

  ; Copy external binaries
  {{#each binaries}}
    File /a "/oname={{this}}" "{{no-escape @key}}"
  {{/each}}

  ; Create file associations
  {{#each file_associations as |association| ~}}
    {{#each association.ext as |ext| ~}}
      {{#with (association-description association.description ext) as |description| ~}}
         !insertmacro APP_ASSOCIATE "{{ext}}" "{{or association.name ext}}" "{{description}}" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0" "Open with ${PRODUCTNAME}" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
      {{/with}}
    {{/each}}
  {{/each}}

  ; Register deep links
  {{#each deep_link_protocols as |protocol| ~}}
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "URL Protocol" ""
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "" "URL:${BUNDLEID} protocol"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\DefaultIcon" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  {{/each}}

  ; Create uninstaller
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Save $INSTDIR in registry for future installations
  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR

  !if "${INSTALLMODE}" == "both"
    ; Save install mode to be selected by default for the next installation such as updating
    ; or when uninstalling
    WriteRegStr SHCTX "${UNINSTKEY}" $MultiUser.InstallMode 1
  !endif

  ; Remove old main binary if it doesn't match new main binary name
  ReadRegStr $OldMainBinaryName SHCTX "${UNINSTKEY}" "MainBinaryName"
  ${If} $OldMainBinaryName != ""
  ${AndIf} $OldMainBinaryName != "${MAINBINARYNAME}.exe"
    Delete "$INSTDIR\$OldMainBinaryName"
  ${EndIf}

  ; Save current MAINBINARYNAME for future updates
  WriteRegStr SHCTX "${UNINSTKEY}" "MainBinaryName" "${MAINBINARYNAME}.exe"

  ; Registry information for add/remove programs
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr SHCTX "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoModify" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" "1"

  ${GetSize} "$INSTDIR" "/M=uninstall.exe /S=0K /G=0" $InstalledSize $InstalledFileCount $InstalledDirCount
  IntOp $InstalledSize $InstalledSize + ${ESTIMATEDSIZE}
  IntFmt $InstalledSize "0x%08X" $InstalledSize
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" "$InstalledSize"

  !if "${HOMEPAGE}" != ""
    WriteRegStr SHCTX "${UNINSTKEY}" "URLInfoAbout" "${HOMEPAGE}"
    WriteRegStr SHCTX "${UNINSTKEY}" "URLUpdateInfo" "${HOMEPAGE}"
    WriteRegStr SHCTX "${UNINSTKEY}" "HelpLink" "${HOMEPAGE}"
  !endif

  ; Create start menu shortcut
  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
    Call CreateOrUpdateStartMenuShortcut
  !insertmacro MUI_STARTMENU_WRITE_END

  ; Create desktop shortcut for silent and passive installers
  ; because finish page will be skipped
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call CreateOrUpdateDesktopShortcut
  ${EndIf}

  !ifmacrodef NSIS_HOOK_POSTINSTALL
    !insertmacro NSIS_HOOK_POSTINSTALL
  !endif

  ; Biboo: from here the window closes the stock way again.
  StrCpy $BibooCancelable 0

  ; Auto close this page for passive mode
  ${If} $PassiveMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

; Arguments passed with the `/ARGS` flag,
; forwarded to the app when it is started by the installer
Var LaunchArgs

Function .onInstSuccess
  ; Check for `/R` flag only in silent and passive installers because
  ; GUI installer has a toggle for the user to (re)start the app
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    ${GetParameters} $InstallerArgs
    ${GetOptions} $InstallerArgs "/R" $LaunchArgs
    ${IfNot} ${Errors}
      ${GetOptions} $InstallerArgs "/ARGS" $LaunchArgs
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "$LaunchArgs"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function un.onInit
  !insertmacro SetContext

  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_UNINIT
  !endif

  !insertmacro MUI_UNGETLANGUAGE

  ${un.GetParameters} $InstallerArgs
  ${GetOptions} $InstallerArgs "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}

  ${GetOptions} $InstallerArgs "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}

  ; Delete app data without user interaction (e.g. in silent or passive mode),
  ; also pre-checks the `Delete app data` check box in interactive mode
  ${GetOptions} $InstallerArgs "/DELETEAPPDATA" $DeleteAppDataCheckboxState
  ${IfNot} ${Errors}
    StrCpy $DeleteAppDataCheckboxState 1
  ${EndIf}
FunctionEnd

{{#if deep_link_protocols}}
; Command a deep link protocol is registered to open,
; used to check whether the protocol belongs to this app
Var DeepLinkCommand
{{/if}}

Section Uninstall

  !ifmacrodef NSIS_HOOK_PREUNINSTALL
    !insertmacro NSIS_HOOK_PREUNINSTALL
  !endif

  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  ; Delete the app directory and its content from disk
  ; Copy main executable
  Delete "$INSTDIR\${MAINBINARYNAME}.exe"

  ; Delete resources
  {{#each resources}}
    Delete "$INSTDIR\\{{this.[1]}}"
  {{/each}}

  ; Delete external binaries
  {{#each binaries}}
    Delete "$INSTDIR\\{{this}}"
  {{/each}}

  ; Delete app associations
  {{#each file_associations as |association| ~}}
    {{#each association.ext as |ext| ~}}
      !insertmacro APP_UNASSOCIATE "{{ext}}" "{{or association.name ext}}"
    {{/each}}
  {{/each}}

  ; Delete deep links
  {{#each deep_link_protocols as |protocol| ~}}
    ReadRegStr $DeepLinkCommand SHCTX "Software\Classes\\{{protocol}}\shell\open\command" ""
    ${If} $DeepLinkCommand == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
      DeleteRegKey SHCTX "Software\Classes\\{{protocol}}"
    ${EndIf}
  {{/each}}


  ; Delete uninstaller
  Delete "$INSTDIR\uninstall.exe"

  {{#each resources_ancestors}}
  RMDir /REBOOTOK "$INSTDIR\\{{this}}"
  {{/each}}
  RMDir "$INSTDIR"

  ; Remove shortcuts if not updating
  ${If} $UpdateMode <> 1
    !insertmacro DeleteAppUserModelId

    ; Remove start menu shortcut
    !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
    !insertmacro IsShortcutTarget "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $ShortcutTargetMatches
    ${If} $ShortcutTargetMatches = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
      Delete "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
      RMDir "$SMPROGRAMS\$AppStartMenuFolder"
    ${EndIf}
    !insertmacro IsShortcutTarget "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $ShortcutTargetMatches
    ${If} $ShortcutTargetMatches = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk"
      Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    ${EndIf}

    ; Remove desktop shortcuts
    !insertmacro IsShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $ShortcutTargetMatches
    ${If} $ShortcutTargetMatches = 1
      !insertmacro UnpinShortcut "$DESKTOP\${PRODUCTNAME}.lnk"
      Delete "$DESKTOP\${PRODUCTNAME}.lnk"
    ${EndIf}
  ${EndIf}

  ; Remove registry information for add/remove programs
  !if "${INSTALLMODE}" == "both"
    DeleteRegKey SHCTX "${UNINSTKEY}"
  !else if "${INSTALLMODE}" == "perMachine"
    DeleteRegKey HKLM "${UNINSTKEY}"
  !else
    DeleteRegKey HKCU "${UNINSTKEY}"
  !endif

  ; Removes the Autostart entry for ${PRODUCTNAME} from the HKCU Run key if it exists.
  ; This ensures the program does not launch automatically after uninstallation if it exists.
  ; If it doesn't exist, it does nothing.
  ; We do this when not updating (to preserve the registry value on updates)
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
  ${EndIf}

  ; Delete app data if the checkbox is selected
  ; and if not updating
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    ; Clear the install location $INSTDIR from registry
    DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty SHCTX "${MANUKEY}"

    ; Clear the install language from registry
    DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
    DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"

    SetShellVarContext current
    RmDir /r "$APPDATA\${BUNDLEID}"
    RmDir /r "$LOCALAPPDATA\${BUNDLEID}"
  ${EndIf}

  !ifmacrodef NSIS_HOOK_POSTUNINSTALL
    !insertmacro NSIS_HOOK_POSTUNINSTALL
  !endif

  ; Auto close if passive mode or updating
  ${If} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

!if "${INSTALLMODE}" == "both"
Function SetMultiUserInstallLocation
  ; MultiUser defaults to the installer's Program Files folder. Use the app's
  ; architecture when a native x64 installer contains a 32-bit application.
  !if "${ARCH}" == "x86"
    ${If} $MultiUser.InstallMode == "AllUsers"
      StrCpy $INSTDIR "$PROGRAMFILES32\${PRODUCTNAME}"
    ${EndIf}
  !endif

  Call RestorePreviousInstallLocation
FunctionEnd
!endif

Function RestorePreviousInstallLocation
  ; Install dir passed with `/D=` takes precedence
  ${If} $CmdLineInstallDir != ""
    StrCpy $INSTDIR $CmdLineInstallDir
    Return
  ${EndIf}

  Call GetPreviousInstallLocation
  StrCmp $PreviousInstallDir "" +2 0
    StrCpy $INSTDIR $PreviousInstallDir
FunctionEnd

Function GetPreviousInstallLocation
  ; The registered uninstaller path does not depend on the publisher, which may
  ; have changed since the previous installation. Strip its surrounding quotes.
  ReadRegStr $PreviousInstallDir SHCTX "${UNINSTKEY}" "UninstallString"
  StrCpy $PreviousInstallDir $PreviousInstallDir -1 1
  ${GetParent} $PreviousInstallDir $PreviousInstallDir
FunctionEnd

Function Skip
  Abort
FunctionEnd

Function SkipIfPassive
  ${IfThen} $PassiveMode = 1  ${|} Abort ${|}
FunctionEnd
; Biboo: pre function of the directory page. When $INSTDIR is the directory of the
; existing installation (restored in .onInit), the page is not shown.
Function SkipIfPassiveOrReplacing
  ${IfThen} $PassiveMode = 1  ${|} Abort ${|}
  Call GetPreviousInstallLocation
  ${If} $PreviousInstallDir != ""
  ${AndIf} $INSTDIR == $PreviousInstallDir
    Abort
  ${EndIf}
FunctionEnd
Function un.SkipIfPassive
  ${IfThen} $PassiveMode = 1  ${|} Abort ${|}
FunctionEnd
