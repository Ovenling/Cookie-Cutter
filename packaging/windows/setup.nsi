Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
; Cover the shared code and assets in the GUI programs.
SetCompressorDictSize 64
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ing.ovenl.cookie_cutter"
!define NOTIFICATION_KEY "Software\Classes\AppUserModelId\ing.ovenl.cookie_cutter"
!define INSTALL_DIR "$LOCALAPPDATA\Programs\Cookie Cutter"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define BACKGROUND_COMMAND '"$INSTDIR\cookie-cutterd.exe" --background'
!define RUN_NAME "Ovenling.CookieCutter"
!define SETTINGS_LINK "$SMPROGRAMS\Cookie Cutter Settings.lnk"
!define MENU "$SMPROGRAMS\Cookie Cutter"

Name "Cookie Cutter"
OutFile "${OUTPUT}"
InstallDir "${INSTALL_DIR}"
BrandingText "Ovenling"
!define MUI_ICON "cookie-cutter.ico"
!define MUI_UNICON "cookie-cutter.ico"
!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "$(DesktopLabel)"
!define MUI_FINISHPAGE_RUN_FUNCTION AddDesktopShortcut
!insertmacro MUI_PAGE_FINISH
!define MUI_UNCONFIRMPAGE
UninstPage custom un.ConfirmRemoval un.ReadRemoval
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Russian"
LangString DesktopLabel ${LANG_ENGLISH} "Add a shortcut to the desktop"
LangString DesktopLabel ${LANG_RUSSIAN} "Добавить ярлык на рабочий стол"

LangString DeleteDataWarning ${LANG_ENGLISH} "This deletes preferences, shortcuts and other data in Cookie Cutter’s app folders. Screenshots saved elsewhere are kept."
LangString DeleteDataWarning ${LANG_RUSSIAN} "Будут удалены настройки, сочетания клавиш и другие данные из папок Cookie Cutter. Снимки экрана в других папках сохранятся."
!macro AppDataFolders
  !insertmacro DeleteAppFolder "$APPDATA" "ing.ovenl.cookie_cutter"
  !insertmacro DeleteAppFolder "$LOCALAPPDATA" "ing.ovenl.cookie_cutter"
!macroend
!include "uninstall-data.nsh"

VIProductVersion "${VERSION}.0"
VIFileVersion "${VERSION}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "Cookie Cutter"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "Ovenling"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "Cookie Cutter Setup"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "Copyright (c) 2026 Yan Li"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"

; A running instance must finish saving before its files can be replaced.
!macro CheckFile FILE
  ${If} ${FileExists} "$INSTDIR\${FILE}"
    ${Do}
      ClearErrors
      FileOpen $0 "$INSTDIR\${FILE}" a
      ${IfNot} ${Errors}
        FileClose $0
        ${ExitDo}
      ${EndIf}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Finish editing and close Cookie Cutter windows before continuing." /SD IDCANCEL IDRETRY +3
      SetErrorLevel 2
      Abort
    ${Loop}
  ${EndIf}
!macroend

!macro CheckPayload
  ; Never interrupt an open edit or an unsaved settings window.
  !insertmacro CheckFile "cookie-cutter-settings.exe"
  !insertmacro CheckFile "cookie_cutter_windows.dll"
  !insertmacro CheckFile "cookie-cutter-editor.exe"
  !insertmacro CheckFile "cookie-cutter.exe"
  ${If} ${FileExists} "$INSTDIR\cookie-cutterd.exe"
    ClearErrors
    ExecWait '"$INSTDIR\cookie-cutterd.exe" --quit-if-idle' $0
    ${If} ${Errors}
    ${OrIf} $0 != 0
      MessageBox MB_ICONSTOP "Cannot stop Cookie Cutter. Close it and try again." /SD IDOK
      SetErrorLevel 3
      Abort
    ${EndIf}
  ${EndIf}
  !insertmacro CheckFile "cookie-cutterd.exe"
!macroend

; Preserve pre-existing shortcuts and ones the user replaces after setup.
!macro Shortcut KEY PATH TARGET ARGS
  ${IfNot} ${FileExists} "${PATH}"
    ClearErrors
    CreateShortcut "${PATH}" "$INSTDIR\${TARGET}" "${ARGS}"
    ${IfNot} ${Errors}
      GetFileTime "${PATH}" $0 $1
      WriteRegStr HKCU "${UNINSTALL_KEY}" "${KEY}" "$0.$1"
    ${EndIf}
  ${EndIf}
!macroend

!macro RemoveShortcut KEY PATH
  ${If} ${FileExists} "${PATH}"
    ReadRegStr $2 HKCU "${UNINSTALL_KEY}" "${KEY}"
    GetFileTime "${PATH}" $0 $1
    ${If} $2 == "$0.$1"
      Delete "${PATH}"
    ${EndIf}
  ${EndIf}
