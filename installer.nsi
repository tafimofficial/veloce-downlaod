!include "MUI2.nsh"

!define APPNAME "VeloceDM"
!define COMPNAME "VeloceDM"
!define VERSION "1.2.0"
!define EXENAME "VeloceDM.exe"

Name "${APPNAME} ${VERSION}"
OutFile "VeloceDM_1.2.0_Setup.exe"
InstallDir "$PROGRAMFILES64\${APPNAME}"
InstallDirRegKey HKLM "Software\${APPNAME}" "InstallDir"
RequestExecutionLevel admin
SetCompressor zlib

!define MUI_ICON "icons\icon.ico"
!define MUI_UNICON "icons\icon.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXENAME}"
!define MUI_FINISHPAGE_RUN_TEXT "Launch VeloceDM now"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Section "Install VeloceDM" SecMain
  ; Close running instance cleanly before replacing binary
  nsExec::ExecToLog 'taskkill /F /IM "${EXENAME}" /T'

  SetOutPath "$INSTDIR"
  File "VeloceDM.exe"
  File "icons\icon.ico"

  SetOutPath "$INSTDIR\extension"
  File "extension\manifest.json"
  File "extension\background.js"
  File "extension\content-main.js"
  File "extension\content-ui.js"
  File "extension\popup.html"
  File "extension\popup.js"

  SetOutPath "$INSTDIR\extension\icons"
  File "extension\icons\icon16.png"
  File "extension\icons\icon48.png"
  File "extension\icons\icon128.png"

  SetOutPath "$INSTDIR\extension-firefox"
  File "extension-firefox\manifest.json"
  File "extension-firefox\background.js"
  File "extension-firefox\content-main.js"
  File "extension-firefox\content-ui.js"
  File "extension-firefox\popup.html"
  File "extension-firefox\popup.js"

  SetOutPath "$INSTDIR\extension-firefox\icons"
  File "extension-firefox\icons\icon16.png"
  File "extension-firefox\icons\icon48.png"
  File "extension-firefox\icons\icon128.png"

  ; Shortcuts (Taskbar / Desktop / Start Menu)
  CreateDirectory "$SMPROGRAMS\${APPNAME}"
  CreateShortcut "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk" "$INSTDIR\${EXENAME}" "" "$INSTDIR\icon.ico" 0
  CreateShortcut "$SMPROGRAMS\${APPNAME}\Chrome-Edge-Brave-Opera Extension.lnk" "$INSTDIR\extension"
  CreateShortcut "$SMPROGRAMS\${APPNAME}\Firefox Extension.lnk" "$INSTDIR\extension-firefox"
  CreateShortcut "$SMPROGRAMS\${APPNAME}\Uninstall ${APPNAME}.lnk" "$INSTDIR\Uninstall.exe" "" "$INSTDIR\icon.ico" 0
  CreateShortcut "$DESKTOP\${APPNAME}.lnk" "$INSTDIR\${EXENAME}" "" "$INSTDIR\icon.ico" 0

  ; Start automatically with Windows (minimized to tray) and ensure Windows StartupApproved is Enabled (02)
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${APPNAME}" '"$INSTDIR\${EXENAME}" --tray'
  WriteRegBin HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${APPNAME}" 020000000000000000000000

  ; Uninstaller & Apps & Features entry
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKLM "Software\${APPNAME}" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "DisplayName" "${APPNAME} - High-Speed Download Manager"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "DisplayIcon" "$INSTDIR\icon.ico"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "Publisher" "${COMPNAME}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "DisplayVersion" "${VERSION}"
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  nsExec::ExecToLog 'taskkill /F /IM "${EXENAME}" /T'

  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${APPNAME}"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${APPNAME}"
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}"
  DeleteRegKey HKLM "Software\${APPNAME}"

  Delete "$DESKTOP\${APPNAME}.lnk"
  RMDir /r "$SMPROGRAMS\${APPNAME}"
  RMDir /r "$INSTDIR\extension"
  RMDir /r "$INSTDIR\extension-firefox"
  Delete "$INSTDIR\${EXENAME}"
  Delete "$INSTDIR\icon.ico"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
