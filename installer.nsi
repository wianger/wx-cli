; Windows 安装器。生成：makensis -DVERSION=0.7.0 -DEXE=wx.exe -DOUT=wx-setup.exe installer.nsi
!ifndef NAME
  !define NAME "wx-cli"
!endif
!ifndef DATA_DIR
  !define DATA_DIR "$PROFILE\.wx-cli"
!endif
!define REG "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}"

Unicode true
Name "${NAME}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\${NAME}"
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma

!include MUI2.nsh
!include WinMessages.nsh
!define MUI_FINISHPAGE_NOAUTOCLOSE
!define MUI_UNCONFIRMPAGE_TEXT_TOP "将删除 wx 程序，以及本机的配置、数据库密钥和日志。微信自己的数据不受影响。"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; 在用户 PATH 里加上或去掉安装目录。保留 %变量%，其他项不动
!macro SetPath EXPR
  System::Call 'kernel32::SetEnvironmentVariable(t "WX_DIR", t "$INSTDIR")'
  nsExec::ExecToLog `powershell -NoProfile -Command "$$ErrorActionPreference='Stop'; $$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment',$$true); $$p=@($$k.GetValue('Path','','DoNotExpandEnvironmentNames') -split ';' | Where-Object {$$_ -and $$_ -ne $$env:WX_DIR}); $$k.SetValue('Path',((${EXPR}) -join ';'),'ExpandString')"`
  Pop $0
  SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=2000
!macroend

; 停掉后台服务，等 wx.exe 可以删除
!macro RemoveExe ID
  IfFileExists "$INSTDIR\wx.exe" 0 removed_${ID}
  nsExec::Exec '"$INSTDIR\wx.exe" daemon stop'
  Pop $0
  StrCpy $1 0
  retry_${ID}:
    Delete "$INSTDIR\wx.exe"
    IfFileExists "$INSTDIR\wx.exe" 0 removed_${ID}
    Sleep 250
    IntOp $1 $1 + 1
    IntCmp $1 40 0 retry_${ID}
  MessageBox MB_OK|MB_ICONSTOP "wx 还在运行，请关掉后再试。" /SD IDOK
  SetErrorLevel 1
  Abort
  removed_${ID}:
!macroend

Section
  !insertmacro RemoveExe install
  SetOutPath "$INSTDIR"
  File "/oname=wx.exe" "${EXE}"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  !insertmacro SetPath "@($$env:WX_DIR)+$$p"
  WriteRegStr HKCU "${REG}" "DisplayName" "${NAME}"
  WriteRegStr HKCU "${REG}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${REG}" "Publisher" "wianger"
  WriteRegStr HKCU "${REG}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${REG}" "NoModify" 1
  WriteRegDWORD HKCU "${REG}" "NoRepair" 1
  DetailPrint "安装完成。重新打开终端，就可以使用 wx。"
SectionEnd

Section Uninstall
  !insertmacro RemoveExe uninstall
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  RMDir /r "${DATA_DIR}"
  !insertmacro SetPath "$$p"
  DeleteRegKey HKCU "${REG}"
SectionEnd