!macroend

Section "Cookie Cutter" Application
  !insertmacro CheckPayload
  SetOutPath "$INSTDIR"
  File "${BIN}/cookie-cutter.exe"
  File "${BIN}/cookie-cutterd.exe"
  File "${BIN}/cookie-cutter-editor.exe"
  File "${BIN}/cookie-cutter-settings.exe"
  File "${BIN}/cookie_cutter_windows.dll"
  File "../../assets/icons/128x128/cookie-cutter.png"
  File "../../LICENSE"
  File "${NOTICES}"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Cookie Cutter"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "Ovenling"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\cookie-cutterd.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  WriteRegStr HKCU "${NOTIFICATION_KEY}" "DisplayName" "Cookie Cutter"
  WriteRegStr HKCU "${NOTIFICATION_KEY}" "IconUri" "$INSTDIR\cookie-cutter.png"
  WriteRegDWORD HKCU "${NOTIFICATION_KEY}" "ShowInSettings" 1
  ; Retire only links whose ownership timestamps still match.
  !insertmacro RemoveShortcut "DesktopShortcut" "$DESKTOP\Cookie Cutter.lnk"
  !insertmacro RemoveShortcut "StartShortcut" "${MENU}\Cookie Cutter.lnk"
  !insertmacro RemoveShortcut "SettingsShortcut" "${MENU}\Cookie Cutter Settings.lnk"
  !insertmacro RemoveShortcut "StopShortcut" "${MENU}\Stop Cookie Cutter.lnk"
  RMDir "${MENU}"
  !insertmacro Shortcut "SettingsLink" "${SETTINGS_LINK}" "cookie-cutter-settings.exe" ""
  ClearErrors
  WriteRegStr HKCU "${RUN_KEY}" "${RUN_NAME}" '${BACKGROUND_COMMAND}'
  ${If} ${Errors}
    MessageBox MB_ICONEXCLAMATION "Could not enable automatic startup." /SD IDOK
    SetErrorLevel 3
  ${EndIf}
  ${If} ${Silent}
    Call AddDesktopShortcut
  ${Else}
    ; Run registration only applies at the next sign-in.
    ClearErrors
    Exec '${BACKGROUND_COMMAND}'
    ${If} ${Errors}
      MessageBox MB_ICONEXCLAMATION "Could not start Cookie Cutter in the background. Sign out and back in to retry."
      SetErrorLevel 3
    ${EndIf}
  ${EndIf}
SectionEnd

Function AddDesktopShortcut
  !insertmacro Shortcut "DesktopShortcut" "$DESKTOP\Cookie Cutter.lnk" "cookie-cutter-settings.exe" ""
FunctionEnd

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Cookie Cutter requires 64-bit Windows." /SD IDOK
    Abort
  ${EndIf}
  SetShellVarContext current
  SetRegView 64
  StrCpy $INSTDIR "${INSTALL_DIR}"
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 == "$INSTDIR"
    Return
  ${EndIf}
  ${If} $0 != ""
  ${OrIf} ${FileExists} "$INSTDIR\*.*"
    MessageBox MB_ICONSTOP "A different installation or folder already exists. Move it before installing Cookie Cutter." /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
FunctionEnd

Section "Uninstall"
  SetShellVarContext current
  SetRegView 64
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 != "$INSTDIR"
  ${OrIf} $0 != "${INSTALL_DIR}"
    MessageBox MB_ICONSTOP "This installation does not belong to the current user." /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
  !insertmacro CheckPayload
  Call un.RemoveAppData
  !insertmacro RemoveShortcut "DesktopShortcut" "$DESKTOP\Cookie Cutter.lnk"
  !insertmacro RemoveShortcut "SettingsLink" "${SETTINGS_LINK}"
  ReadRegStr $1 HKCU "${RUN_KEY}" "${RUN_NAME}"
  ${If} $1 == '${BACKGROUND_COMMAND}'
    DeleteRegValue HKCU "${RUN_KEY}" "${RUN_NAME}"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  ReadRegStr $0 HKCU "${NOTIFICATION_KEY}" "IconUri"
  ${If} $0 == "$INSTDIR\cookie-cutter.png"
    DeleteRegKey HKCU "${NOTIFICATION_KEY}"
  ${EndIf}
  Delete "$INSTDIR\cookie-cutter.png"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\cookie-cutter.exe"
  Delete "$INSTDIR\cookie-cutterd.exe"
  Delete "$INSTDIR\cookie-cutter-editor.exe"
  Delete "$INSTDIR\cookie-cutter-settings.exe"
  Delete "$INSTDIR\cookie_cutter_windows.dll"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
