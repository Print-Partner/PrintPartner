; Per-user development install. Each build has a separate directory and shortcut.
Unicode true
ManifestDPIAware true
RequestExecutionLevel user
!include "x64.nsh"
!include "LogicLib.nsh"
!ifndef BINARY
  !error "Set BINARY to the x64 development executable"
!endif
!ifndef VERSION
  !error "Set VERSION from the tested Cargo build"
!endif
!ifndef ARTIFACT
  !error "Set ARTIFACT to the output setup file"
!endif
!define Product "Print Partner Next ${VERSION} dev"
!define Key "Software\Microsoft\Windows\CurrentVersion\Uninstall\PrintPartnerNext-${VERSION}-dev"
Name "${Product}"
OutFile "${ARTIFACT}"
InstallDir "$LOCALAPPDATA\Programs\Print Partner Next\${VERSION}-dev"
SetCompressor /SOLID lzma
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${Product}"
VIAddVersionKey "FileDescription" "Print Partner development installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Chad Lynch, CC BY-NC 4.0"
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles
Function .onInit
  ${IfNot} ${RunningX64}
    Abort "Print Partner requires a 64-bit Windows installation."
  ${EndIf}
FunctionEnd
Section
  SetShellVarContext current
  IfFileExists "$INSTDIR\printpartner-next.exe" 0 +2
    Abort "This version is already installed. Quit and uninstall it before reinstalling."
  SetOutPath "$INSTDIR"
  File /oname=printpartner-next.exe "${BINARY}"
  File /oname=LICENSE.txt "..\..\LICENSE"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${Product}.lnk" "$INSTDIR\printpartner-next.exe" '--desktop --data "$LOCALAPPDATA\Print Partner Next\Workshops\${VERSION}-dev"'
  WriteRegStr HKCU "${Key}" "DisplayName" "${Product}"
  WriteRegStr HKCU "${Key}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${Key}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd
Section "Uninstall"
  SetShellVarContext current
  ClearErrors
  Delete "$INSTDIR\printpartner-next.exe"
  IfErrors 0 +2
    Abort "Quit Print Partner before uninstalling."
  Delete "$SMPROGRAMS\${Product}.lnk"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${Key}"
SectionEnd
